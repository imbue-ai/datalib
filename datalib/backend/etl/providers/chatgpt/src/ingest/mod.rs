//! ChatGPT downloader: the account's conversations, as
//! `/backend-api/conversations` lists them newest-updated-first and
//! held at the `update_time` it names; each one's attachments are edges
//! its row lists, owed until their bytes land. Both are fetched through
//! `datalib_etl_web::owed`, which owns the stop, the failure budget, the
//! flush and what each outcome means for a record. Nothing is marked
//! done: holding the content at the listed version is done
//! (docs/dev/data_architecture_ingestion.md, "What is left to fetch").

pub mod api;
pub mod db;
pub mod export;
mod export_archive;
mod fetchers;
pub mod schema_raw;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::DateTime;
use datalib_etl::bulk::bulk_upsert_in_tx;
use datalib_etl::doltlite_raw::{self as dr, WirePayload};
use datalib_etl::download_problems::{ignored_beside, DownloadProblem};
use datalib_etl::download_run::DownloadRun;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::stop::StopFlag;
use datalib_etl::upstream::Upstream;
use datalib_etl_web::http::LatchkeySettings;
use datalib_etl_web::owed::{self, Fetcher, Listed, Loop};
use datalib_time::IsoOffsetTimestamp;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::time::sleep;
use tracing::{info, info_span, instrument, Instrument};

pub use api::{ChatGPTClient, ChatGPTError};
use datalib_sql::sql;
pub use db::{db_path_for, Conversation, FileRef, LoadedConversation, LoadedRaw, RawDb};
use export::ExportFiles;
use fetchers::{Attachments, Conversations};
use schema_raw::{
    MeRow, ATTACHMENTS, CONVERSATIONS, CONVERSATION_VOLATILE_PATHS, ME_VOLATILE_PATHS,
};

/// Between listing pages. ChatGPT doesn't appear to throttle us at any
/// polite rate; 100ms keeps us from looking like a tight loop.
pub const SLEEP_BETWEEN: Duration = Duration::from_millis(100);
pub const PAGE_SIZE: usize = 100;

/// Requests in a row that came to nothing before a loop gives up on
/// this run. A rate limit ends the run on its own; this ends it on an
/// answer the retry guard does not retry, such as a `401` on every
/// conversation from an expired token.
const FAILURE_BUDGET: usize = 25;

/// Timeout for one attachment's bytes through the latchkey shim.
pub(crate) const ATTACH_FILE_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// Which latchkey identity the download authenticates as, from the
    /// source's `latchkey_settings:` block. Default = the only stored
    /// account for the service.
    pub latchkey: LatchkeySettings,
    /// The store this run writes into, opened and closed by the caller.
    /// A download never opens a store of its own: one writer per file
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    /// Seals as flushes land, when the step driver hands one over.
    pub sealer: Option<datalib_etl::raw_store::Sealer>,
    /// Listing pages walked, at most. Ignored in `conv_uuids` mode.
    pub max_listing_pages: Option<usize>,
    /// Conversations fetched per run, at most. Ignored in `conv_uuids`
    /// mode.
    pub max_conversations_per_run: Option<usize>,
    /// The N most recently updated conversations are fetched every run,
    /// held or not: a check against the live copy. Ignored in
    /// `conv_uuids` mode.
    pub refetch_newest_conversations: Option<usize>,
    /// Between conversation fetches, named or listed.
    pub wait_between_requests: Duration,
    /// Only sync conversations whose `update_time` is at or after this
    /// instant (RFC 3339 or `YYYY-MM-DD`, assumed UTC). Older
    /// conversations are never detail-fetched, and the listing walk
    /// stops early once a page ends past the cutoff (the listing is
    /// `order=updated`, newest first). `None` → sync everything.
    /// Ignored in `conv_uuids` mode.
    pub since: Option<String>,
    /// When non-empty, fetch only these conversation ids. Skips the
    /// paginated listing walk; `/me` is still fetched (cheap, captures
    /// account id).
    pub conv_uuids: Vec<String>,
    /// The run-pinned `--now`, which every stamp this download writes says; `None`
    /// samples the clock.
    pub now: Option<String>,
    /// A data export of this account (`export.path`), asked for a
    /// file's bytes before chatgpt.com. Its conversations are the export
    /// step's to read (`export::Reading::FillGaps`).
    pub export: Option<PathBuf>,
    /// Whether a conversation a complete listing no longer names is
    /// deleted here too or kept.
    pub when_deleted_upstream: datalib_etl_chatgpt_config::WhenDeletedUpstream,
    pub progress: datalib_etl::progress::Progress,
    /// Cross-provider knobs (the checkpoint cadence, the stop flag).
    pub control: datalib_etl::control::DownloadControl,
}

