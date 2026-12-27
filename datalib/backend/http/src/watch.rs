//! What changed in the data root, pushed instead of polled.
//!
//! Rides one SSE connection, as named `root` frames, so a client has one
//! connection, one reconnect policy, and one heartbeat to judge liveness by. A frame names a *dataset* a reader fetches, not the
//! file that moved: one file can feed several readers, and one file —
//! the run store — is written by two processes for two audiences. The
//! filesystem says a file moved; the store says which of its parts did
//! (`datalib_runs::versions`); this module turns both into the datasets
//! to fetch again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use datalib_runs::StorePart;
use notify::{EventKind, RecursiveMode, Watcher};
use serde::Serialize;
use strum::VariantArray;
use tokio::sync::broadcast;
use tokio::time::Instant;

/// How often to publish a [`RootEvent::Heartbeat`] on an otherwise
/// silent stream.
pub const HEARTBEAT: Duration = Duration::from_secs(10);

/// The watch's clocks, which a test sets to zero.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How long to hold a burst of filesystem events before publishing.
    pub debounce: Duration,
    /// The least time between two frames of a dataset that carries a
    /// step's progress (`manage.rows`, `requests`). While a step runs the
    /// runner records its progress several times a second, and every frame
    /// is a refetch by every reader holding the stream; once a second is
    /// live enough.
    pub progress_every: Duration,
    pub heartbeat: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            debounce: Duration::from_millis(300),
            progress_every: Duration::from_secs(1),
            heartbeat: HEARTBEAT,
        }
    }
}

/// The name, under `system/`, of the file the watch writes to hear its
/// own watcher deliver: an FSEvents stream starts asynchronously, so a
/// watch that has been set up is not yet one that reports.
const READY_MARKER: &str = ".watch-ready";

/// How often the marker is written again until the watch hears it.
const MARKER_EVERY: Duration = Duration::from_millis(250);

/// Sleep until `at`, or forever when there is nothing to wait for.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// A dataset a reader fetches, named by the route that serves it. A card
/// subscribes to the ones it reads and refetches those, and so does an
/// app built on datalib; a change to anything else never reaches it. The
/// UI's `LiveTable` is generated from it (`ui_mirror.rs`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
pub enum Table {
    /// `GET /api/dag`: the loop's store, `system/supervisor.sqlite`,
    /// written on every step state change, whoever runs the loop.
    #[serde(rename = "dag")]
    #[strum(serialize = "dag")]
    Dag,
    /// `GET /api/manage/rows`: the join over the config, the loop's store,
    /// the run store's runs, steps, metrics and the run's own log
    /// lines, and the storage samples. Not the server's log lines: a
    /// row never reads those, and a refetch that logged a line would
    /// otherwise be the next refetch's cause.
    #[serde(rename = "manage.rows")]
    #[strum(serialize = "manage.rows")]
    ManageRows,
    /// `GET /api/runs`: which runs exist and which steps took part.
    #[serde(rename = "runs")]
    #[strum(serialize = "runs")]
    Runs,
    /// `GET /api/requests` and `GET /api/requests/{id}`: the loop's
    /// store and each step's progress in its current run. What an app
    /// waiting on the sync it asked for reads again.
    #[serde(rename = "requests")]
    #[strum(serialize = "requests")]
    Requests,
    /// `GET /api/processes`: a process started or ended — a step's new
    /// attempt, a runner, a page. Not a step's progress, which moves
    /// several times a second while it runs.
    #[serde(rename = "processes")]
    #[strum(serialize = "processes")]
    Processes,
    /// `GET /api/log` and a run's log: any line, from either writer.
    #[serde(rename = "log")]
    #[strum(serialize = "log")]
    Log,
    /// `GET /api/pipeline/storage`: the sampler walked the root.
    #[serde(rename = "storage")]
    #[strum(serialize = "storage")]
    Storage,
    /// `GET /api/pipeline/disk`: the free space on the root's disk moved,
    /// or crossed the config's floor (`disk_free`). Apart from `storage`,
    /// which the Manage rows refetch on, since this one comes on a timer.
    #[serde(rename = "disk")]
    #[strum(serialize = "disk")]
    Disk,
    /// `GET /api/pipeline/model_starts`: the search model started on a mac's
    /// GPU, in a step or an applet.
    #[serde(rename = "model_starts")]
    #[strum(serialize = "model_starts")]
    ModelStarts,
    /// What a person curated: a store under `datalib_curated/` (the
    /// contacts app's, the Annotations app's) published a new commit. A
    /// draft's autosave is no commit, so it sends none.
    #[serde(rename = "curated")]
    #[strum(serialize = "curated")]
    Curated,
}

impl Table {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// Something in the data root moved, or the stream is still alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RootEvent {
    /// `<root>/config.toml` was written — by this server's own
    /// `PUT /api/config`, by an agent, or by hand in an editor. The
    /// datasets the config feeds are reported beside it as
    /// [`RootEvent::TableChanged`] frames.
    ConfigChanged,
    /// A dataset's inputs moved; fetch it again. Payload-free like the
    /// rest: every consumer already diffs what it fetches.
    TableChanged { table: Table },
    /// A component appeared, changed or vanished under
    /// `system/frontend/`.
    FrontendChanged,
    /// The grid index
    /// (`unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`)
    /// has a new generation. The index step raises it once per transaction
    /// that changes what a reader sees: one for each source whose rows it
    /// changed, one for each source no longer among its inputs, and one
    /// for the people the search terms name when any of those happened
    /// (`etl/render/src/grid_index.rs`). Under streaming the step runs
    /// again as the renders before it seal, so this happens many times per
    /// sync, and it is how rows reach the grid while the download that
    /// produced them is still running. The generation, not the file: a write in a transaction that has
    /// not committed is not something a reader can fetch yet.
    IndexChanged,
    /// The time-series index
    /// (`unified_time_series_index/time_series_index/time_series.doltlite_db`)
    /// has a new HEAD: the time series, or their points, moved.
    TimeSeriesIndexChanged,
    /// The loop's store moved, which the prepare pass, a compaction or
    /// collection (freeing disk space) and the steps left to re-run are
    /// all read from: `/api/config`'s `upgrade` or `compaction` may be new.
    PassChanged,
    /// Nothing changed; the stream is open. See [`HEARTBEAT`].
    Heartbeat,
}

/// A [`RootEvent`] as it goes out on the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct RootFrame {
    #[serde(flatten)]
    pub event: RootEvent,
    /// Set when a request's own effect is what moved: how many requests
    /// in a row have each caused the next. A page echoes it on the
    /// refetch it makes (`loop_guard`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<u32>,
}

impl From<RootEvent> for RootFrame {
    fn from(event: RootEvent) -> Self {
        RootFrame { event, chain: None }
    }
}

/// Fan-out channel for [`RootFrame`]s. Subscribed by
/// `GET /api/sync/stream`.
pub type RootTx = broadcast::Sender<RootFrame>;

/// A file the watcher reports on. What the filesystem can say; the
/// datasets it feeds are `expand`'s business.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Moved {
    Config,
    /// The loop's store, `system/supervisor.sqlite`: heard by
    /// [`watch_supervisor_store`], not seen by the filesystem.
    Supervisor,
    RunStore,
    Frontend,
    GridIndex,
    TimeSeriesIndex,
    /// `system/model-start-ms`.
    ModelStarts,
    /// A store under `datalib_curated/`, or that tree appearing.
    Curated,
    /// The watch's own marker: it delivers.
    Ready,
}

