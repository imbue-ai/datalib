//! Granola downloader: mirror the meetings an account can read, as
//! Granola's MCP server answers them, into the raw store.
//!
//! A run is three parts. `get_account_info` says who is signed in.
//! `search_meetings`, with no query and the dates from `since` (or the
//! start of time) to now, lists every meeting newest first, a page at a
//! time, each with the `updated_at` its summary or content last changed
//! at. Every listed meeting the store does not hold at that version is
//! owed; each is read with `get_meetings` and its transcript, page by
//! page, with `get_meeting_transcript`, and stored with the version it
//! satisfies. INGEST.md has the whole account.

pub mod db;
pub mod mcp;
pub mod schema_raw;
pub mod wire;

use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::download_run::DownloadRun;
use datalib_etl::raw_store::{Batch, Sealer};
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::upstream::Upstream;
use datalib_etl_granola_config::GranolaSync;
use datalib_etl_web::http::{HttpRequest, LatchkeySettings};
use datalib_etl_web::owed::{self, BatchError, Fetched, Fetcher, Listed, Loop, Outcome};
use datalib_etl_web::run_ended::{self, RunEnded};
use datalib_time::IsoOffsetTimestamp;
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{Sqlite, Transaction};

pub use db::{db_path_for, RawDb};
pub use mcp::McpError;

use db::Stamp;
use schema_raw::{AccountT, MeetingsT, TranscriptsT, ACCOUNT_ROW, MEETINGS};
use wire::{MeetingAnswer, TranscriptAnswer, Unavailable};

/// The most meetings `search_meetings` answers in one page.
pub const PAGE_LIMIT: u32 = 100;

/// Where the listing starts when no `since` is set: before any meeting.
pub const BEGINNING: &str = "1970-01-01";

/// Granola allows five calls at once across an account to the tools a
/// meeting is read with, and two to the search. Two leaves room for the
/// person's own AI clients.
const CONCURRENCY: usize = 2;

/// Requests in a row that come to nothing before the run stops asking.
const FAILURE_BUDGET: usize = 25;

/// Pages of one transcript before the read is called runaway: at the
/// default 40,000 bytes a page, ten hours of talk is about 30.
const TRANSCRIPT_PAGES: usize = 500;

/// Who is signed in.
pub fn account_request() -> HttpRequest {
    mcp::tool_request("get_account_info", json!({}))
}

/// A page of the listing: every meeting from `from` to `to`, and the
/// cursor after the first page. The same dates go with every page.
pub fn listing_request(from: &str, to: &str, cursor: Option<&str>) -> HttpRequest {
    let mut args = json!({"from_date": from, "to_date": to, "limit": PAGE_LIMIT});
    if let Some(c) = cursor {
        args["cursor"] = json!(c);
    }
    mcp::tool_request("search_meetings", args)
}

/// One meeting, whole but for its transcript.
pub fn meeting_request(id: &str) -> HttpRequest {
    mcp::tool_request("get_meetings", json!({"meeting_ids": [id]}))
}

/// A page of a meeting's transcript, from `offset` (the start at 0).
pub fn transcript_request(id: &str, offset: u64) -> HttpRequest {
    let mut args = json!({"meeting_id": id, "include_timestamps": true});
    if offset > 0 {
        args["offset"] = json!(offset);
    }
    mcp::tool_request("get_meeting_transcript", args)
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub latchkey: LatchkeySettings,
    /// The store this run writes into, opened and closed by the caller
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    pub sync: GranolaSync,
    /// The top of the listing; the clock when `None`. A test pins it, so
    /// its tape knows what is asked.
    pub now: Option<IsoOffsetTimestamp>,
    pub progress: datalib_etl::progress::Progress,
    pub control: datalib_etl::control::DownloadControl,
    pub sealer: Option<Sealer>,
}