impl FetchOptions {
    /// Every field defaulted except the store, which has none to give:
    /// it is a live handle the caller opens and closes.
    pub fn new(db: RawDb) -> Self {
        Self {
            latchkey: LatchkeySettings::default(),
            db,
            sealer: None,
            max_listing_pages: None,
            max_conversations_per_run: None,
            refetch_newest_conversations: None,
            wait_between_requests: Duration::ZERO,
            since: None,
            conv_uuids: Vec::new(),
            now: None,
            export: None,
            when_deleted_upstream: Default::default(),
            progress: datalib_etl::progress::Progress::noop(),
            control: datalib_etl::control::DownloadControl::default(),
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct FetchSummary {
    /// Conversations fetched from chatgpt.com.
    pub fetched: usize,
    /// Listed, in scope, and already held at or after the version listed.
    pub skipped: usize,
    /// Listed items ignored because their `update_time` predates the
    /// configured `since`. Items behind an early-stopped listing walk
    /// are never listed at all and are not counted here. Not counted
    /// in `skipped` (which means "in scope and already up to date").
    pub out_of_scope: usize,
    pub errors: usize,
    pub listing: usize,
    /// Conversations a *complete* listing did not name — deleted upstream.
    /// Always 0 when the listing walk stopped early.
    pub pruned: usize,
    /// Conversations a complete listing did not name, kept because
    /// `when_deleted_upstream = "keep_local_copy"`. Counted every
    /// complete listing.
    pub kept_deleted_upstream: usize,
    /// Files fetched from chatgpt.com.
    pub new_blobs: usize,
    /// Files whose bytes came from the export.
    pub blobs_from_export: usize,
    /// Edges satisfied from bytes the CAS already held.
    pub skipped_blobs: usize,
    pub failed_blobs: usize,
    pub requests: u64,
    pub network_seconds: f64,
}

#[instrument(skip_all, fields(
    db = %opts.db.pool().connect_options().get_filename().display()
))]
pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let sealer = opts.sealer.clone();
    let now = match &opts.now {
        Some(s) => datalib_time::parse_strict(s).context("--now")?,
        None => IsoOffsetTimestamp::now_local(),
    };
    run_problems::collecting_sealed(&pool, &stop, sealer.as_ref(), &now, |found| {
        download(opts, found)
    })
    .await
}

async fn download(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let db = opts.db.clone();
    let run_config = json!({
        "max_listing_pages": opts.max_listing_pages,
        "max_conversations_per_run": opts.max_conversations_per_run,
        "refetch_newest_conversations": opts.refetch_newest_conversations,
        "since": opts.since,
        "conv_uuids": opts.conv_uuids,
        "export": opts.export,
    });
    let export = opts.export.as_deref().map(ExportFiles::open).transpose()?;
    let run = DownloadRun::start(&found, db.pool(), &run_config).await?;
    let held = db.load_me().await?;
    let client = ChatGPTClient::with_latchkey(opts.latchkey.clone())
        .holding_account(
            held.as_ref()
                .and_then(|me| me["id"].as_str())
                .map(String::from),
        )
        .renewing_by_browser_login();
    let ctx = Ctx {
        client: &client,
        db: &db,
        opts: &opts,
        found: &found,
        export: export.as_ref(),
        files: Mutex::new(HashMap::new()),
        config_problems: Mutex::new(Vec::new()),
        counts: Counts::default(),
    };
    let mut summary = FetchSummary::default();
    let result = phases(&ctx, &mut summary).await;
    summary.requests = client.requests();
    summary.network_seconds = client.network_seconds();
    summary.new_blobs = ctx.counts.new_blobs.load(Ordering::Relaxed);
    summary.skipped_blobs = ctx.counts.skipped_blobs.load(Ordering::Relaxed);
    summary.blobs_from_export = ctx.counts.blobs_from_export.load(Ordering::Relaxed);
    run.summarize(&summary);
    result?;
    Ok(summary)
}

/// What this run's fetchers count as they go.
#[derive(Default)]
pub(crate) struct Counts {
    pub new_blobs: AtomicUsize,
    pub skipped_blobs: AtomicUsize,
    pub blobs_from_export: AtomicUsize,
}

/// What the listing and every loop of one run share.
pub(crate) struct Ctx<'a> {
    pub client: &'a ChatGPTClient,
    pub db: &'a RawDb,
    pub opts: &'a FetchOptions,
    pub found: &'a RunProblems,
    pub export: Option<&'a ExportFiles>,
    /// Per conversation fetched this run, the files it names: what the
    /// attachment loop asks for without reading the row back.
    pub files: Mutex<HashMap<String, Vec<FileRef>>>,
    /// The named conversations chatgpt.com has not got.
    pub config_problems: Mutex<Vec<DownloadProblem>>,
    pub counts: Counts,
}