fn classify(root: &Path, path: &Path) -> Option<Moved> {
    // The atomic-write temp files are the same change reported twice;
    // the rename that follows is the one worth reporting.
    let name = path.file_name()?.to_str()?;
    if name.ends_with(".tmp") || datalib_core::disk::is_store_lock(name) {
        return None;
    }
    if path == root.join("config.toml") {
        return Some(Moved::Config);
    }
    let system = root.join("system");
    if path.parent() == Some(system.as_path()) && name.starts_with(READY_MARKER) {
        return Some(Moved::Ready);
    }
    if path == system.join(datalib_runtime::model_starts::FILE) {
        return Some(Moved::ModelStarts);
    }
    let frontend = system.join("frontend");
    // A component lives under the directory; the directory itself
    // appearing is not one. `spawn` creates it just before arming the
    // watch, and macOS reports that creation once the stream is live.
    if path.starts_with(&frontend) && path != frontend {
        return Some(Moved::Frontend);
    }
    // `runs.sqlite-wal` / `-journal` are the same write as the
    // database itself, so match on the stem rather than equality.
    if path.parent() == Some(root.join(datalib_core::layout::RUNS_DIR_REL).as_path())
        && name.starts_with("runs.sqlite")
    {
        return Some(Moved::RunStore);
    }
    if path.parent() == Some(datalib_core::layout::index_step_dir(root).as_path())
        && name.starts_with(datalib_core::layout::GRID_DB)
    {
        return Some(Moved::GridIndex);
    }
    if path.parent() == Some(time_series_index_dir(root).as_path())
        && name.starts_with(datalib_core::layout::TIME_SERIES_DB)
    {
        return Some(Moved::TimeSeriesIndex);
    }
    let curated = datalib_core::layout::curated_dir(root);
    if path == curated || (path.starts_with(&curated) && name.contains(STORE_SUFFIX)) {
        return Some(Moved::Curated);
    }
    None
}

/// What a doltlite store's file name ends with.
const STORE_SUFFIX: &str = ".doltlite_db";

/// The datasets a part of the run store feeds.
fn tables_of(part: StorePart) -> &'static [Table] {
    match part {
        StorePart::Invocations => &[Table::Runs, Table::ManageRows, Table::Requests],
        StorePart::Metrics => &[Table::ManageRows, Table::Requests],
        StorePart::InvocationLog => &[Table::Log, Table::ManageRows],
        StorePart::ProcessLog => &[Table::Log],
        StorePart::Processes => &[Table::Processes],
    }
}

/// Which parts of the run store moved since the last look, by their
/// write counters. `seen` is updated in place. A store that was
/// replaced — a schema bump remakes the file — reads as every part
/// moving, which is right: everything a reader held is gone.
/// The run store's write counters; `None`, said in the log, when they
/// could not be read.
async fn run_store_versions(root: &Path) -> Option<BTreeMap<StorePart, i64>> {
    datalib_runs::versions(root)
        .await
        .inspect_err(|e| tracing::warn!("read the run store's write counters: {e:#}"))
        .ok()
}

fn moved_parts(
    now: &BTreeMap<StorePart, i64>,
    seen: &mut BTreeMap<StorePart, i64>,
) -> Vec<StorePart> {
    let moved = now
        .iter()
        .filter(|(part, v)| seen.get(part) != Some(v))
        .map(|(part, _)| *part)
        .collect();
    *seen = now.clone();
    moved
}

/// What the watcher remembers between bursts, so a burst reports what
/// moved and not what a file already held.
struct Seen {
    /// The run store's write counters as of the last burst.
    runs: BTreeMap<StorePart, i64>,
    /// The grid index's generation as of the last burst.
    index_head: Option<String>,
    /// The time-series index's HEAD as of the last burst.
    time_series_head: Option<String>,
    /// Each curated store's `main` as of the last burst.
    curated_heads: BTreeMap<PathBuf, String>,
}

impl Seen {
    async fn now(root: &Path) -> Seen {
        Seen {
            runs: run_store_versions(root).await.unwrap_or_default(),
            index_head: index_head(root).await.unwrap_or(None),
            time_series_head: time_series_head(root).await.unwrap_or(None),
            curated_heads: curated_heads(root).await,
        }
    }
}

/// A burst's frames. What moved outside the server's own log goes out
/// plain. What only the server's log moved goes out carrying `chain` —
/// a frame some other write would have sent anyway was not caused by
/// any request, so it starts nothing.
fn frames(
    elsewhere: HashSet<RootEvent>,
    server_log_only: HashSet<RootEvent>,
    chain: Option<u32>,
) -> HashSet<RootFrame> {
    let caused: Vec<RootFrame> = server_log_only
        .into_iter()
        .filter(|e| !elsewhere.contains(e))
        .map(|event| RootFrame { event, chain })
        .collect();
    elsewhere
        .into_iter()
        .map(RootFrame::from)
        .chain(caused)
        .collect()
}

/// The least time between two frames of this event, when it has one.
fn min_interval(event: RootEvent, timing: &Timing) -> Option<Duration> {
    match event {
        RootEvent::TableChanged {
            table: Table::ManageRows | Table::Requests,
        } => Some(timing.progress_every),
        _ => None,
    }
}

/// Holds back a frame that comes sooner than [`min_interval`] after the
/// last one of its event, and lets it out when that interval is up. The
/// first frame after a quiet spell goes at once; a stream of them goes
/// once per interval, the last one included, so nothing is lost.
#[derive(Default)]
struct Throttle {
    timing: Timing,
    last_sent: HashMap<RootEvent, Instant>,
    /// Held frames' events, with the chain they would carry.
    held: HashMap<RootEvent, Option<u32>>,
}

impl Throttle {
    /// `Some` to send now; `None` when held.
    fn offer(&mut self, frame: RootFrame, now: Instant) -> Option<RootFrame> {
        let Some(every) = min_interval(frame.event, &self.timing) else {
            return Some(frame);
        };
        let chain = match self.held.remove(&frame.event) {
            Some(held) => merge_chain(held, frame.chain),
            None => frame.chain,
        };
        let open = self
            .last_sent
            .get(&frame.event)
            .is_none_or(|&at| now >= at + every);
        if open {
            self.last_sent.insert(frame.event, now);
            Some(RootFrame {
                event: frame.event,
                chain,
            })
        } else {
            self.held.insert(frame.event, chain);
            None
        }
    }

    /// The held frames whose interval is up by `now`.
    fn due(&mut self, now: Instant) -> Vec<RootFrame> {
        let ready: Vec<RootEvent> = self
            .held
            .keys()
            .filter(|e| self.release_at(**e).is_some_and(|at| now >= at))
            .copied()
            .collect();
        ready
            .into_iter()
            .map(|event| {
                let chain = self.held.remove(&event).flatten();
                self.last_sent.insert(event, now);
                RootFrame { event, chain }
            })
            .collect()
    }

    /// When the next held frame is due; `None` when nothing is held.
    fn next_due(&self) -> Option<Instant> {
        self.held.keys().filter_map(|e| self.release_at(*e)).min()
    }

    fn release_at(&self, event: RootEvent) -> Option<Instant> {
        Some(*self.last_sent.get(&event)? + min_interval(event, &self.timing)?)
    }
}

/// Two frames of one event folded into one. A frame with no chain is one
/// something other than a request would have sent anyway, so it wins.
fn merge_chain(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    Some(a?.max(b?))
}

/// The grid index's generation, or `None` when there is no index or its
/// writer has yet to make the row; `Err` when there is an index and its
/// generation could not be read, which says nothing about whether it
/// moved. Opened read-only for the look and closed again: a handle held
/// across a rebuild would point at a file that is gone.
async fn index_head(root: &Path) -> anyhow::Result<Option<String>> {
    let path = datalib_core::layout::grid_index_db(root);
    if !path.exists() {
        return Ok(None);
    }
    let pool = datalib_pin::open_reader_on_main(&path).await?;
    let generation = datalib_pin::generation(&pool).await;
    pool.close().await;
    Ok(generation?)
}

async fn time_series_head(root: &Path) -> anyhow::Result<Option<String>> {
    store_head(&datalib_core::layout::time_series_index_db(root)).await
}

/// The directory the time-series index's store is in.
fn time_series_index_dir(root: &Path) -> PathBuf {
    datalib_core::layout::unified_time_series_index_dir(root)
        .join(datalib_core::layout::TIME_SERIES_INDEX_DIR)
}