impl FetchOptions {
    pub fn new(db: RawDb) -> Self {
        FetchOptions {
            db,
            latchkey: LatchkeySettings::default(),
            sync: GranolaSync::default(),
            now: None,
            progress: datalib_etl::progress::Progress::noop(),
            control: datalib_etl::control::DownloadControl::default(),
            sealer: None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct FetchSummary {
    /// Pages of the listing read.
    pub pages: usize,
    /// Meetings listed and in scope.
    pub listed: usize,
    /// Meetings listed that only the workspace's visibility reached, left
    /// out without `workspace_notes`.
    pub out_of_scope: usize,
    /// Of the listed, the ones the store did not hold at their version.
    pub owed: usize,
    /// Of the owed, the ones fetched and stored.
    pub fetched: usize,
    /// Of the owed, the ones that did not come; the next run asks again.
    pub failed: usize,
    pub requests: u64,
}

impl FetchSummary {
    pub fn line(&self) -> String {
        format!(
            "pages={} listed={} out_of_scope={} owed={} fetched={} failed={} requests={}",
            self.pages,
            self.listed,
            self.out_of_scope,
            self.owed,
            self.fetched,
            self.failed,
            self.requests
        )
    }
}

struct Ctx<'a> {
    opts: &'a FetchOptions,
    found: &'a RunProblems,
    now: IsoOffsetTimestamp,
    requests: &'a AtomicU64,
    /// Every read and write of the store goes through this until the run
    /// ends: it holds the store's one connection between seals.
    writes: Batch<'a>,
}

impl Ctx<'_> {
    fn stopped(&self) -> bool {
        self.opts.control.stop.requested()
    }

    async fn ask(&self, req: HttpRequest) -> Result<String, McpError> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        mcp::call(req, &self.opts.latchkey).await
    }

    /// Who is signed in, stored first: every document names the account.
    async fn account(&mut self) -> Result<()> {
        self.opts.progress.set_message("account");
        let text = match self.ask(account_request()).await {
            Ok(text) => text,
            Err(e) if e.ends_the_run() => return Err(RunEnded::new(&e, e.upstream()).into()),
            Err(e) => {
                return Err(Upstream::error(
                    e.upstream(),
                    format!("Granola's get_account_info failed, so nothing was updated: {e}"),
                ))
            }
        };
        let account: Value =
            serde_json::from_str(&text).context("get_account_info answered something not JSON")?;
        let now = IsoOffsetTimestamp::now_local();
        let tx = self.writes.tx().await?;
        db::write::<AccountT>(
            tx,
            &[(ACCOUNT_ROW.to_string(), account)],
            Stamp::FirstSeen,
            &now,
        )
        .await?;
        self.writes.wrote(1).await
    }

    /// The listing's dates: from `since`, or the start of time, to now.
    /// Capped at now, so the calendar's upcoming meetings, which are no
    /// note yet, stay out of the answer.
    fn listing_dates(&self) -> Result<(String, String)> {
        let from = match &self.opts.sync.since {
            Some(since) => datalib_time::TimeBound::absolute(since, &self.now)?,
            None => BEGINNING.to_string(),
        };
        Ok((from, self.now.to_rfc3339()))
    }

    /// Every meeting in scope, at the version the listing names it at. A
    /// listing that stops part-way keeps what it read and says so.
    async fn list(&mut self, s: &mut FetchSummary) -> Result<Vec<Listed>> {
        self.opts.progress.set_message("listing meetings");
        let mut listed = Vec::new();
        let mut cursor: Option<String> = None;
        let (from, to) = self.listing_dates()?;
        loop {
            if self.stopped() {
                return Ok(listed);
            }
            let req = listing_request(&from, &to, cursor.as_deref());
            let text = match self.ask(req).await {
                Ok(text) => text,
                Err(_) if self.stopped() => return Ok(listed),
                Err(e) if e.ends_the_run() => return Err(RunEnded::new(&e, e.upstream()).into()),
                Err(e) => {
                    self.found.listing(
                        MEETINGS.table,
                        format!(
                            "the listing of meetings stopped after {} page(s), so older \
                             meetings were not looked at; the next run lists them again: {e}",
                            s.pages
                        ),
                    );
                    return Ok(listed);
                }
            };
            let page = wire::listing(&text)?;
            s.pages += 1;
            for m in page.meetings {
                if !self.opts.sync.workspace_notes && !m.flags.mine() {
                    s.out_of_scope += 1;
                    continue;
                }
                listed.push(Listed::new(m.id, m.updated_at));
            }
            if page.completion_status.as_deref() == Some("incomplete") {
                self.found.listing(
                    MEETINGS.table,
                    "Granola said its listing of meetings was incomplete and could not go on, \
                     so older meetings were not looked at",
                );
                return Ok(listed);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None if page.has_more => {
                    self.found.listing(
                        MEETINGS.table,
                        "Granola said there were more meetings but named no cursor to read \
                         them with, so older meetings were not looked at",
                    );
                    return Ok(listed);
                }
                None => return Ok(listed),
            }
        }
    }