impl Ctx<'_> {
    pub fn stop(&self) -> &StopFlag {
        &self.opts.control.stop
    }

    async fn wrote(&self, rows: u64) {
        if let Some(sealer) = &self.opts.sealer {
            sealer.wrote(rows).await;
        }
    }

    pub fn remember_files(&self, c: &Conversation) {
        self.files
            .lock()
            .unwrap()
            .insert(c.id.clone(), c.files.clone());
    }

    /// What the conversation says of one of its files: from this run's
    /// fetch of it, or the stored row. `None` when it names no such file.
    pub async fn file_ref(&self, conv_id: &str, file_id: &str) -> Result<Option<FileRef>> {
        let known = self
            .files
            .lock()
            .unwrap()
            .get(conv_id)
            .map(|files| files.iter().find(|f| f.id == file_id).cloned());
        if let Some(found) = known {
            return Ok(found);
        }
        let Some(payload) = self.db.load_conversation_payload(conv_id).await? else {
            return Ok(None);
        };
        Ok(attachment_targets(&payload)
            .into_iter()
            .find(|f| f.id == file_id))
    }

    /// Runs one loop over `owed`; whether a rate limit ended it, which
    /// every later request would meet too.
    async fn drain<T: Send>(
        &self,
        table: &'static str,
        phase: &str,
        owed: Vec<Listed>,
        f: &impl Fetcher<T>,
        flush: usize,
    ) -> Result<owed::Drained> {
        let l = Loop {
            pool: self.db.pool(),
            table,
            phase,
            stop: self.stop(),
            found: self.found,
            sealer: self.opts.sealer.as_ref(),
            batch: 1,
            concurrency: 1,
            flush,
            flush_bytes: 32 << 20,
            failures_in_a_row: FAILURE_BUDGET,
        };
        owed::drain(&l, owed, f).await
    }

    /// `conv_uuids`: exactly the named conversations, each fetched every
    /// run, since no listing says whether one has moved. One chatgpt.com
    /// has not got is a `config:` row; the rest are held at the version
    /// their detail names, so a later listing run leaves them alone.
    async fn named(&self, s: &mut FetchSummary) -> Result<bool> {
        let named = &self.opts.conv_uuids;
        self.opts.progress.set_length(Some(named.len() as u64));
        for (i, raw) in named.iter().enumerate() {
            if self.stop().requested() {
                break;
            }
            self.opts.progress.inc(1);
            self.opts.progress.set_message(raw);
            let target = datalib_etl::ids::normalize_id_token(raw);
            match self.client.get_conversation(&target).await {
                Ok(full) => {
                    let c = parse_conversation(&target, &full)?;
                    let version = version_of(full.get("update_time"));
                    let mut tx = self.db.pool().begin().await?;
                    self.db.store_conversation(&mut tx, &c).await?;
                    owed::hold(
                        &mut tx,
                        CONVERSATIONS,
                        &target,
                        version.as_deref(),
                        self.found.now(),
                    )
                    .await?;
                    tx.commit().await?;
                    self.remember_files(&c);
                    s.fetched += 1;
                    self.wrote(1).await;
                    info!(event = "chatgpt_fetch_single_ok", raw = raw, id = %target, "fetched one conversation by id");
                }
                // The transport refused it because of the stop.
                Err(_) if self.stop().requested() => break,
                Err(ChatGPTError::RateLimited { reason, .. }) => {
                    let detail = format!(
                        "rate-limited after {} fetched; {} left for the next run: {reason}",
                        s.fetched,
                        named.len() - i
                    );
                    self.found.phase("conversations", detail.clone());
                    self.found.gave_up(format!("conversations: {detail}"));
                    return Ok(true);
                }
                Err(ChatGPTError::Permanent(msg, _)) if msg.contains("HTTP 404") => {
                    self.config_problems
                        .lock()
                        .unwrap()
                        .push(DownloadProblem::not_found(
                            "conv_uuids",
                            raw,
                            format!("chatgpt.com has no conversation with this id: {msg}"),
                        ));
                }
                Err(ChatGPTError::Permanent(msg, _)) => {
                    let mut tx = self.db.pool().begin().await?;
                    dr::record_object_error(
                        &mut tx,
                        CONVERSATIONS,
                        &target,
                        &msg,
                        self.found.now(),
                    )
                    .await?;
                    tx.commit().await?;
                    s.errors += 1;
                }
            }
        }
        Ok(false)
    }

    /// The listing walk, the prune a complete one allows, then every
    /// listed conversation the store does not hold at the version
    /// listed, the never-fetched first. Whether a rate limit ended it.
    async fn listed(&self, s: &mut FetchSummary, since_secs: Option<i64>) -> Result<bool> {
        self.opts.progress.set_message("listing conversations");
        let walk = |archived| {
            list_all_conversations(
                self.client,
                self.opts.max_listing_pages,
                since_secs,
                &self.opts.progress,
                archived,
            )
            .instrument(info_span!("chatgpt_list", archived))
        };
        let active = walk(false).await;
        let listing = if active.failed.is_some() {
            active
        } else {
            active.and_archived(walk(true).await)
        };
        let Listing {
            items,
            complete,
            failed,
            rate_limited,
        } = listing;
        if let Some((e, why)) = failed {
            if self.stop().requested() {
                return Ok(false);
            }
            // With nothing listed and nothing stored there is nothing to
            // fall back on: the run did nothing at all.
            if items.is_empty() && !self.db.has_any_conversation().await? {
                return Err(Upstream::error(why, format!("list conversations: {e}")));
            }
            self.found.listing("conversations", e.clone());
            // Every detail fetch would be refused the same way.
            if rate_limited {
                self.found.gave_up(format!("listing conversations: {e}"));
                return Ok(true);
            }
        }
        info!(
            event = "chatgpt_listing",
            convs = items.len(),
            complete,
            "listed the conversations"
        );
        s.listing = items.len();

        // A complete walk of both listings names every conversation of
        // the account, so a conversation we hold that neither named has
        // been deleted on chatgpt.com. An incomplete one says nothing: the pages it never
        // asked for are full of conversations that still exist. With
        // `since` configured most runs stop early and prune nothing.
        if complete {
            let keep: HashSet<String> = items
                .iter()
                .filter_map(|c| c.get("id").and_then(Value::as_str))
                .map(String::from)
                .collect();
            (s.pruned, s.kept_deleted_upstream) = self
                .db
                .prune_conversations(&keep, self.opts.when_deleted_upstream)
                .await?;
        }

        // `since` gates fetching only: rows already stored stay, so moving
        // it further back later lists the older conversations as owed. An
        // unparseable `update_time` is in scope.
        let mut listed: Vec<Listed> = Vec::new();
        let mut updated_at: Vec<Option<i64>> = Vec::new();
        for item in &items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let update_time = item.get("update_time");
            let secs = update_time.and_then(update_time_secs);
            if let (Some(cutoff), Some(secs)) = (since_secs, secs) {
                if secs < cutoff {
                    s.out_of_scope += 1;
                    continue;
                }
            }
            listed.push(Listed::new(id, version_of(update_time)));
            updated_at.push(secs);
        }
        let in_scope = listed.len();
        let newest = newest(
            &listed,
            &updated_at,
            self.opts.refetch_newest_conversations.unwrap_or(0),
        );
        let mut owed = owed_missing_first(self.db.pool(), CONVERSATIONS, listed).await?;
        // The newest are looked at every run, held or not.
        for l in newest {
            if !owed.iter().any(|o| o.key == l.key) {
                owed.push(l);
            }
        }
        s.skipped = in_scope - owed.len();
        if let Some(cap) = self.opts.max_conversations_per_run {
            owed.truncate(cap);
        }
        info!(
            event = "chatgpt_priority_split",
            owed = owed.len(),
            up_to_date = s.skipped,
            out_of_scope = s.out_of_scope,
            "sorted the listing into what to fetch"
        );
        self.opts.progress.set_length(Some(owed.len() as u64));
        let drained = self
            // One conversation per transaction: each is one slow request,
            // and a seal may follow every one, so a long first sync
            // reaches the grid as it goes.
            .drain(
                CONVERSATIONS,
                "conversations",
                owed,
                &Conversations(self),
                1,
            )
            .await?;
        s.fetched = drained.got;
        s.errors = drained.failed;
        Ok(drained.terminal.is_some())
    }

    /// Every attachment edge the store lists and does not hold at its
    /// conversation's version. Whether a rate limit ended it.
    async fn attachments(&self, s: &mut FetchSummary) -> Result<bool> {
        let listed = self.db.attachments_listed().await?;
        let owed = owed::owed(self.db.pool(), ATTACHMENTS, listed).await?;
        self.opts.progress.set_message("attachments");
        let drained = self
            .drain(ATTACHMENTS, "attachments", owed, &Attachments(self), 8)
            .await?;
        s.failed_blobs = drained.failed;
        Ok(drained.terminal.is_some())
    }
}