async fn store_head(path: &Path) -> anyhow::Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let pool = datalib_pin::open_reader_on_main(path).await?;
    let head = datalib_pin::head(&pool).await;
    pool.close().await;
    Ok(head?.map(|pin| pin.commit().to_string()))
}

/// The published head of every store under `datalib_curated/`, by file:
/// one directory per app, its stores directly in it. A store whose head
/// cannot be read is left out, which says nothing about whether it
/// moved; the same read-only look as [`index_head`].
async fn curated_heads(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut out = BTreeMap::new();
    let Ok(apps) = std::fs::read_dir(datalib_core::layout::curated_dir(root)) else {
        return out;
    };
    for app in apps.flatten() {
        let Ok(files) = std::fs::read_dir(app.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if !path.to_string_lossy().ends_with(STORE_SUFFIX) {
                continue;
            }
            let head = async {
                let pool = datalib_pin::open_reader_on_main(&path).await?;
                let head = datalib_pin::head(&pool).await;
                pool.close().await;
                anyhow::Ok(head?.map(|pin| pin.commit().to_string()))
            };
            match head.await {
                Ok(Some(head)) => {
                    out.insert(path, head);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!("watch: {}'s head is unreadable now: {e:#}", path.display())
                }
            }
        }
    }
    out
}

/// Whether any curated store published since `seen`: a head that moved,
/// or a store that appeared. One that went missing or turned unreadable
/// keeps its last head, so reading it again is not a move.
fn curated_moved(now: BTreeMap<PathBuf, String>, seen: &mut BTreeMap<PathBuf, String>) -> bool {
    let mut moved = false;
    for (path, head) in now {
        if seen.get(&path) != Some(&head) {
            moved = true;
            seen.insert(path, head);
        }
    }
    moved
}

/// The frames one debounced burst of file moves becomes.
async fn expand(
    root: &Path,
    moved: &HashSet<Moved>,
    seen: &mut Seen,
    echoes: &crate::loop_guard::Echoes,
) -> HashSet<RootFrame> {
    let mut out = HashSet::new();
    let mut server_log = HashSet::new();
    let table = |t: Table| RootEvent::TableChanged { table: t };
    for m in moved {
        match m {
            Moved::Config => {
                out.insert(RootEvent::ConfigChanged);
                out.insert(table(Table::Dag));
                out.insert(table(Table::ManageRows));
                out.insert(table(Table::Requests));
            }
            // A request opening or closing is a run starting or ending in
            // the Runs list.
            Moved::Supervisor => {
                out.insert(table(Table::Dag));
                out.insert(table(Table::ManageRows));
                out.insert(table(Table::Requests));
                out.insert(table(Table::Runs));
                out.insert(RootEvent::PassChanged);
            }
            Moved::RunStore => {
                let parts = match run_store_versions(root).await {
                    Some(now) => moved_parts(&now, &mut seen.runs),
                    // Every reader asks again, and says what it could not read.
                    None => {
                        seen.runs.clear();
                        StorePart::VARIANTS.to_vec()
                    }
                };
                for part in parts {
                    let into = if part == StorePart::ProcessLog {
                        &mut server_log
                    } else {
                        &mut out
                    };
                    into.extend(tables_of(part).iter().map(|t| table(*t)));
                }
            }
            Moved::Frontend => {
                out.insert(RootEvent::FrontendChanged);
            }
            Moved::GridIndex => match index_head(root).await {
                Ok(head) if head != seen.index_head => {
                    seen.index_head = head;
                    out.insert(RootEvent::IndexChanged);
                }
                Ok(_) => {}
                Err(e) => tracing::debug!("watch: the grid index's head is unreadable now: {e:#}"),
            },
            Moved::TimeSeriesIndex => match time_series_head(root).await {
                Ok(head) if head != seen.time_series_head => {
                    seen.time_series_head = head;
                    out.insert(RootEvent::TimeSeriesIndexChanged);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!("watch: the time-series index's head is unreadable now: {e:#}")
                }
            },
            Moved::ModelStarts => {
                out.insert(table(Table::ModelStarts));
            }
            Moved::Curated => {
                if curated_moved(curated_heads(root).await, &mut seen.curated_heads) {
                    out.insert(table(Table::Curated));
                    // A mute is a filing in a curated store, and moves a count.
                    out.insert(table(Table::ManageRows));
                }
            }
            Moved::Ready => {}
        }
    }
    let chain = if server_log.is_empty() {
        None
    } else {
        echoes.take()
    };
    frames(out, server_log, chain)
}

/// Resolves once the watch reports: its watcher has delivered its own
/// marker and it listens for the loop store's announcements. Never, if the
/// watcher could not be made (which it logs).
pub struct Ready(tokio::sync::oneshot::Receiver<()>);

impl Ready {
    pub async fn wait(self) {
        if self.0.await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

pub fn spawn(root: PathBuf, tx: RootTx, echoes: crate::loop_guard::Echoes) -> Nudge {
    start(root, tx, Timing::default(), Ears::Os, echoes).2
}

pub fn spawn_with(root: PathBuf, tx: RootTx, timing: Timing) -> Ready {
    start(root, tx, timing, Ears::Os, Default::default()).0
}

/// Tells the watch that something may have published a commit the
/// filesystem will not report, or will report late: a write to a file
/// its writer holds open, which the OS reports only once it is closed,
/// and any write while fseventsd is behind. The applet gateway nudges
/// after every write it forwards, since a curated store's one writer is
/// an applet that holds its store open for its life; the run store's
/// writers in this process nudge after every write. The watch then
/// compares the stores' heads or counters, so a nudge that published
/// nothing sends nothing.
#[derive(Clone)]
pub struct Nudge(tokio::sync::mpsc::UnboundedSender<Moved>);

impl Nudge {
    pub fn an_applet_wrote(&self) {
        let _ = self.0.send(Moved::Curated);
    }

    /// A run-store writer wrote: the server's own log
    /// (`datalib_runs::after_every_write`), or the runner, as its
    /// `run_store_written` event says.
    pub fn the_run_store_moved(&self) {
        let _ = self.0.send(Moved::RunStore);
    }
}

/// The watch with no filesystem watcher: it hears only the paths fed to
/// it, and reports them exactly as it would one the OS delivered. For
/// tests — what the watch does with a move (classify, diff, throttle,
/// frame) is then tested without depending on when, or whether, the OS
/// delivers it; fseventsd has held events back for over a minute on a
/// busy disk.
pub fn spawn_fed(
    root: PathBuf,
    tx: RootTx,
    timing: Timing,
    echoes: crate::loop_guard::Echoes,
) -> (Ready, Feed) {
    let (ready, feed, _) = start(root, tx, timing, Ears::Fed, echoes);
    (ready, feed.expect("a fed watch has a feed"))
}

/// What the watch hears file moves from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ears {
    /// The OS's filesystem events.
    Os,
    /// Only what a [`Feed`] is told.
    Fed,
}

/// Tells a [`spawn_fed`] watch that a file moved.
pub struct Feed {
    root: PathBuf,
    raw_tx: tokio::sync::mpsc::UnboundedSender<Moved>,
}

impl Feed {
    pub fn nudge(&self) -> Nudge {
        Nudge(self.raw_tx.clone())
    }

    /// `path` moved, as the OS would say: through whichever name the
    /// writer used for it.
    pub fn moved(&self, path: &Path) {
        let resolved = match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) => std::fs::canonicalize(dir)
                .map(|d| d.join(name))
                .unwrap_or_else(|_| path.to_path_buf()),
            _ => path.to_path_buf(),
        };
        if let Some(moved) = classify(&self.root, &resolved) {
            hear(moved, &self.root, &self.raw_tx);
        }
    }
}

/// Announce to the loop, which re-reads its config when told to, that the
/// config under `root` changed. Every function here that writes the config
/// calls this: the OS can report a write late, or never.
pub(crate) fn announce_config(root: &Path) {
    use datalib_supervisor_store::announce::{
        announce, listeners_dir, CONFIG_CHANGED, FROM_SERVER,
    };
    announce(&listeners_dir(root), FROM_SERVER, CONFIG_CHANGED);
}

