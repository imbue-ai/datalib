//! Google Chat downloader: mirror the spaces the signed-in Workspace
//! account is in, direct messages among them, into raw JSON tables.
//!
//! A run lists the spaces, each naming when its newest message was sent,
//! so a space with nothing new costs no request for its messages. It
//! lists a space's members when that is due. It walks what is owed of
//! every space's history newest first across them all, a page at a time,
//! each page stored with the stretch of time it shows read whole. Then it
//! reads each space's change feed for its edits, reactions and deletions,
//! and where the feed does not reach or answer, reads the space's newest
//! messages again. INGEST.md has the full description.

pub mod api;
pub mod db;
pub mod events;
pub mod files;
pub mod schema_raw;
pub mod select;
pub mod times;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::Result;
use datalib_etl::download_problems::RunProblem;
use datalib_etl::raw_store::{Batch, Sealer};
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl_google_chat_config::{
    GoogleChatSync, DEFAULT_LIST_EVERY_HOURS, DEFAULT_REFRESH_EVERY_MINUTES,
};
use datalib_etl_web::coverage::{self, Span};
use datalib_etl_web::history_walk::{self as walk, Walk};
use datalib_etl_web::http::{HttpRequest, LatchkeySettings};
use datalib_etl_web::latchkey::account_in_use;
use datalib_etl_web::owed;
use datalib_etl_web::owed_files::{HeldFiles, SizeLimit};
use datalib_etl_web::run_ended::{self, RunEnded};
use datalib_time::IsoOffsetTimestamp;
use jiff::SignedDuration;
use serde::Serialize;
use serde_json::Value;

pub use api::ChatError;
pub use db::{db_path_for, RawDb};

use db::{name_of, Stamp};
use events::{Change, Plan};
use schema_raw::{events_scope, history_scope, ATTACHMENTS};

/// Files asked for at once.
const FILES_AT_ONCE: usize = 3;
/// Bytes of files held in memory before they are written.
const FILE_FLUSH_BYTES: usize = 32 << 20;

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub latchkey: LatchkeySettings,
    /// The store this run writes into, opened and closed by the caller
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    pub sync: GoogleChatSync,
    pub size_limit: SizeLimit,
    /// The run's clock: what an offset in `since`, the change feed's
    /// reach and a listing's age are counted from.
    pub now: IsoOffsetTimestamp,
    pub progress: datalib_etl::progress::Progress,
    pub control: datalib_etl::control::DownloadControl,
    pub sealer: Option<Sealer>,
}