/// `/me`, the conversations, then their attachments. A rate limit
/// anywhere ends the run's requests: the loop that hit it leaves a
/// `phase:` row, and the `config:` rows stand, since not every named
/// conversation was checked.
async fn phases(ctx: &Ctx<'_>, s: &mut FetchSummary) -> Result<()> {
    let me = ctx
        .client
        .me()
        .await
        .map_err(|e| anyhow::Error::new(e).context("fetch /me"))?;
    if let Some(export) = ctx.export {
        export.check_account(&me)?;
    }
    upsert_me(ctx, &me).await?;
    info!(
        event = "chatgpt_me",
        email = me.get("email").and_then(|v| v.as_str()).unwrap_or(""),
        id = me.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        "signed in as this account"
    );
    // Canonicalized to whole-second epoch, the grain the listing's
    // version is kept at (see `version_of`).
    let since_secs = ctx
        .opts
        .since
        .as_deref()
        .map(parse_since_secs)
        .transpose()
        .with_context(|| format!("sync.since {:?}", ctx.opts.since))?;
    ctx.config_problems
        .lock()
        .unwrap()
        .extend(ignored_beside_conv_uuids(ctx.opts));
    let mut rate_limited = if ctx.opts.conv_uuids.is_empty() {
        ctx.listed(s, since_secs).await?
    } else {
        ctx.named(s).await?
    };
    if !rate_limited && !ctx.stop().requested() {
        rate_limited = ctx.attachments(s).await?;
    }
    if rate_limited {
        ctx.found.cut_short();
    } else {
        ctx.found
            .config(std::mem::take(&mut *ctx.config_problems.lock().unwrap()));
    }
    Ok(())
}

/// The listing's settings a run that names its conversations has no use
/// for, each a warning row.
fn ignored_beside_conv_uuids(opts: &FetchOptions) -> Vec<DownloadProblem> {
    if opts.conv_uuids.is_empty() {
        return Vec::new();
    }
    ignored_beside(
        "conv_uuids",
        &[
            ("since", opts.since.clone()),
            (
                "max_listing_pages",
                opts.max_listing_pages.map(|n| n.to_string()),
            ),
            (
                "max_conversations_per_run",
                opts.max_conversations_per_run.map(|n| n.to_string()),
            ),
            (
                "refetch_newest_conversations",
                opts.refetch_newest_conversations.map(|n| n.to_string()),
            ),
        ],
    )
}