/// One move heard, from the OS or a [`Feed`]. A config change is also
/// announced to the loop: it may be someone else's write.
fn hear(moved: Moved, root: &Path, raw_tx: &tokio::sync::mpsc::UnboundedSender<Moved>) {
    if moved == Moved::Config {
        announce_config(root);
    }
    let _ = raw_tx.send(moved);
}

type MakeWatcher = Box<dyn Fn() -> notify::Result<notify::RecommendedWatcher> + Send>;

fn start(
    root: PathBuf,
    tx: RootTx,
    timing: Timing,
    ears: Ears,
    echoes: crate::loop_guard::Echoes,
) -> (Ready, Option<Feed>, Nudge) {
    let (ready_tx, ready) = tokio::sync::oneshot::channel();
    let heartbeat_tx = tx.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(timing.heartbeat);
        // The first tick fires immediately; a subscriber that just
        // connected does not need to be told the stream is alive.
        tick.tick().await;
        loop {
            tick.tick().await;
            // `Err` means nobody is subscribed, which is the normal
            // state of a server with no browser attached.
            let _ = heartbeat_tx.send(RootEvent::Heartbeat.into());
        }
    });

    // Create the directories before watching them: a watch on a path
    // that does not exist yet is simply not registered, and `system/`
    // is absent on a data root that has never synced.
    let system = root.join("system");
    let _ = std::fs::create_dir_all(&system);
    let frontend = system.join("frontend");
    let _ = std::fs::create_dir_all(&frontend);
    let runs = root.join(datalib_core::layout::RUNS_DIR_REL);
    let _ = std::fs::create_dir_all(&runs);

    // Resolve symlinks once, and classify against the resolved form.
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let system = std::fs::canonicalize(&system).unwrap_or(system);
    let frontend = std::fs::canonicalize(&frontend).unwrap_or(frontend);
    let runs = std::fs::canonicalize(&runs).unwrap_or(runs);
    // Not created here: `unified_grid_and_search_index/` belongs to the steps and the
    // applet, and a root that has never synced has none. Watched once it
    // exists — see the debounce loop below.
    let index_step_dir = datalib_core::layout::index_step_dir(&root);
    let time_series_index = time_series_index_dir(&root);
    // Likewise `datalib_curated/`, which exists once an app made it; its
    // own watcher is recursive, since each app keeps a directory of its
    // own, and holds a handful of files.
    let curated = datalib_core::layout::curated_dir(&root);

    // notify calls back on its own thread, so hand off through an
    // unbounded channel rather than doing any work there.
    let (raw_tx, mut raw_rx) = tokio::sync::mpsc::unbounded_channel::<Moved>();
    let nudge = Nudge(raw_tx.clone());
    let (listening_tx, listening) = tokio::sync::oneshot::channel();
    tokio::spawn(watch_supervisor_store(
        root.clone(),
        raw_tx.clone(),
        listening_tx,
    ));

    let mut feed = None;
    let mut make_watcher: Option<MakeWatcher> = None;
    let mut watcher = None;
    let mut index_watcher = None;
    let mut time_series_watcher = None;
    let mut curated_watcher = None;
    match ears {
        Ears::Fed => {
            feed = Some(Feed {
                root: root.clone(),
                raw_tx,
            });
        }
        Ears::Os => {
            let make: MakeWatcher = {
                let (root, raw_tx) = (root.clone(), raw_tx.clone());
                Box::new(move || watcher_for(root.clone(), raw_tx.clone()))
            };
            let mut w = match make() {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!(
                        "watch: could not create a filesystem watcher ({e}); \
                         the UI will not see external changes to this root"
                    );
                    return (Ready(ready), None, nudge);
                }
            };
            // Three watches rather than one recursive watch on the root:
            // the root *is* the data mirror, so a recursive watch would
            // follow every blob a sync writes — thousands of events
            // describing files no UI surface reads.
            for (dir, mode) in [
                (root.as_path(), RecursiveMode::NonRecursive),
                (system.as_path(), RecursiveMode::NonRecursive),
                (runs.as_path(), RecursiveMode::NonRecursive),
                (frontend.as_path(), RecursiveMode::Recursive),
            ] {
                if let Err(e) = w.watch(dir, mode) {
                    tracing::warn!("watch: {} ({e})", dir.display());
                }
            }
            index_watcher = watch_dir(&index_step_dir, RecursiveMode::NonRecursive, &*make);
            time_series_watcher =
                watch_dir(&time_series_index, RecursiveMode::NonRecursive, &*make);
            curated_watcher = watch_dir(&curated, RecursiveMode::Recursive, &*make);
            watcher = Some(w);
            make_watcher = Some(make);
        }
    }
    let marker = system.join(format!("{READY_MARKER}-{}", std::process::id()));

    tokio::spawn(async move {
        // The debounce task owns the watcher, because dropping a
        // watcher stops the watch and there is nowhere better to put
        // it: `AppState` is cloned per request. The task cannot end —
        // the only sender lives in the watcher's callback, which this
        // task now holds — so the watch lasts as long as the process,
        // which is exactly its intended lifetime.
        let _watcher = watcher;
        // Started from the stores so the first burst reports only what
        // moved in them, not everything they already held.
        let mut seen = Seen::now(&root).await;
        let mut throttle = Throttle {
            timing,
            ..Default::default()
        };
        let mut ready_tx = Some(ready_tx);
        let mut listening = Some(listening);
        // A fed watch reports from its first feed; the OS's stream is
        // only known to report once it has delivered the marker below.
        if ears == Ears::Fed {
            if let Some(listening) = listening.take() {
                let _ = listening.await;
            }
            if let Some(ready_tx) = ready_tx.take() {
                let _ = ready_tx.send(());
            }
        }
        // Written once the stores are read, so whatever moves after the
        // marker is heard is a move from what `seen` holds. Rewritten
        // until heard: a write made before the stream has started is
        // never delivered, and under load it starts late.
        let mut remark = tokio::time::interval(MARKER_EVERY);
        let mut marks = 0u64;
        loop {
            // Wait for a file to move, for a held frame to come due, or
            // to write the marker again.
            let first = tokio::select! {
                moved = raw_rx.recv() => moved,
                _ = until(throttle.next_due()) => {
                    for frame in throttle.due(Instant::now()) {
                        let _ = tx.send(frame);
                    }
                    continue;
                }
                _ = remark.tick(), if ready_tx.is_some() => {
                    marks += 1;
                    let _ = std::fs::write(&marker, marks.to_string());
                    continue;
                }
            };
            let Some(first) = first else {
                return;
            };
            // Open a window on the first event, then coalesce
            // everything that lands inside it. One burst → one message
            // per kind.
            let mut pending = HashSet::from([first]);
            let deadline = tokio::time::Instant::now() + timing.debounce;
            // Ends on the window closing (`Err`) or the sender going
            // away (`Ok(None)`) — both mean "publish what you have".
            while let Ok(Some(moved)) = tokio::time::timeout_at(deadline, raw_rx.recv()).await {
                pending.insert(moved);
            }
            // The grid index's directory may not exist at boot. Looked for
            // on every burst, and watched by a watcher of its own once it
            // does: on macOS every `watch` call restarts the watcher's
            // stream, and a restarted stream loses what lands meanwhile.
            if let (None, Some(make)) = (&index_watcher, &make_watcher) {
                index_watcher = watch_dir(&index_step_dir, RecursiveMode::NonRecursive, &**make);
            }
            if let (None, Some(make)) = (&time_series_watcher, &make_watcher) {
                time_series_watcher =
                    watch_dir(&time_series_index, RecursiveMode::NonRecursive, &**make);
            }
            if let (None, Some(make)) = (&curated_watcher, &make_watcher) {
                curated_watcher = watch_dir(&curated, RecursiveMode::Recursive, &**make);
            }
            if pending.remove(&Moved::Ready) {
                if let Some(ready_tx) = ready_tx.take() {
                    let _ = std::fs::remove_file(&marker);
                    if let Some(listening) = listening.take() {
                        let _ = listening.await;
                    }
                    let _ = ready_tx.send(());
                }
            }
            let now = Instant::now();
            let fresh = expand(&root, &pending, &mut seen, &echoes).await;
            let mut sent: Vec<RootFrame> = fresh
                .into_iter()
                .filter_map(|f| throttle.offer(f, now))
                .collect();
            sent.extend(throttle.due(now));
            for frame in sent {
                let _ = tx.send(frame);
            }
        }
    });
    (Ready(ready), feed, nudge)
}