    async fn meetings(&mut self, listed: Vec<Listed>, s: &mut FetchSummary) -> Result<()> {
        s.listed = listed.len();
        let owed = owed::owed_in(self.writes.tx().await?, MEETINGS.table, listed).await?;
        s.owed = owed.len();
        self.opts.progress.set_length(Some(owed.len() as u64));
        self.opts.progress.set_message(MEETINGS.table);
        let fetcher = Meetings {
            latchkey: &self.opts.latchkey,
            control: &self.opts.control,
            progress: &self.opts.progress,
            requests: self.requests,
        };
        let pool = self.opts.db.pool().clone();
        let l = Loop {
            pool: &pool,
            table: MEETINGS.table,
            phase: MEETINGS.table,
            stop: &self.opts.control.stop,
            found: self.found,
            sealer: self.opts.sealer.as_ref(),
            batch: 1,
            concurrency: CONCURRENCY,
            flush: 10,
            flush_bytes: 16 << 20,
            failures_in_a_row: FAILURE_BUDGET,
        };
        let drained = owed::drain_into(&l, &mut self.writes, owed, &fetcher).await?;
        s.fetched = drained.got;
        s.failed = drained.failed;
        Ok(())
    }
}

/// A meeting as it is stored: the `<meeting>` element, and its
/// transcript's pages when it had one to read.
#[derive(Debug)]
pub struct Meeting {
    pub id: String,
    pub element: String,
    pub transcript: Option<Vec<Value>>,
}

struct Meetings<'a> {
    latchkey: &'a LatchkeySettings,
    control: &'a datalib_etl::control::DownloadControl,
    progress: &'a datalib_etl::progress::Progress,
    requests: &'a AtomicU64,
}

impl Meetings<'_> {
    async fn ask(&self, req: HttpRequest) -> Result<String, McpError> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        mcp::call(req, self.latchkey).await
    }

    /// What a refused request means: the run ends on a credential refused
    /// or a service given up on, a stop leaves the meeting to the next
    /// run, anything else is this meeting's failure.
    fn not_fetched(&self, e: McpError) -> Result<Outcome<Meeting>, BatchError> {
        if self.control.stop.requested() {
            return Err(BatchError::Batch(e.into()));
        }
        if e.ends_the_run() {
            let upstream = e.upstream();
            return Err(BatchError::Abort(RunEnded::new(&e, upstream).into()));
        }
        Ok(Outcome::Failed(e.to_string()))
    }

    async fn one(&self, id: &str) -> Result<Outcome<Meeting>, BatchError> {
        let text = match self.ask(meeting_request(id)).await {
            Ok(text) => text,
            Err(e) => return self.not_fetched(e),
        };
        let element = match wire::meeting_answer(&text, id) {
            Ok(MeetingAnswer::Found(element)) => element,
            // The listing just named it, so only a later listing that
            // leaves it out says it is gone.
            Ok(MeetingAnswer::NotFound) => {
                return Ok(Outcome::Failed(
                    "Granola listed this meeting but could not find it when asked for it".into(),
                ))
            }
            Err(e) => return Ok(Outcome::Failed(format!("{e:#}"))),
        };
        let available = match wire::transcript_available(&element) {
            Ok(a) => a,
            Err(e) => return Ok(Outcome::Failed(format!("{e:#}"))),
        };
        let transcript = if available {
            match self.transcript(id).await? {
                Ok(pages) => pages,
                Err(failed) => return Ok(failed),
            }
        } else {
            None
        };
        Ok(Outcome::Got(Meeting {
            id: id.to_string(),
            element,
            transcript,
        }))
    }

    /// Every page of one transcript; `None` when Granola says there is
    /// none to read; the meeting's failure when it is not ready yet.
    async fn transcript(
        &self,
        id: &str,
    ) -> Result<Result<Option<Vec<Value>>, Outcome<Meeting>>, BatchError> {
        let mut pages = Vec::new();
        let mut offset: u64 = 0;
        loop {
            let text = match self.ask(transcript_request(id, offset)).await {
                Ok(text) => text,
                Err(e) => return self.not_fetched(e).map(Err),
            };
            let failed = |why: String| Ok(Err(Outcome::Failed(why)));
            match wire::transcript_answer(&text) {
                Ok(TranscriptAnswer::Page { page, next_offset }) => {
                    pages.push(page);
                    match next_offset {
                        None => return Ok(Ok(Some(pages))),
                        Some(next) if next <= offset => {
                            return failed(format!(
                                "the transcript's next page starts at {next}, not past {offset}"
                            ))
                        }
                        Some(_) if pages.len() >= TRANSCRIPT_PAGES => {
                            return failed(format!(
                                "the transcript ran past {TRANSCRIPT_PAGES} pages"
                            ))
                        }
                        Some(next) => offset = next,
                    }
                }
                Ok(TranscriptAnswer::Unavailable(Unavailable::NotYet(why))) => {
                    return failed(format!("the transcript is not ready yet ({why})"))
                }
                Ok(TranscriptAnswer::Unavailable(Unavailable::None(_))) => return Ok(Ok(None)),
                Ok(TranscriptAnswer::NotFound) => {
                    return failed(
                        "the meeting has a transcript, but Granola could not find it".into(),
                    )
                }
                Err(e) => return failed(format!("{e:#}")),
            }
        }
    }
}