/// Of `listed`, what `table` does not hold at or after the version
/// listed: the records never fetched first, then the stale, so a run cut
/// short spent its budget on new work.
async fn owed_missing_first(
    pool: &sqlx::SqlitePool,
    table: &str,
    listed: Vec<Listed>,
) -> Result<Vec<Listed>> {
    let held = owed::held_versions(pool, table, listed.iter().map(|l| l.key.as_str())).await?;
    let (missing, stale): (Vec<Listed>, Vec<Listed>) = listed
        .into_iter()
        .filter(|l| !held.get(&l.key).is_some_and(|h| current(h, &l.version)))
        .partition(|l| !held.get(&l.key).is_some_and(|h| h.fetched));
    Ok(missing.into_iter().chain(stale).collect())
}

/// Whether what is held is no older than the version listed. The
/// listing's `update_time` can trail the detail's, and a conversation
/// held from its detail (an export, `conv_uuids`) is held at the
/// detail's, so the two are compared as instants (INGEST.md, "The
/// listing can trail the detail").
fn current(held: &owed::Held, listed: &Option<String>) -> bool {
    let secs = |v: &Option<String>| v.as_deref()?.parse::<i64>().ok();
    held.satisfies(listed)
        || (held.fetched
            && matches!((secs(&held.version), secs(listed)), (Some(h), Some(l)) if h >= l))
}

async fn upsert_me(ctx: &Ctx<'_>, payload: &Value) -> Result<()> {
    let id = payload
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("/me response missing id"))?;
    let now = ctx.found.now();
    let (base, volatile) = dr::split_volatile(payload, ME_VOLATILE_PATHS);
    let row = MeRow {
        id_and_payload: WirePayload {
            id: id.to_string(),
            payload: serde_json::to_string(&base).context("serialize /me")?,
        },
        email: payload
            .get("email")
            .and_then(Value::as_str)
            .map(String::from),
        name: payload
            .get("name")
            .and_then(Value::as_str)
            .map(String::from),
    };
    let mut tx = ctx.db.pool().begin().await.context("begin upsert_me tx")?;
    bulk_upsert_in_tx(&mut tx, &[row], now).await?;
    let volatile = volatile
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .context("serialize /me's volatile fields")?;
    sql!(
        "chatgpt.upsert_me_volatile_fields",
        "INSERT INTO me_bookkeeping (id, attempt_count, volatile_payload) \
         VALUES (?, 0, jsonb(?)) \
         ON CONFLICT(id) DO UPDATE SET volatile_payload = excluded.volatile_payload"
    )
    .query()
    .bind(id)
    .bind(volatile)
    .execute(&mut *tx)
    .await
    .context("store /me's volatile fields")?;
    tx.commit().await.context("commit upsert_me tx")?;
    Ok(())
}

/// One conversation as the detail endpoint answered it, ready to store.
pub(crate) fn parse_conversation(id: &str, full: &Value) -> Result<Conversation> {
    let (full, volatile) = dr::split_volatile(
        &canonicalize_conversation_payload(full),
        CONVERSATION_VOLATILE_PATHS,
    );
    Ok(Conversation {
        id: id.to_string(),
        title: full.get("title").and_then(Value::as_str).map(String::from),
        // The detail's `update_time` is a Unix-epoch float, stored
        // JSON-encoded ("1710959331.420159").
        update_time: full
            .get("update_time")
            .map(|v| serde_json::to_string(v).unwrap_or_default()),
        files: attachment_targets(&full),
        payload: serde_json::to_string(&full).context("serialize conversation")?,
        volatile,
    })
}

/// The `n` of `listed` updated most recently, by the `updated_at` beside
/// each; one with none sorts last. The active and archived listings are
/// each newest-first, but not one after the other.
fn newest(listed: &[Listed], updated_at: &[Option<i64>], n: usize) -> Vec<Listed> {
    let mut by_time: Vec<(&Listed, Option<i64>)> =
        listed.iter().zip(updated_at.iter().copied()).collect();
    by_time.sort_by_key(|a| std::cmp::Reverse(a.1));
    by_time
        .into_iter()
        .take(n)
        .map(|(l, _)| l.clone())
        .collect()
}

/// The version a conversation is listed at: its `update_time` in whole
/// seconds, which the listing's ISO-8601 string and the detail's epoch
/// float both reduce to. One that will not parse is kept as written, so
/// the record is fetched again when it changes rather than every run.
pub(crate) fn version_of(update_time: Option<&Value>) -> Option<String> {
    let v = update_time?;
    update_time_secs(v)
        .map(|s| s.to_string())
        .or_else(|| v.as_str().map(String::from))
}

/// Top-level arrays the API returns as a *set*, in an order that varies
/// between fetches of an unchanged conversation. Sorted before the
/// write so that an unchanged record serializes identically to itself.
/// Every other array in the payload is ordered (`mapping.*.children`,
/// `content.parts`, citations, attachments) and must stay as sent.
const SET_VALUED_KEYS: &[&str] = &[
    "safe_urls",
    "blocked_urls",
    "disabled_tool_ids",
    "plugin_ids",
];