impl FetchOptions {
    pub fn new(db: RawDb, now: IsoOffsetTimestamp) -> Self {
        FetchOptions {
            db,
            now,
            latchkey: LatchkeySettings::default(),
            sync: GoogleChatSync::default(),
            size_limit: SizeLimit::default(),
            progress: datalib_etl::progress::Progress::noop(),
            control: datalib_etl::control::DownloadControl::default(),
            sealer: None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct FetchSummary {
    /// Spaces listed and wanted.
    pub spaces: usize,
    /// Of those, the ones whose history owed anything.
    pub walked: usize,
    pub messages: usize,
    /// Events read from the spaces' change feeds.
    pub events: usize,
    /// Messages deleted upstream, and so here.
    pub pruned: usize,
    pub files: usize,
    pub requests: u64,
}

impl FetchSummary {
    pub fn line(&self) -> String {
        format!(
            "spaces={} walked={} messages={} events={} pruned={} files={} requests={}",
            self.spaces,
            self.walked,
            self.messages,
            self.events,
            self.pruned,
            self.files,
            self.requests
        )
    }
}

/// A space to sync: its name, and when its newest message was sent, as
/// listed.
#[derive(Debug, Clone)]
struct Space {
    name: String,
    tip: Option<u64>,
}

fn space_of(listed: &Value) -> Option<Space> {
    Some(Space {
        name: name_of(listed)?.to_string(),
        tip: listed
            .get("lastActiveTime")
            .and_then(Value::as_str)
            .and_then(times::parse),
    })
}

/// What a space's walk owes its change feed once it has read far enough.
#[derive(Debug, Clone, Copy)]
enum Owes {
    /// Its first read: the feed is covered up to the run's start once its
    /// newest page is stored.
    FirstRead,
    /// A re-read from `from`: the feed is covered from there once the
    /// re-read reaches it.
    Reread { from: u64 },
}

/// Why a space's change feed was not read.
enum Unread {
    /// The space or the project does not answer it: its messages are read
    /// again instead.
    Refused,
    /// A failure that is in `problems`, or a stop: the next run asks again.
    Later,
}

struct Ctx<'a> {
    opts: &'a FetchOptions,
    found: &'a RunProblems,
    /// No message made before this is asked for.
    floor: u64,
    now: u64,
    requests: AtomicU64,
    downloaded: AtomicUsize,
    held_files: HeldFiles,
    /// No space's change feed answers: its project has no Chat app.
    no_chat_app: bool,
    owes: HashMap<String, Owes>,
    /// Every read and write of the store goes through this until the run
    /// ends: it holds the store's one connection between seals.
    writes: Batch<'a>,
}

impl Ctx<'_> {
    fn stopped(&self) -> bool {
        self.opts.control.stop.requested()
    }

    /// The answer, the error that is this request's alone, or `None`
    /// when the run was told to stop.
    async fn send(&mut self, req: HttpRequest) -> Result<Option<Result<Value, ChatError>>> {
        if self.stopped() {
            return Ok(None);
        }
        self.requests.fetch_add(1, Ordering::Relaxed);
        match api::send(req, &self.opts.latchkey).await {
            Ok(answer) => Ok(Some(Ok(answer))),
            Err(_) if self.stopped() => Ok(None),
            Err(e) if e.ends_the_run() => Err(RunEnded::new(&e, e.upstream()).into()),
            Err(e) => Ok(Some(Err(e))),
        }
    }

    /// The answer, or `None` where the run should do without it: it was
    /// told to stop, or this one thing failed and is in `problems` under
    /// `name`.
    async fn ask(&mut self, name: &str, req: HttpRequest) -> Result<Option<Value>> {
        Ok(match self.send(req).await? {
            Some(Ok(answer)) => Some(answer),
            Some(Err(e)) => {
                self.found_error(name, &e);
                None
            }
            None => None,
        })
    }

    fn found_error(&self, name: &str, e: &ChatError) {
        if e.retrying_changes_nothing() {
            self.found.listing_cut_off(name, e.to_string());
        } else {
            self.found.listing(name, e.to_string());
        }
    }

    /// Whether the listing `key` is due again.
    async fn due(&mut self, key: &str, every: SignedDuration) -> Result<bool> {
        let age = db::SWEEPS
            .age(&mut **self.writes.tx().await?, key, &self.opts.now)
            .await?;
        Ok(age.is_none_or(|age| age >= every))
    }

    /// Who the account is: the Chat API never says, so it is the latchkey
    /// account the requests go out as. A run that cannot learn it goes on
    /// without it: a space's messages do not need it.
    async fn account(&mut self) -> Result<()> {
        let name = match account_in_use(api::LATCHKEY_SERVICE, &self.opts.latchkey).await {
            Ok(Some(name)) => name,
            Ok(None) => return Ok(()),
            Err(e) => {
                self.found.listing("account", format!("{e:#}"));
                return Ok(());
            }
        };
        let now = self.opts.now.clone();
        db::write_account(self.writes.tx().await?, &name, &now).await?;
        self.writes.wrote(1).await?;
        Ok(())
    }

    /// Every space the account is in, and whether the listing was whole.
    async fn list_spaces(&mut self) -> Result<(Vec<Value>, bool)> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let Some(page) = self
                .ask("spaces", api::spaces_request(token.as_deref()))
                .await?
            else {
                return Ok((out, false));
            };
            out.extend(list(&page, "spaces"));
            token = next_page(&page);
            if token.is_none() {
                return Ok((out, true));
            }
        }
    }

    /// The spaces the config takes, each stored as listed.
    async fn spaces(&mut self) -> Result<Vec<Space>> {
        let (listed, whole) = self.list_spaces().await?;
        let (chosen, problems) = select::spaces(&listed, self.opts.sync.spaces.as_deref());
        if whole {
            self.found.config(problems);
        }
        let now = self.opts.now.clone();
        let refs: Vec<&Value> = chosen.iter().collect();
        db::write_spaces(self.writes.tx().await?, &refs, &now).await?;
        self.writes.wrote(refs.len() as u64).await?;
        Ok(chosen.iter().filter_map(space_of).collect())
    }

    /// A space's members, listed again when that is due or `now`. A
    /// space that refuses its members (a direct message with a deleted
    /// account) is left as it is, with no problem: nothing can be done
    /// about it.
    async fn members(&mut self, space: &str, now: bool) -> Result<()> {
        let key = format!("members:{space}");
        let hours = self.opts.sync.list_every_hours;
        let every = SignedDuration::from_hours(hours.unwrap_or(DEFAULT_LIST_EVERY_HOURS));
        if !now && !self.due(&key, every).await? {
            return Ok(());
        }
        let name = format!("members of {space}");
        let mut members = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let req = api::members_request(space, token.as_deref());
            match self.send(req).await? {
                None => return Ok(()),
                Some(Err(ChatError::NoAccess(_))) => break,
                Some(Err(e)) => {
                    self.found_error(&name, &e);
                    return Ok(());
                }
                Some(Ok(page)) => {
                    members.extend(list(&page, "memberships"));
                    token = next_page(&page);
                    if token.is_some() {
                        continue;
                    }
                    let run_now = self.opts.now.clone();
                    let tx = self.writes.tx().await?;
                    db::replace_members(tx, space, &members, &run_now).await?;
                    self.writes.wrote(members.len().max(1) as u64).await?;
                    break;
                }
            }
        }
        let run_now = self.opts.now.clone();
        db::SWEEPS
            .record(&mut **self.writes.tx().await?, &key, &run_now)
            .await?;
        Ok(())
    }

    /// The walk `space` owes, if any, reading it again from `reread_from`.
    async fn walk_of(&mut self, space: &Space, reread_from: Option<u64>) -> Result<Option<Walk>> {
        let tip = space.tip.unwrap_or(self.now);
        let held =
            coverage::held(&mut **self.writes.tx().await?, &history_scope(&space.name)).await?;
        let stretches = walk::owed(self.floor, tip, &held, reread_from);
        Ok((!stretches.is_empty()).then(|| Walk::new(&space.name, stretches, None)))
    }

    /// What `spaces` owe: each one's walk, and the spaces whose change
    /// feed is read after.
    async fn plan(&mut self, spaces: &[Space]) -> Result<(Vec<Walk>, Vec<(Space, u64)>)> {
        let every = self
            .opts
            .sync
            .refresh_every_minutes
            .unwrap_or(DEFAULT_REFRESH_EVERY_MINUTES);
        let every = u64::try_from(every).unwrap_or_default() * 60_000_000;
        let mut walks = Vec::new();
        let mut feeds = Vec::new();
        for space in spaces {
            let tx = self.writes.tx().await?;
            let read_to =
                events::read_up_to(&coverage::held(&mut **tx, &events_scope(&space.name)).await?);
            let plan = events::plan(read_to, space.tip, self.now, every);
            let reread_from = match plan {
                Plan::Reread { from } => Some(events::reread_start(from)),
                _ => None,
            };
            let walk = self.walk_of(space, reread_from).await?;
            match (plan, &walk) {
                (Plan::FirstRead, Some(_)) => {
                    self.owes.insert(space.name.clone(), Owes::FirstRead);
                }
                (Plan::FirstRead, None) => {
                    // Its history is held and its feed never read, or it
                    // has nothing made since `since`: the feed is read as
                    // far back as it reaches.
                    let from = self.now.saturating_sub(events::REACH);
                    feeds.push((space.clone(), from));
                }
                (Plan::Reread { from }, _) => {
                    self.owes.insert(space.name.clone(), Owes::Reread { from });
                }
                (Plan::Read { from }, _) => feeds.push((space.clone(), from)),
                (Plan::Nothing, _) => {}
            }
            walks.extend(walk);
        }
        Ok((walks, feeds))
    }

    async fn walk_all(&mut self, mut walks: Vec<Walk>, s: &mut FetchSummary) -> Result<()> {
        s.walked += walks.len();
        self.opts.progress.set_message("messages");
        // Newest first across every space, so a run cut off part way has
        // the newest of the account rather than the whole of whichever
        // spaces came first.
        while let Some(i) = (0..walks.len())
            .filter(|i| walks[*i].next_key().is_some())
            .max_by_key(|i| (walks[*i].next_key(), std::cmp::Reverse(*i)))
        {
            if self.stopped() {
                return Ok(());
            }
            let space = walks[i].channel_id.clone();
            let req = api::messages_request(&space, walks[i].next_before());
            let Some(page) = self.ask(&format!("messages of {space}"), req).await? else {
                // The next run owes what this one did not read.
                walks.swap_remove(i);
                continue;
            };
            self.store_page(&mut walks[i], list(&page, "messages"), s)
                .await?;
        }
        Ok(())
    }

    /// One page of one space, with the stretch of time it shows read
    /// whole; then its files.
    async fn store_page(
        &mut self,
        walk: &mut Walk,
        page: Vec<Value>,
        s: &mut FetchSummary,
    ) -> Result<()> {
        let space = walk.channel_id.clone();
        let made: Vec<u64> = page.iter().filter_map(times::create_time).collect();
        let Some(page_read) = walk.page(&made) else {
            return Ok(());
        };
        let kept: Vec<&Value> = page
            .iter()
            .filter(|m| times::create_time(m).is_some_and(|t| t >= page_read.floor))
            .collect();
        let seen: Vec<String> = page.iter().filter_map(db::key_of).collect();
        let stamp = match page_read.reread {
            Some(_) => Stamp::FirstSeen,
            None => Stamp::Fetched,
        };
        let now = self.opts.now.clone();
        let feed_to = events::read_to(self.now);
        let owes = self.owes.get(&space).copied();
        let tx = self.writes.tx().await?;
        db::write_messages(tx, &kept, stamp, &now).await?;
        if let Some((lo, below)) = page_read.reread {
            s.pruned += db::prune_messages(tx, &space, lo, below, &seen).await?;
        }
        coverage::cover(tx, &history_scope(&space), page_read.span).await?;
        let feed_from = match owes {
            Some(Owes::FirstRead) => Some(feed_to),
            Some(Owes::Reread { from }) if page_read.refreshed => Some(from),
            _ => None,
        };
        if let Some(from) = feed_from.filter(|from| *from <= feed_to) {
            let span = Span::new(walk::key(from), walk::key(feed_to));
            coverage::cover(tx, &events_scope(&space), span).await?;
            self.owes.remove(&space);
        }
        s.messages += kept.len();
        self.opts.progress.inc(kept.len() as u64);
        self.writes.wrote(kept.len().max(1) as u64).await?;
        if self.opts.sync.media {
            let keys: Vec<String> = kept.iter().filter_map(|m| db::key_of(m)).collect();
            self.files(Some(&keys)).await?;
        }
        Ok(())
    }

    /// Reads `space`'s change feed after `from`, applying each page as it
    /// comes, and covers it once the last page is applied. Whether the
    /// members changed.
    async fn read_feed(
        &mut self,
        space: &str,
        from: u64,
        s: &mut FetchSummary,
    ) -> Result<Result<bool, Unread>> {
        if self.no_chat_app {
            return Ok(Err(Unread::Refused));
        }
        let to = events::read_to(self.now);
        if to <= from {
            return Ok(Ok(false));
        }
        let name = format!("changes of {space}");
        let mut members = false;
        let mut token: Option<String> = None;
        loop {
            let req = api::events_request(space, from, to, token.as_deref());
            let page = match self.send(req).await? {
                None => return Ok(Err(Unread::Later)),
                Some(Ok(page)) => page,
                Some(Err(ChatError::NoAccess(_) | ChatError::Gone(_))) => {
                    return Ok(Err(Unread::Refused))
                }
                Some(Err(e @ ChatError::NoChatApp(_))) => {
                    self.no_chat_app = true;
                    self.found
                        .push(RunProblem::forbidden("changes", e.to_string()));
                    return Ok(Err(Unread::Refused));
                }
                Some(Err(e)) => {
                    self.found_error(&name, &e);
                    return Ok(Err(Unread::Later));
                }
            };
            let happened = list(&page, "spaceEvents");
            s.events += happened.len();
            let changes: Vec<Change> = happened.iter().flat_map(events::changes).collect();
            members |= changes.iter().any(|c| matches!(c, Change::Members));
            let Some(reacted) = self.reread_reacted(&name, &changes).await? else {
                return Ok(Err(Unread::Later));
            };
            token = next_page(&page);
            let now = self.opts.now.clone();
            let tx = self.writes.tx().await?;
            for change in &changes {
                match change {
                    Change::Message(m) => {
                        db::write_messages(tx, &[m], Stamp::Fetched, &now).await?
                    }
                    Change::Deleted(name) => {
                        s.pruned += usize::from(db::delete_message_named(tx, name).await?);
                    }
                    Change::Reacted(_) | Change::Members => {}
                }
            }
            for (name, message) in &reacted {
                match message {
                    Some(m) => db::write_messages(tx, &[m], Stamp::Fetched, &now).await?,
                    None => {
                        s.pruned += usize::from(db::delete_message_named(tx, name).await?);
                    }
                }
            }
            if token.is_none() {
                let span = Span::new(walk::key(from), walk::key(to));
                coverage::cover(tx, &events_scope(space), span).await?;
            }
            self.writes.wrote(changes.len().max(1) as u64).await?;
            if token.is_none() {
                return Ok(Ok(members));
            }
        }
    }

    /// Each message whose reactions changed, as it is now; `None` for
    /// one deleted since. `None` for the whole when one could not be read.
    async fn reread_reacted(
        &mut self,
        name: &str,
        changes: &[Change],
    ) -> Result<Option<Vec<(String, Option<Value>)>>> {
        let deleted: HashSet<&str> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Deleted(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        let reacted: BTreeSet<&str> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Reacted(n) => Some(n.as_str()),
                _ => None,
            })
            .filter(|n| !deleted.contains(n))
            .collect();
        let mut out = Vec::with_capacity(reacted.len());
        for message in reacted {
            match self.send(api::message_request(message)).await? {
                None => return Ok(None),
                Some(Ok(m)) => out.push((message.to_string(), Some(m))),
                Some(Err(ChatError::Gone(_))) => out.push((message.to_string(), None)),
                Some(Err(e)) => {
                    self.found_error(name, &e);
                    return Ok(None);
                }
            }
        }
        Ok(Some(out))
    }

    /// The owed files of `message_keys`, or of every stored message.
    async fn files(&mut self, message_keys: Option<&[String]>) -> Result<()> {
        if self.stopped() {
            return Ok(());
        }
        let owed_files = db::owed_files(self.writes.tx().await?, message_keys).await?;
        if owed_files.is_empty() {
            return Ok(());
        }
        // The newest message's first.
        let listed: Vec<owed::Listed> = owed_files
            .keys()
            .rev()
            .map(|k| owed::Listed::new(k.clone(), None::<String>))
            .collect();
        let fetcher = files::FileFetcher {
            db: &self.opts.db,
            latchkey: &self.opts.latchkey,
            size_limit: self.opts.size_limit.clone(),
            owed: owed_files,
            held: &self.held_files,
            requests: &self.requests,
            downloaded: &self.downloaded,
        };
        let the_loop = owed::Loop {
            pool: self.opts.db.pool(),
            table: ATTACHMENTS,
            phase: "files",
            stop: &self.opts.control.stop,
            found: self.found,
            sealer: self.opts.sealer.as_ref(),
            batch: 1,
            concurrency: FILES_AT_ONCE,
            flush: 16,
            flush_bytes: FILE_FLUSH_BYTES,
            failures_in_a_row: 0,
        };
        owed::drain_into(&the_loop, &mut self.writes, listed, &fetcher).await?;
        Ok(())
    }
}