/// A watcher reporting what [`classify`] names under `root`.
fn watcher_for(
    root: PathBuf,
    raw_tx: tokio::sync::mpsc::UnboundedSender<Moved>,
) -> notify::Result<notify::RecommendedWatcher> {
    notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if ev.need_rescan() {
            tracing::info!(
                "watch: the OS dropped file events ({}); reporting every watched file as moved",
                ev.info().unwrap_or("no reason given")
            );
        }
        for moved in moved_by(&root, &ev) {
            hear(moved, &root, &raw_tx);
        }
    })
}

/// The files one filesystem event says moved. A rescan is the OS saying
/// it dropped events (FSEvents falling behind, inotify's queue
/// overflowing) and names a directory, not a file, so every file the
/// watch covers is reported: `expand` diffs the stores, and a spurious
/// `config_changed` costs a refetch where a lost one leaves the page stale.
fn moved_by(root: &Path, ev: &notify::Event) -> Vec<Moved> {
    if ev.need_rescan() {
        return vec![
            Moved::Config,
            Moved::RunStore,
            Moved::Frontend,
            Moved::GridIndex,
            Moved::TimeSeriesIndex,
            Moved::Curated,
        ];
    }
    // Reading something is not changing it, and on Linux this is not a
    // nicety — it is the difference between a push channel and a
    // feedback loop.
    if matches!(ev.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    ev.paths.iter().filter_map(|p| classify(root, p)).collect()
}

/// A watcher on a directory a step or an app makes, once there is one.
fn watch_dir(
    dir: &Path,
    mode: RecursiveMode,
    make: &dyn Fn() -> notify::Result<notify::RecommendedWatcher>,
) -> Option<notify::RecommendedWatcher> {
    if !dir.is_dir() {
        return None;
    }
    let mut watcher = make().ok()?;
    watcher.watch(dir, mode).ok()?;
    Some(watcher)
}

/// The loop's store moves on a commit, and every commit to it is
/// announced; the filesystem would report writes, and none at all to a
/// file already held open. The lock and the config have announcements of
/// their own that are not the store moving.
async fn watch_supervisor_store(
    root: PathBuf,
    moved: tokio::sync::mpsc::UnboundedSender<Moved>,
    listening: tokio::sync::oneshot::Sender<()>,
) {
    use datalib_supervisor_store::announce::{Listener, CONFIG_CHANGED, RUNNER_LOCK_RELEASED};
    let store = match datalib_supervisor_store::store::Store::open(&root).await {
        Ok(store) => store,
        Err(e) => {
            tracing::warn!(
                "watch: cannot open the loop's record, so the UI will not see it move: {e:#}"
            );
            return;
        }
    };
    let mut listener = Listener::new(&store, "the UI's watch");
    let _ = listening.send(());
    loop {
        let heard = listener.next().await;
        let record = heard
            .iter()
            .any(|line| line != RUNNER_LOCK_RELEASED && line != CONFIG_CHANGED);
        if record && moved.send(Moved::Supervisor).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    #[test]
    fn the_config_and_the_supervisor_store_are_told_apart() {
        let root = Path::new("/data");
        assert_eq!(
            classify(root, &root.join("config.toml")),
            Some(Moved::Config)
        );
        assert_eq!(
            classify(root, &root.join("system/runs/runs.sqlite-wal")),
            Some(Moved::RunStore)
        );
        assert_eq!(
            classify(root, &root.join("system/frontend/user/abc.js")),
            Some(Moved::Frontend)
        );
        assert_eq!(classify(root, &root.join("system/frontend")), None);
        assert_eq!(
            classify(
                root,
                &root.join(
                    "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite-wal"
                )
            ),
            Some(Moved::GridIndex)
        );
        assert_eq!(
            classify(
                root,
                &root.join("unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite")
            ),
            Some(Moved::GridIndex)
        );
        assert_eq!(
            classify(
                root,
                &root.join("unified_time_series_index/time_series_index/time_series.doltlite_db")
            ),
            Some(Moved::TimeSeriesIndex)
        );
    }

    /// A frame the server's own lines alone moved carries the chain; one
    /// a sync's write would have sent anyway carries none, or every live
    /// card would count as looping for as long as a sync runs.
    #[test]
    fn only_a_frame_the_server_log_alone_moved_carries_a_chain() {
        let log = RootEvent::TableChanged { table: Table::Log };
        let runs = RootEvent::TableChanged { table: Table::Runs };
        let alone = frames(HashSet::new(), HashSet::from([log]), Some(3));
        assert_eq!(
            alone,
            HashSet::from([RootFrame {
                event: log,
                chain: Some(3)
            }])
        );
        let with_a_run = frames(HashSet::from([log, runs]), HashSet::from([log]), Some(3));
        assert_eq!(
            with_a_run,
            HashSet::from([RootFrame::from(log), RootFrame::from(runs)])
        );
    }

    /// A sync's progress moves the run store every few hundred
    /// milliseconds; without the throttle every Manage card open refetched
    /// its rows on each move, and each refetch was a line in the log.
    #[test]
    fn manage_rows_frames_go_once_a_second_and_the_last_is_not_lost() {
        let rows = RootFrame::from(RootEvent::TableChanged {
            table: Table::ManageRows,
        });
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut throttle = Throttle::default();

        assert_eq!(
            throttle.offer(rows, ms(0)),
            Some(rows),
            "the first goes at once"
        );
        assert_eq!(throttle.offer(rows, ms(300)), None);
        assert_eq!(throttle.offer(rows, ms(600)), None);
        assert_eq!(throttle.next_due(), Some(ms(1_000)));
        assert!(throttle.due(ms(999)).is_empty());
        assert_eq!(throttle.due(ms(1_000)), [rows], "held ones go as one");
        assert_eq!(throttle.next_due(), None);

        assert_eq!(
            throttle.offer(rows, ms(1_300)),
            None,
            "a second after the last sent"
        );
        assert_eq!(
            throttle.offer(rows, ms(2_000)),
            Some(rows),
            "folds in the held one"
        );
        assert!(throttle.due(ms(5_000)).is_empty());
    }

    #[test]
    fn other_frames_are_not_throttled() {
        let dag = RootFrame::from(RootEvent::TableChanged { table: Table::Dag });
        let t0 = Instant::now();
        let mut throttle = Throttle::default();
        assert_eq!(throttle.offer(dag, t0), Some(dag));
        assert_eq!(throttle.offer(dag, t0), Some(dag));
        assert_eq!(throttle.next_due(), None);
    }

    #[test]
    fn a_held_frame_keeps_a_chain_only_if_every_frame_it_folds_had_one() {
        let rows = RootEvent::TableChanged {
            table: Table::ManageRows,
        };
        let t0 = Instant::now();
        let every = Timing::default().progress_every;
        let later = t0 + every;
        let mut throttle = Throttle::default();
        throttle.offer(rows.into(), t0);
        let chained = |c| RootFrame {
            event: rows,
            chain: Some(c),
        };
        throttle.offer(chained(2), t0);
        throttle.offer(chained(4), t0);
        assert_eq!(throttle.due(later), [chained(4)]);

        let t1 = later + every / 2;
        throttle.offer(chained(3), t1);
        throttle.offer(rows.into(), t1);
        assert_eq!(throttle.due(later + every), [RootFrame::from(rows)]);
    }

    /// `ui/src/live.ts` reads `chain` beside `kind`, and a frame with
    /// none looks as it always did.
    #[test]
    fn a_frame_is_its_event_plus_an_optional_chain() {
        let log = RootEvent::TableChanged { table: Table::Log };
        assert_eq!(
            serde_json::to_string(&RootFrame::from(log)).unwrap(),
            r#"{"kind":"table_changed","table":"log"}"#
        );
        assert_eq!(
            serde_json::to_string(&RootFrame {
                event: log,
                chain: Some(2)
            })
            .unwrap(),
            r#"{"kind":"table_changed","table":"log","chain":2}"#
        );
    }

    /// The wire spelling is what `ui/src/live.ts` switches on.
    #[test]
    fn table_names_agree_between_strum_and_serde() {
        for &t in Table::VARIANTS {
            assert_eq!(
                serde_json::to_string(&t).unwrap(),
                format!("\"{}\"", t.as_str())
            );
        }
        assert_eq!(
            serde_json::to_string(&RootEvent::TableChanged {
                table: Table::ManageRows
            })
            .unwrap(),
            r#"{"kind":"table_changed","table":"manage.rows"}"#
        );
    }

    /// The point of asking the store which part moved: the server's own
    /// log lines wake the log grid and nothing else. Without this every
    /// refetch of the Manage rows that logged a line would be the cause
    /// of the next one.
    #[test]
    fn a_server_log_line_wakes_the_log_and_not_the_manage_rows() {
        let mut seen = BTreeMap::from([(StorePart::ProcessLog, 3), (StorePart::Metrics, 7)]);
        let now = BTreeMap::from([(StorePart::ProcessLog, 4), (StorePart::Metrics, 7)]);
        let tables: HashSet<Table> = moved_parts(&now, &mut seen)
            .into_iter()
            .flat_map(|p| tables_of(p).iter().copied())
            .collect();
        assert_eq!(tables, HashSet::from([Table::Log]));
        assert_eq!(seen, now, "the look is remembered");

        // A run's line is both a log line and an input to the rows.
        let now = BTreeMap::from([(StorePart::ProcessLog, 4), (StorePart::InvocationLog, 1)]);
        let tables: HashSet<Table> = moved_parts(&now, &mut seen)
            .into_iter()
            .flat_map(|p| tables_of(p).iter().copied())
            .collect();
        assert_eq!(tables, HashSet::from([Table::Log, Table::ManageRows]));
    }

    /// An app waiting on its own sync reads `GET /api/requests/{id}` again
    /// on `requests`, so a step's progress moving must send one, as it
    /// sends `manage.rows` to the Manage screen.
    #[test]
    fn a_progress_tick_wakes_the_requests() {
        let mut seen = BTreeMap::from([(StorePart::Metrics, 7)]);
        let now = BTreeMap::from([(StorePart::Metrics, 8)]);
        let tables: HashSet<Table> = moved_parts(&now, &mut seen)
            .into_iter()
            .flat_map(|p| tables_of(p).iter().copied())
            .collect();
        assert!(tables.contains(&Table::Requests), "{tables:?}");
    }

    #[test]
    fn requests_frames_are_throttled_like_the_manage_rows() {
        let requests = RootFrame::from(RootEvent::TableChanged {
            table: Table::Requests,
        });
        let t0 = Instant::now();
        let mut throttle = Throttle::default();
        assert_eq!(throttle.offer(requests, t0), Some(requests));
        assert_eq!(throttle.offer(requests, t0), None);
        assert_eq!(
            throttle.next_due(),
            Some(t0 + Timing::default().progress_every)
        );
    }

    /// A step's progress tick is a `step_runs` write, about once a
    /// second while it runs. The log panel refetches a run's whole
    /// process list on `processes`, so a tick must not send one; a
    /// process starting or ending must.
    #[test]
    fn a_step_progress_tick_does_not_wake_the_process_list() {
        let mut seen = BTreeMap::from([(StorePart::Invocations, 3), (StorePart::Processes, 2)]);
        let now = BTreeMap::from([(StorePart::Invocations, 4), (StorePart::Processes, 2)]);
        let tables: HashSet<Table> = moved_parts(&now, &mut seen)
            .into_iter()
            .flat_map(|p| tables_of(p).iter().copied())
            .collect();
        assert!(!tables.contains(&Table::Processes), "{tables:?}");

        let now = BTreeMap::from([(StorePart::Invocations, 4), (StorePart::Processes, 3)]);
        let tables: HashSet<Table> = moved_parts(&now, &mut seen)
            .into_iter()
            .flat_map(|p| tables_of(p).iter().copied())
            .collect();
        assert_eq!(tables, HashSet::from([Table::Processes]));
    }

    #[test]
    fn a_model_start_is_its_own_change() {
        let root = Path::new("/data");
        assert_eq!(
            classify(root, &root.join("system/model-start-ms")),
            Some(Moved::ModelStarts)
        );
    }

    /// The reason the directory watch filters by name at all: `system/`
    /// holds stores no frame is about, and reporting their writes as
    /// `DagChanged` would make every reader refetch the loop's store
    /// for nothing.
    #[test]
    fn the_stores_beside_the_supervisor_store_are_not_the_supervisor_store() {
        let root = Path::new("/data");
        for quiet in [
            "system/remote_media.doltlite_db",
            "system/disk_stats.sqlite",
            "system/disk_stats.sqlite-journal",
            "system/api-token",
            "system/supervisor.sqlite",
            "system/supervisor.sqlite-wal",
            "slack/ingest/blobs.sqlite",
            "slack/ingest/blobs.sqlite-journal",
            "config.yaml",
        ] {
            assert_eq!(classify(root, &root.join(quiet)), None, "{quiet}");
        }
    }

    /// An atomic write is `tmp` + `rename`. Reporting the temp file
    /// doubles every change, and — worse — reports it while the file
    /// is still half-written, so a client that refetched on it would
    /// race the rename.
    #[test]
    fn the_temp_half_of_an_atomic_write_is_not_a_change() {
        let root = Path::new("/data");
        assert_eq!(classify(root, &root.join("config.tmp")), None);
    }

    /// A rescan names a directory, which `classify` ignores; dropped, the
    /// change it stands for is never reported, and a config save would
    /// leave the config-error screen up over a fixed config.
    #[test]
    fn a_rescan_reports_every_watched_file() {
        use notify::event::Flag;
        let root = Path::new("/data");
        let rescan = notify::Event::new(EventKind::Other)
            .set_flag(Flag::Rescan)
            .add_path(root.to_path_buf());
        let moved: HashSet<Moved> = moved_by(root, &rescan).into_iter().collect();
        assert_eq!(
            moved,
            HashSet::from([
                Moved::Config,
                Moved::RunStore,
                Moved::Frontend,
                Moved::GridIndex,
                Moved::TimeSeriesIndex,
                Moved::Curated
            ])
        );
        // The same event without the flag is a directory, which is nothing.
        let plain = notify::Event::new(EventKind::Other).add_path(root.to_path_buf());
        assert_eq!(moved_by(root, &plain), Vec::new());
    }

    /// A watch's clocks at zero, so a test waits on nothing but what it
    /// asserts.
    fn at_once() -> Timing {
        Timing {
            debounce: Duration::ZERO,
            progress_every: Duration::ZERO,
            heartbeat: Duration::from_secs(3600),
        }
    }

    /// A hang guard, not a wait: these watches are fed, so nothing here
    /// waits on the OS.
    const DEADLINE: Duration = Duration::from_secs(10);

    async fn within<T>(what: &str, f: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(DEADLINE, f)
            .await
            .unwrap_or_else(|_| panic!("no {what} within {DEADLINE:?}"))
    }

    /// A fed watch on `root` that has said it reports. Each test writes
    /// a file and then feeds its path, as the OS would report it; the
    /// OS's own delivery is `tests/http_tests/watch_os.rs`'s business.
    async fn watching(root: &Path) -> (broadcast::Receiver<RootFrame>, Feed) {
        let (tx, rx) = broadcast::channel(1024);
        let (ready, feed) = spawn_fed(root.to_path_buf(), tx, at_once(), Default::default());
        within("readiness", ready.wait()).await;
        (rx, feed)
    }

    /// The events reported up to and including the first `want`.
    async fn until(rx: &mut broadcast::Receiver<RootFrame>, want: RootEvent) -> Vec<RootEvent> {
        within(&format!("{want:?}"), async {
            let mut got = Vec::new();
            loop {
                let event = rx
                    .recv()
                    .await
                    .expect("the channel neither lags nor closes")
                    .event;
                got.push(event);
                if event == want {
                    return got;
                }
            }
        })
        .await
    }

    /// What the watch reported before a file of the test's own lands under
    /// `system/frontend/`. The watch takes moves in the order they were
    /// fed, so whatever an earlier one would have reported has been by
    /// the time the barrier's `FrontendChanged` arrives; a burst is sent
    /// whole, so what came with it is read too.
    async fn barrier(
        root: &Path,
        feed: &Feed,
        rx: &mut broadcast::Receiver<RootFrame>,
    ) -> Vec<RootEvent> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = root.join(format!("system/frontend/barrier-{n}.js"));
        std::fs::write(&file, "").unwrap();
        feed.moved(&file);
        let mut got = until(rx, RootEvent::FrontendChanged).await;
        while let Ok(frame) = rx.try_recv() {
            got.push(frame.event);
        }
        got.retain(|e| *e != RootEvent::FrontendChanged);
        got
    }

    /// The end-to-end claim this module exists to make: a write to
    /// `config.toml` by *someone else* — an agent, an editor, a
    /// `datalib-migrate-config` — reaches a subscriber without anyone
    /// having asked, and reaches the loop, which re-reads its config when
    /// it hears so.
    #[tokio::test]
    async fn an_external_config_write_reaches_a_subscriber_and_the_loop() {
        use datalib_supervisor_store::announce::{Listener, CONFIG_CHANGED};
        let td = tempfile::tempdir().unwrap();
        let store = datalib_supervisor_store::store::Store::open(td.path())
            .await
            .unwrap();
        let mut the_loop = Listener::new(&store, "test");
        let (mut rx, feed) = watching(td.path()).await;

        let tmp = td.path().join("config.tmp");
        std::fs::write(&tmp, "# rewritten\n").unwrap();
        std::fs::rename(&tmp, td.path().join("config.toml")).unwrap();
        feed.moved(&tmp);
        feed.moved(&td.path().join("config.toml"));
        until(&mut rx, RootEvent::ConfigChanged).await;
        let heard = within("the announcement", the_loop.next()).await;
        assert!(heard.iter().any(|l| l == CONFIG_CHANGED), "{heard:?}");
    }

    /// The same for the loop's store, whoever runs the loop. The store is
    /// opened before the watch starts, as a running loop's is: its file
    /// appearing once is not what a subscriber needs to hear, its every
    /// commit is.
    #[tokio::test]
    async fn a_terminal_loops_supervisor_store_write_reaches_a_subscriber() {
        let td = tempfile::tempdir().unwrap();
        let store = datalib_supervisor_store::store::Store::open(td.path())
            .await
            .unwrap();
        let (mut rx, _feed) = watching(td.path()).await;
        store.turn_off("a/raw", "loop").await.unwrap();
        let requests = RootEvent::TableChanged {
            table: Table::Requests,
        };
        let got = until(&mut rx, RootEvent::TableChanged { table: Table::Dag }).await;
        if !got.contains(&requests) {
            until(&mut rx, requests).await;
        }
    }

    /// The toolbar's "to re-run" pill stayed after its step had run
    /// again: the step's success cleared `needs_rerun` in the record, and
    /// only a wipe's announcements told the page to read `/api/config`.
    #[tokio::test]
    async fn a_re_run_mark_clearing_tells_the_page_to_read_its_pass_again() {
        let td = tempfile::tempdir().unwrap();
        let store = datalib_supervisor_store::store::Store::open(td.path())
            .await
            .unwrap();
        let unmarked = store.load_state().await.unwrap();
        let mut marked = unmarked.clone();
        marked
            .steps
            .entry("idx/index".into())
            .or_default()
            .needs_rerun = true;
        store.save_state(&unmarked, &marked).await.unwrap();
        let (mut rx, _feed) = watching(td.path()).await;
        store.save_state(&marked, &unmarked).await.unwrap();
        until(&mut rx, RootEvent::PassChanged).await;
    }

    /// A data root reached through a symlink still reports.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_root_behind_a_symlink_still_reports() {
        let td = tempfile::tempdir().unwrap();
        let real = td.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = td.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // Watched through the link...
        let (mut rx, feed) = watching(&link).await;
        // ...and written through the real path, the way another process
        // that resolved it would.
        let tmp = real.join("config.tmp");
        std::fs::write(&tmp, "# rewritten\n").unwrap();
        std::fs::rename(&tmp, real.join("config.toml")).unwrap();
        feed.moved(&real.join("config.toml"));
        until(&mut rx, RootEvent::ConfigChanged).await;
    }

    /// Reading the component store is not a change to it: on Linux a read
    /// reported as a change is a feedback loop, not just a spurious
    /// refetch. inotify reports reads as `Access`; `watch_os.rs` holds
    /// the same against the OS.
    #[test]
    fn an_access_moves_nothing() {
        use notify::event::{AccessKind, AccessMode};
        let root = Path::new("/data");
        let read = notify::Event::new(EventKind::Access(AccessKind::Close(AccessMode::Read)))
            .add_path(root.join("system/frontend/c.js"));
        assert_eq!(moved_by(root, &read), Vec::new());
    }

    /// The server's own log line, written through the real writer,
    /// reaches a subscriber as the log dataset — and as nothing else.
    /// The negative half is the one that matters: a `manage.rows` here
    /// would be the Manage screen refetching on its own log lines.
    #[tokio::test]
    async fn a_server_log_line_reaches_the_log_and_nothing_else() {
        let td = tempfile::tempdir().unwrap();
        let (mut rx, feed) = watching(td.path()).await;
        let runs_store = td.path().join("system/runs/runs.sqlite");
        let server = datalib_runs::ProcessLogWriter::start(
            td.path(),
            datalib_runs::Process::Http,
            None,
            datalib_runs::Retention::default(),
        )
        .unwrap();
        server.log(datalib_runs::LogRow {
            level: "debug".into(),
            msg: "a line".into(),
            ..Default::default()
        });
        server.flush().await;
        feed.moved(&runs_store);
        let log = RootEvent::TableChanged { table: Table::Log };
        let mut got = until(&mut rx, log).await;
        // Everything the writer will ever write is on disk once it is gone.
        drop(server);
        feed.moved(&runs_store);
        got.extend(barrier(td.path(), &feed, &mut rx).await);
        let rows = RootEvent::TableChanged {
            table: Table::ManageRows,
        };
        assert!(
            !got.contains(&rows),
            "a server log line was reported as a change to the Manage rows: {got:?}"
        );
    }

    /// The regression: the server's log card heard of its own lines only
    /// when fseventsd reported the store's write, which on a busy mac
    /// came seconds late or not at all. A nudge alone, with no file event
    /// fed, reports the line.
    #[tokio::test]
    async fn a_nudge_reports_a_run_store_write_the_filesystem_has_not() {
        let td = tempfile::tempdir().unwrap();
        let (mut rx, feed) = watching(td.path()).await;
        let server = datalib_runs::ProcessLogWriter::start(
            td.path(),
            datalib_runs::Process::Http,
            None,
            datalib_runs::Retention::default(),
        )
        .unwrap();
        server.log(datalib_runs::LogRow {
            level: "info".into(),
            msg: "a line".into(),
            ..Default::default()
        });
        server.flush().await;
        feed.nudge().the_run_store_moved();
        until(&mut rx, RootEvent::TableChanged { table: Table::Log }).await;
    }

    /// A commit to the grid index, the way the `unified_grid_and_search_index` step makes
    /// one: its own process, opening and closing the store around it.
    async fn write_index(db: &Path, id: i64, commit: bool) {
        let writer = datalib_core::store::open_pool(db).await.unwrap();
        test_sql!("CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&writer)
            .await
            .unwrap();
        test_sql!("INSERT INTO t VALUES (?)")
            .query()
            .bind(id)
            .execute(&writer)
            .await
            .unwrap();
        if commit {
            let hash: Option<String> = test_sql!("SELECT dolt_commit('-Am', 'rows')")
                .query_scalar()
                .fetch_one(&writer)
                .await
                .unwrap();
            hash.expect("doltlite linked");
        }
        writer.close().await;
    }

    /// The grid index's writer: a plain file whose transaction raises the
    /// generation when `seal`, and writes a row without raising it when not.
    async fn write_grid_index(db: &Path, id: i64, seal: bool) {
        let writer = datalib_core::store::open_plain_pool(db).await.unwrap();
        for sql in [
            datalib_pin::GENERATION_DDL,
            "CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY)",
            "INSERT INTO store_generation VALUES (1, 'f', 0) ON CONFLICT (id) DO NOTHING",
        ] {
            Sql::dynamic(test_sql_id!(), sql)
                .query()
                .execute(&writer)
                .await
                .unwrap();
        }
        test_sql!("INSERT INTO t VALUES (?)")
            .query()
            .bind(id)
            .execute(&writer)
            .await
            .unwrap();
        if seal {
            test_sql!("UPDATE store_generation SET generation = generation + 1")
                .query()
                .execute(&writer)
                .await
                .unwrap();
        }
        writer.close().await;
    }

    /// A commit to the time-series index is reported as its own event,
    /// so the time-series card refetches and the grid does not.
    #[tokio::test]
    async fn the_time_series_index_reports_its_commits() {
        let td = tempfile::tempdir().unwrap();
        let db = datalib_core::layout::time_series_index_db(td.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let (mut rx, feed) = watching(td.path()).await;
        write_index(&db, 1, true).await;
        feed.moved(&db);
        until(&mut rx, RootEvent::TimeSeriesIndexChanged).await;
        barrier(td.path(), &feed, &mut rx).await;
        write_index(&db, 2, false).await;
        feed.moved(&db);
        let got = barrier(td.path(), &feed, &mut rx).await;
        assert!(
            !got.contains(&RootEvent::TimeSeriesIndexChanged),
            "a write not yet committed was reported: {got:?}"
        );
        assert!(!got.contains(&RootEvent::IndexChanged), "{got:?}");
        write_index(&db, 3, true).await;
        feed.moved(&db);
        until(&mut rx, RootEvent::TimeSeriesIndexChanged).await;
    }

    /// The grid index reports when its generation moves and not when its
    /// file does. The step writes the file throughout a run and raises
    /// the generation only in a transaction that changed what a reader
    /// sees; a grid told to refetch on every write would fetch the same
    /// rows again each time.
    #[tokio::test]
    async fn the_grid_index_reports_its_seals_and_not_its_writes() {
        let td = tempfile::tempdir().unwrap();
        // The applet creates the directory at boot, before the step
        // first runs; the watch is armed on it from the start here too.
        let db = datalib_core::layout::grid_index_db(td.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let (mut rx, feed) = watching(td.path()).await;

        write_grid_index(&db, 1, true).await;
        feed.moved(&db);
        until(&mut rx, RootEvent::IndexChanged).await;
        barrier(td.path(), &feed, &mut rx).await;
        for i in 100..110 {
            write_grid_index(&db, i, false).await;
            feed.moved(&db);
        }
        let got = barrier(td.path(), &feed, &mut rx).await;
        assert!(
            !got.contains(&RootEvent::IndexChanged),
            "a write that raised no generation was reported as an index change: {got:?}"
        );
        write_grid_index(&db, 200, true).await;
        feed.moved(&db);
        until(&mut rx, RootEvent::IndexChanged).await;
    }

    /// A curated store reports when it publishes and not when a draft's
    /// autosave writes the file: an open contact card refetches on the
    /// one, and would refetch for nothing on every keystroke of the other.
    /// It is heard even when `datalib_curated/` appears after the watch
    /// started.
    #[tokio::test]
    async fn a_curated_store_reports_its_commits_and_not_its_writes() {
        let td = tempfile::tempdir().unwrap();
        let (mut rx, feed) = watching(td.path()).await;
        let curated = datalib_core::layout::curated_dir(td.path());
        let db = curated
            .join("datalib_contacts")
            .join("contacts.doltlite_db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let published = RootEvent::TableChanged {
            table: Table::Curated,
        };

        write_index(&db, 1, true).await;
        feed.moved(&curated);
        until(&mut rx, published).await;
        barrier(td.path(), &feed, &mut rx).await;
        for i in 100..105 {
            write_index(&db, i, false).await;
            feed.moved(&db);
        }
        let got = barrier(td.path(), &feed, &mut rx).await;
        assert!(
            !got.contains(&published),
            "an uncommitted write was reported as published: {got:?}"
        );
        write_index(&db, 200, true).await;
        feed.moved(&db);
        until(&mut rx, published).await;
    }

    /// The contacts applet holds its store open for its life, and the OS
    /// reports a write to a file held open only once it is closed: the
    /// commit is heard through the gateway's nudge, never the filesystem.
    /// A nudge that published nothing sends nothing, so the page's own
    /// refetch after a frame cannot start another.
    #[tokio::test]
    async fn a_nudge_reports_what_a_curated_store_published_and_only_that() {
        let td = tempfile::tempdir().unwrap();
        let db = datalib_core::layout::curated_dir(td.path())
            .join("datalib_contacts")
            .join("contacts.doltlite_db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        write_index(&db, 1, true).await;
        let (mut rx, feed) = watching(td.path()).await;
        let nudge = feed.nudge();
        let published = RootEvent::TableChanged {
            table: Table::Curated,
        };

        nudge.an_applet_wrote();
        let got = barrier(td.path(), &feed, &mut rx).await;
        assert!(!got.contains(&published), "nothing was published: {got:?}");

        write_index(&db, 2, true).await;
        nudge.an_applet_wrote();
        until(&mut rx, published).await;
    }

    /// A head that cannot be read says nothing about whether it moved.
    /// Taken for "no head", it read as a move, and again as one when it
    /// could be read, and the grid refetched twice for nothing.
    #[tokio::test]
    async fn an_unreadable_index_head_is_not_a_move() {
        let td = tempfile::tempdir().unwrap();
        let db = datalib_core::layout::grid_index_db(td.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let (mut rx, feed) = watching(td.path()).await;
        write_grid_index(&db, 1, true).await;
        feed.moved(&db);
        until(&mut rx, RootEvent::IndexChanged).await;
        barrier(td.path(), &feed, &mut rx).await;

        std::fs::write(&db, "not a store").unwrap();
        feed.moved(&db);
        let got = barrier(td.path(), &feed, &mut rx).await;
        assert!(!got.contains(&RootEvent::IndexChanged), "{got:?}");
    }

    /// The control for the filter, and the reason `classify` is not
    /// simply "anything under `system/`".
    #[tokio::test]
    async fn writes_to_the_disk_stats_store_are_not_reported() {
        let td = tempfile::tempdir().unwrap();
        let (mut rx, feed) = watching(td.path()).await;
        let usage = td.path().join("system/disk_stats.sqlite");
        for n in 0..20 {
            std::fs::write(&usage, format!("row {n}")).unwrap();
            feed.moved(&usage);
        }
        assert_eq!(barrier(td.path(), &feed, &mut rx).await, []);
    }

    /// The watch's own marker is how it knows it reports, and is never
    /// reported itself.
    #[test]
    fn the_readiness_marker_is_the_watchs_own() {
        let root = Path::new("/data");
        assert_eq!(
            classify(root, &root.join("system/.watch-ready-42")),
            Some(Moved::Ready)
        );
        assert_eq!(classify(root, &root.join(".watch-ready-42")), None);
    }
}