pub(crate) fn canonicalize_conversation_payload(payload: &Value) -> Value {
    let mut out = payload.clone();
    for key in SET_VALUED_KEYS {
        if let Some(bag) = out.get_mut(key).and_then(Value::as_array_mut) {
            // Sort by the rendered string so mixed types (which would make
            // `as_str` sort unstable) still get a total order.
            bag.sort_by_key(|v| {
                v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string())
            });
        }
    }
    out
}

fn update_time_secs(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_f64().map(|f| f.floor() as i64),
        Value::String(s) if !s.is_empty() => DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.timestamp())
            // Tolerate a stringified epoch just in case the API ever
            // quotes the number.
            .or_else(|| s.parse::<f64>().ok().map(|f| f.floor() as i64)),
        _ => None,
    }
}

/// Every attachment and asset pointer a conversation's messages name,
/// each file once.
pub(crate) fn attachment_targets(conv: &Value) -> Vec<FileRef> {
    let Some(mapping) = conv.get("mapping").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut targets: Vec<FileRef> = Vec::new();
    for node in mapping.values() {
        let Some(msg) = node.get("message").and_then(Value::as_object) else {
            continue;
        };
        if let Some(atts) = msg
            .get("metadata")
            .and_then(|m| m.get("attachments"))
            .and_then(Value::as_array)
        {
            for att in atts {
                let Some(id) = att.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if seen.insert(id.to_string()) {
                    targets.push(FileRef {
                        id: id.to_string(),
                        name: att.get("name").and_then(Value::as_str).map(String::from),
                        mime: att
                            .get("mime_type")
                            .or_else(|| att.get("mimeType"))
                            .and_then(Value::as_str)
                            .map(String::from),
                    });
                }
            }
        }
        if let Some(parts) = msg
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
        {
            for id in parts.iter().filter_map(image_asset_file_id) {
                if seen.insert(id.to_string()) {
                    targets.push(FileRef {
                        id: id.to_string(),
                        name: None,
                        mime: Some("image/*".into()),
                    });
                }
            }
        }
    }
    targets
}

/// The file id an `image_asset_pointer` content part points at, its
/// `sediment://` or `file-service://` scheme stripped; `None` for any
/// other part.
pub fn image_asset_file_id(part: &Value) -> Option<&str> {
    let obj = part.as_object()?;
    if obj.get("content_type").and_then(Value::as_str) != Some("image_asset_pointer") {
        return None;
    }
    let ptr = obj.get("asset_pointer").and_then(Value::as_str)?;
    Some(
        ptr.strip_prefix("sediment://")
            .or_else(|| ptr.strip_prefix("file-service://"))
            .unwrap_or(ptr),
    )
}

/// A conversation listing, and whether it is the *whole* listing.
///
/// The distinction is the only thing that makes pruning safe here. The walk
/// stops early for two ordinary reasons — a `since` cutoff, a `max_listing_pages`
/// cap — and in both cases the pages it never asked for hold conversations
/// that still exist. Deleting on that reading would remove most of the
/// archive on the first `since`-scoped run.
struct Listing {
    items: Vec<Value>,
    /// True only when the walk ran out of conversations rather than out of
    /// permission to look: it reached `total`, or a page's `items` came
    /// back an empty array.
    complete: bool,
    /// The page that failed and why, and what that says about the
    /// service. The pages before it are kept.
    failed: Option<(String, Option<Upstream>)>,
    /// The page failed because the give-up guard tripped.
    rate_limited: bool,
}

impl Listing {
    /// The conversations and the archived ones as one listing, whole
    /// only when both walks were. A conversation archived mid-walk can
    /// be in both; it is listed once.
    fn and_archived(mut self, archived: Listing) -> Listing {
        let named: HashSet<String> = self.items.iter().filter_map(conversation_id).collect();
        self.items.extend(
            archived
                .items
                .into_iter()
                .filter(|c| conversation_id(c).is_none_or(|id| !named.contains(&id))),
        );
        Listing {
            items: self.items,
            complete: self.complete && archived.complete,
            failed: self.failed.or_else(|| {
                archived
                    .failed
                    .map(|(e, why)| (format!("archived conversations, {e}"), why))
            }),
            rate_limited: self.rate_limited || archived.rate_limited,
        }
    }
}

fn conversation_id(item: &Value) -> Option<String> {
    item.get("id").and_then(Value::as_str).map(String::from)
}