/// The records of a listing's page under `key`; Google leaves the key
/// out of a page with none.
fn list(page: &Value, key: &str) -> Vec<Value> {
    page.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn next_page(page: &Value) -> Option<String> {
    page.get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(String::from)
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let sealer = opts.sealer.clone();
    let now = opts.now.clone();
    run_problems::collecting_sealed(&pool, &stop, sealer.as_ref(), &now, |found| {
        download(opts, found)
    })
    .await
}

async fn download(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let db = opts.db.clone();
    let floor = match &opts.sync.since {
        Some(since) => {
            let at = datalib_time::TimeBound::absolute(since, &opts.now)?;
            times::from_millis(datalib_time::parse_with_assumed_utc(&at)?.to_unix_millis())
        }
        None => 0,
    };
    let mut ctx = Ctx {
        opts: &opts,
        found: &found,
        floor,
        now: times::from_millis(opts.now.to_unix_millis()),
        requests: AtomicU64::new(0),
        downloaded: AtomicUsize::new(0),
        held_files: Mutex::new(HashMap::new()),
        no_chat_app: false,
        owes: HashMap::new(),
        writes: Batch::new(db.pool(), opts.sealer.as_ref()),
    };
    let mut s = FetchSummary::default();
    let result = run_phases(&mut ctx, &mut s).await;
    let result = run_ended::record_run_ended(result, "Google Chat", s.spaces > 0, &found);
    s.requests = ctx.requests.load(Ordering::Relaxed);
    s.files = ctx.downloaded.load(Ordering::Relaxed);
    let result = ctx.writes.finish_or_roll_back(result).await;
    found.summarize_run(&s);
    result.map(|()| s)
}

async fn run_phases(ctx: &mut Ctx<'_>, s: &mut FetchSummary) -> Result<()> {
    ctx.opts.progress.set_message("listing");
    ctx.account().await?;
    let spaces = ctx.spaces().await?;
    s.spaces = spaces.len();
    *ctx.held_files.lock().unwrap() = db::held_files(ctx.writes.tx().await?).await?;
    for space in &spaces {
        ctx.members(&space.name, false).await?;
    }
    let (walks, feeds) = ctx.plan(&spaces).await?;
    ctx.walk_all(walks, s).await?;

    ctx.opts.progress.set_message("changes");
    let mut rereads = Vec::new();
    for (space, from) in feeds {
        if ctx.stopped() {
            return Ok(());
        }
        match ctx.read_feed(&space.name, from, s).await? {
            Ok(true) => ctx.members(&space.name, true).await?,
            Ok(false) | Err(Unread::Later) => {}
            Err(Unread::Refused) => {
                ctx.owes.insert(space.name.clone(), Owes::Reread { from });
                let start = events::reread_start(from);
                rereads.extend(ctx.walk_of(&space, Some(start)).await?);
            }
        }
    }
    ctx.walk_all(rereads, s).await?;

    if ctx.opts.sync.media {
        // What an earlier run left: stopped before its files, failed, or
        // ran with `media` off.
        ctx.files(None).await?;
    }
    Ok(())
}