#[async_trait]
impl Fetcher<Meeting> for Meetings<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<Meeting>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let outcome = self.one(&listed.key).await?;
            self.progress.inc(1);
            out.push(Fetched { listed, outcome });
        }
        Ok(out)
    }

    /// A transcript Granola no longer has keeps the copy the store holds:
    /// its row is written only when pages came.
    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<Meeting>],
    ) -> Result<()> {
        let now = IsoOffsetTimestamp::now_local();
        let mut meetings = Vec::new();
        let mut transcripts = Vec::new();
        for f in batch {
            if let Outcome::Got(m) | Outcome::Unusable(m, ..) = &f.outcome {
                meetings.push((m.id.clone(), json!({"meeting": m.element})));
                if let Some(pages) = &m.transcript {
                    transcripts.push((m.id.clone(), json!({"pages": pages})));
                }
            }
        }
        db::write::<MeetingsT>(tx, &meetings, Stamp::Fetched, &now).await?;
        db::write::<TranscriptsT>(tx, &transcripts, Stamp::Fetched, &now).await?;
        Ok(())
    }

    fn weight(&self, m: &Meeting) -> usize {
        m.element.len()
            + m.transcript
                .iter()
                .flatten()
                .map(|p| {
                    p.get("transcript")
                        .and_then(Value::as_str)
                        .map_or(0, str::len)
                })
                .sum::<usize>()
    }
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let sealer = opts.sealer.clone();
    run_problems::collecting_sealed(&pool, &stop, sealer.as_ref(), |found| download(opts, found))
        .await
}

async fn download(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let db = opts.db.clone();
    let run_config = json!({
        "since": opts.sync.since,
        "workspace_notes": opts.sync.workspace_notes,
    });
    let run = DownloadRun::start(&found, db.pool(), &run_config).await?;
    let requests = AtomicU64::new(0);
    let mut ctx = Ctx {
        opts: &opts,
        found: &found,
        now: opts
            .now
            .clone()
            .unwrap_or_else(IsoOffsetTimestamp::now_local),
        requests: &requests,
        writes: Batch::new(db.pool(), opts.sealer.as_ref()),
    };
    let mut s = FetchSummary::default();
    let result = run_phases(&mut ctx, &mut s).await;
    let anything_came = s.pages > 0;
    let result = run_ended::record_run_ended(result, "Granola", anything_came, &found);
    s.requests = requests.load(Ordering::Relaxed);
    let result = ctx.writes.finish_or_roll_back(result).await;
    run.summarize(&s);
    result.map(|()| s)
}

async fn run_phases(ctx: &mut Ctx<'_>, s: &mut FetchSummary) -> Result<()> {
    ctx.account().await?;
    let listed = ctx.list(s).await?;
    if ctx.stopped() {
        return Ok(());
    }
    ctx.meetings(listed, s).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_names_every_count() {
        let s = FetchSummary {
            pages: 2,
            listed: 150,
            out_of_scope: 3,
            owed: 4,
            fetched: 3,
            failed: 1,
            requests: 12,
        };
        assert_eq!(
            s.line(),
            "pages=2 listed=150 out_of_scope=3 owed=4 fetched=3 failed=1 requests=12"
        );
    }
}