#[instrument(skip_all, fields(max_listing_pages, since_secs, archived))]
async fn list_all_conversations(
    client: &ChatGPTClient,
    max_listing_pages: Option<usize>,
    since_secs: Option<i64>,
    progress: &datalib_etl::progress::Progress,
    archived: bool,
) -> Listing {
    let mut items: Vec<Value> = Vec::new();
    let mut offset = 0usize;
    let mut pages = 0usize;
    let mut complete = false;
    let mut failed = None;
    let mut rate_limited = false;
    loop {
        let page = match client
            .list_conversations_page(offset, PAGE_SIZE, archived)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                rate_limited = matches!(e, ChatGPTError::RateLimited { .. });
                failed = Some((format!("page at offset {offset}: {e}"), e.upstream()));
                break;
            }
        };
        let page_items = match page_items(&page) {
            Ok(page_items) => page_items,
            Err(e) => {
                failed = Some((format!("page at offset {offset}: {e}"), None));
                break;
            }
        };
        let total = page.get("total").and_then(Value::as_u64);
        info!(
            event = "chatgpt_listing_page",
            archived,
            offset = offset,
            got = page_items.len(),
            total = total.unwrap_or(0),
            cum = items.len() + page_items.len(),
            "listed one page of conversations"
        );
        let got = page_items.len();
        items.extend(page_items);
        // The listing is `order=updated` (newest first), so once a
        // page *ends* older than the `since` cutoff every later page
        // is older still — stop walking. The page's own items are kept
        // (any below the cutoff classify as out-of-scope); an
        // unparseable `update_time` never stops the walk.
        let page_ends_before_since = match (since_secs, items.last()) {
            (Some(cutoff), Some(last)) => last
                .get("update_time")
                .and_then(update_time_secs)
                .is_some_and(|secs| secs < cutoff),
            _ => false,
        };
        offset += got;
        pages += 1;
        progress.set_message(&format!("listing page {pages}, {} convs", items.len()));
        if got == 0 {
            complete = true;
            break;
        }
        if page_ends_before_since {
            info!(
                event = "chatgpt_listing_since_stop",
                pages = pages,
                "the listing reached what the last run already had; stopping"
            );
            break;
        }
        if let Some(t) = total {
            if offset as u64 >= t {
                complete = true;
                break;
            }
        }
        if let Some(cap) = max_listing_pages {
            if pages >= cap {
                info!(
                    event = "chatgpt_listing_capped",
                    max_listing_pages = cap,
                    "the listing stopped at the configured page cap"
                );
                break;
            }
        }
        sleep(SLEEP_BETWEEN).await;
    }
    Listing {
        items,
        complete,
        failed,
        rate_limited,
    }
}

/// A 200 that is not a listing page is no evidence the listing ended:
/// read as an empty page it would make the walk complete and prune
/// everything the pages before it did not name.
fn page_items(page: &Value) -> std::result::Result<Vec<Value>, String> {
    match page.get("items") {
        Some(Value::Array(items)) => Ok(items.clone()),
        _ => {
            let preview: String = page.to_string().chars().take(120).collect();
            Err(format!("answered with no `items` array: {preview}"))
        }
    }
}

/// Parse a `since` config value — full RFC 3339 or bare `YYYY-MM-DD`
/// (assumed UTC midnight) — down to the whole-second Unix epoch the
/// listing's version is kept at. Same accepted forms as slack's `since`
/// and claude's.
fn parse_since_secs(s: &str) -> Result<i64> {
    let t = datalib_time::parse_strict(s)
        .or_else(|_| datalib_time::parse_yyyy_mm_dd_assumed_utc(s))
        .with_context(|| format!("expected RFC 3339 or YYYY-MM-DD, got {s:?}"))?;
    Ok(t.inner().timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn iso_for_epoch(epoch: f64) -> String {
        let micros = (epoch * 1_000_000.0).round() as i64;
        DateTime::from_timestamp_micros(micros)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S%.6f+00:00")
            .to_string()
    }

    #[test]
    fn update_time_secs_matches_across_listing_and_detail_shapes() {
        // The exact bug this guards: the detail endpoint hands back a
        // Unix-epoch float, the listing endpoint the same instant as an
        // ISO-8601 string. Both must canonicalize to the same second.
        let epoch = 1_710_959_331.420159_f64;
        let detail = json!(epoch);
        let listing = json!(iso_for_epoch(epoch));
        assert_eq!(update_time_secs(&detail), Some(1_710_959_331));
        assert_eq!(update_time_secs(&detail), update_time_secs(&listing));
    }

    /// The archived listing follows the active one, so the newest are
    /// found by update time, not by place; one with no time is never
    /// taken before one with a time.
    #[test]
    fn the_newest_are_chosen_by_update_time_across_both_listings() {
        let listed: Vec<Listed> = ["active-old", "archived-new", "undated", "active-new"]
            .into_iter()
            .map(|id| Listed::new(id, None::<String>))
            .collect();
        let at = [Some(10), Some(30), None, Some(20)];
        let keys =
            |n| -> Vec<String> { newest(&listed, &at, n).into_iter().map(|l| l.key).collect() };
        assert_eq!(keys(2), ["archived-new", "active-new"]);
        assert_eq!(keys(4).last().map(String::as_str), Some("undated"));
        assert!(keys(0).is_empty());
    }

    /// The version a conversation is held at is the same whether the
    /// listing or the detail named it, sub-second drift between the two
    /// collapsed away; a stamp that will not parse is kept as written.
    #[test]
    fn a_version_is_the_same_from_the_listing_and_the_detail() {
        let epoch = 1_710_959_331.420159_f64;
        assert_eq!(
            version_of(Some(&json!(epoch))).as_deref(),
            Some("1710959331")
        );
        assert_eq!(
            version_of(Some(&json!(iso_for_epoch(epoch)))),
            version_of(Some(&json!(epoch + 0.4)))
        );
        assert_eq!(
            version_of(Some(&json!("garbage"))).as_deref(),
            Some("garbage")
        );
        assert_eq!(version_of(None), None);
        assert_eq!(version_of(Some(&Value::Null)), None);
    }

    #[test]
    fn parse_since_secs_accepts_date_and_rfc3339() {
        // 2024-03-20T00:00:00Z
        assert_eq!(parse_since_secs("2024-03-20").unwrap(), 1_710_892_800);
        assert_eq!(
            parse_since_secs("2024-03-20T18:28:51Z").unwrap(),
            1_710_959_331
        );
        // Offsets are honored: 18:28:51+02:00 is 16:28:51Z.
        assert_eq!(
            parse_since_secs("2024-03-20T18:28:51+02:00").unwrap(),
            1_710_952_131
        );
        assert!(parse_since_secs("not-a-date").is_err());
    }

    #[test]
    fn since_cutoff_compares_at_seconds_grain_with_listing_shape() {
        // The scope filter compares `update_time_secs(listing item)`
        // against the parsed cutoff — same grain as the version, so a
        // listing ISO string on the cutoff second is in scope.
        let cutoff = parse_since_secs("2024-03-20T18:28:51Z").unwrap();
        let on_boundary = json!(iso_for_epoch(1_710_959_331.9));
        let just_before = json!(iso_for_epoch(1_710_959_330.1));
        assert!(update_time_secs(&on_boundary).unwrap() >= cutoff);
        assert!(update_time_secs(&just_before).unwrap() < cutoff);
    }

    /// Each file once, with what the message says of it.
    #[test]
    fn attachment_targets_name_each_file_once() {
        let conv = json!({"mapping": {
            "n1": {"message": {"metadata": {"attachments": [
                {"id": "f-1", "name": "a.txt", "mime_type": "text/plain"},
                {"id": "f-1", "name": "a.txt", "mime_type": "text/plain"},
            ]}, "content": {"parts": [
                {"content_type": "image_asset_pointer", "asset_pointer": "file-service://f-2"},
            ]}}},
        }});
        let ids: Vec<(String, Option<String>)> = attachment_targets(&conv)
            .into_iter()
            .map(|f| (f.id, f.mime))
            .collect();
        assert_eq!(
            ids,
            [
                ("f-1".to_string(), Some("text/plain".to_string())),
                ("f-2".to_string(), Some("image/*".to_string()))
            ]
        );
    }

    // ── unordered bags from the API ──────────────────────────────────

    /// Two fetches of an unchanged conversation must serialize
    /// identically; the API returns `safe_urls` in a varying order.
    #[test]
    fn safe_urls_are_stored_in_a_stable_order() {
        let one = json!({
            "conversation_id": "c1",
            "safe_urls": ["https://openai.com", "https://chatgpt.com"],
            "blocked_urls": ["https://b.example", "https://a.example"],
        });
        let other_order = json!({
            "conversation_id": "c1",
            "safe_urls": ["https://chatgpt.com", "https://openai.com"],
            "blocked_urls": ["https://a.example", "https://b.example"],
        });
        assert_eq!(
            canonicalize_conversation_payload(&one),
            canonicalize_conversation_payload(&other_order),
            "the same urls in a different order must canonicalize the same"
        );
    }

    /// Sorting, not dropping: a url that goes away is a real change and
    /// must still show up as one.
    #[test]
    fn safe_urls_keep_their_contents() {
        let full = json!({"safe_urls": ["b", "a", "c"]});
        let fewer = json!({"safe_urls": ["a", "b"]});
        assert_eq!(
            canonicalize_conversation_payload(&full)["safe_urls"],
            json!(["a", "b", "c"]),
            "every url is kept, in sorted order"
        );
        assert_ne!(
            canonicalize_conversation_payload(&full),
            canonicalize_conversation_payload(&fewer),
            "a removed url must still read as a change"
        );
    }

    /// The ordered arrays must not be touched: `children` is branch
    /// order and `parts` is reading order.
    #[test]
    fn canonicalize_leaves_ordered_arrays_alone() {
        let payload = json!({
            "mapping": {"root": {"children": ["m2", "m1"], "message": {"content": {"parts": ["z", "a"]}}}},
        });
        assert_eq!(canonicalize_conversation_payload(&payload), payload);
    }

    /// A conversation without the field, with `null` in it (the API
    /// sends `"plugin_ids": null`), or with something unexpected, passes
    /// through rather than panicking — this runs on every conversation
    /// of every sync.
    #[test]
    fn canonicalize_tolerates_a_missing_or_odd_field() {
        let none = json!({"conversation_id": "c1"});
        assert_eq!(canonicalize_conversation_payload(&none), none);
        let null = json!({"plugin_ids": null});
        assert_eq!(canonicalize_conversation_payload(&null), null);
        let odd = json!({"safe_urls": "not-an-array"});
        assert_eq!(canonicalize_conversation_payload(&odd), odd);
        let mixed = json!({"safe_urls": [2, "a", 1]});
        assert_eq!(
            canonicalize_conversation_payload(&mixed)["safe_urls"],
            json!([1, 2, "a"]),
            "mixed types still get a total order rather than panicking"
        );
    }
}
