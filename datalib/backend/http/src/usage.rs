//! Bytes on disk, over time.
//!
//! One background task walks the data root and keeps the newest measurement
//! of every tree, plus a short window of samples for the sparklines. The same
//! samples are appended to `system/disk_stats.sqlite`, which keeps them, and
//! the free-space samples beside them, for `[run_history] disk_usage_days`:
//! older ones are dropped when the server starts and whenever a run ends.
//!
//! **It walks only while a run is in flight, and has no timer.** Nothing else
//! writes the data root, so between runs there is nothing to find, and an
//! idle server measuring forever would read tens of gigabytes an hour to
//! learn a number that cannot have moved. The cost is resolution, not
//! correctness: a change made from outside datalib carries the instant it was
//! next *measured*.
//!
//! **One walk, not one per tree.** Every declared tree is under the root, so
//! [`measure`] totals the root and records each subtree's subtotal on the way
//! back up.
//!
//! **The series is compacted**: a value equal to the last recorded one is
//! dropped, and two samples of one series are never closer than
//! [`MIN_SAMPLE_GAP`]. Readers must carry the last value forward rather than
//! assume a fixed interval.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use app_schema::disk_usage::{DiskUsageRow, ROOT_PATH};
use datalib_core::disk;
use datalib_core::repo::DynAppRepo;
use serde::Serialize;
use tokio::sync::RwLock;

use crate::watch::{RootEvent, RootFrame, Table};

/// How often the root is walked *while a run is in flight*. Between
/// runs it isn't walked at all — see the module docs.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

/// The floor on the spacing between two recorded samples of one series.
/// Equal to [`SAMPLE_INTERVAL`], so in practice every changed
/// measurement is recorded; it is stated separately because it is a
/// rule about the *timeseries*, not about how often we happen to look.
pub const MIN_SAMPLE_GAP: Duration = Duration::from_secs(5);

/// How much history the API hands out, and how much is kept in memory.
/// The sparklines draw exactly this span.
pub const HISTORY_WINDOW: Duration = Duration::from_secs(5 * 60);

/// How many rows to read back at startup when seeding the window.
/// Generous: the read is one query, once, and the rows are three
/// columns each.
const SEED_ROWS: usize = 4_000;

/// The file name whose size splits a raw store's total in two.
const BLOBS_FILE: &str = datalib_core::layout::BLOBS_DB;

/// One measurement of one tree, as the API hands it out.
#[derive(Debug, Clone, Serialize)]
pub struct UsageSample {
    /// ISO-8601 with explicit local offset, per AGENTS.md.
    pub at: String,
    pub bytes: u64,
}

/// A breakdown of one tree's total that is worth showing.
#[derive(Debug, Clone, Serialize)]
pub struct StoragePart {
    pub label: String,
    pub bytes: u64,
}

/// Bytes for one tree, with the recent history behind the number.
#[derive(Debug, Clone, Serialize)]
pub struct OutputStorage {
    /// The tree, data-root-relative: a step id, or `.` for the root.
    pub path: String,
    /// Resolved absolute path, for the desktop app's reveal IPC. The
    /// server is the side that knows where the root is.
    pub abs: String,
    /// The directory doesn't exist yet — nothing has written it.
    /// Distinct from a real zero, so the UI can show "—" rather than
    /// "0 B", which would read as "ran, and produced nothing".
    pub present: bool,
    pub bytes: u64,
    /// A breakdown worth showing, when the path has one. A raw store
    /// splits into entity rows and attachment blobs, and the split is
    /// the answer to "why is this so big" far more often than the
    /// total is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<StoragePart>,
    /// Samples inside the window, oldest first, plus (when there is
    /// one) the newest sample *before* the window — without that
    /// carry-in a series that hasn't moved in ten minutes would arrive
    /// empty and draw as nothing rather than as a flat line.
    pub history: Vec<UsageSample>,
}

/// The whole answer `GET /api/pipeline/storage` gives.
#[derive(Debug, Clone, Serialize)]
pub struct PipelineStorage {
    /// The data root as a whole — every byte under it, including trees
    /// no step declares (`system/`, the stores, a stray download).
    pub root: OutputStorage,
    /// One entry per declared tree — every group's directory and every
    /// step's — in config order.
    pub outputs: Vec<OutputStorage>,
    /// The span `history` covers, in seconds. The UI scales its
    /// sparklines against this rather than against a constant of its
    /// own, so the two can't disagree about what "recent" means.
    pub window_secs: u64,
    /// When the last walk finished, in UTC, or null when none has yet
    /// — the state a just-booted server is in for its first walk, and
    /// the only case where a zero here doesn't mean an empty disk.
    pub measured_at_utc: Option<String>,
}

/// What one walk found.
#[derive(Debug, Clone, Default)]
pub struct Measurement {
    /// Every byte under the root.
    pub root_bytes: u64,
    /// Per requested tree, in the order requested.
    pub trees: BTreeMap<String, TreeUsage>,
}

#[derive(Debug, Clone, Default)]
pub struct TreeUsage {
    pub present: bool,
    pub bytes: u64,
    /// Size of the tree's direct `blobs.sqlite`, when it has one.
    pub blob_bytes: u64,
}

pub fn measure(root: &Path, want: &BTreeSet<String>) -> Measurement {
    let mut trees: BTreeMap<String, TreeUsage> = want
        .iter()
        .map(|p| (p.clone(), TreeUsage::default()))
        .collect();
    let root_bytes = disk::measure_subtrees(root, &mut |rel, size| {
        if let Some(tree) = trees.get_mut(rel) {
            tree.present = true;
            tree.bytes = size.bytes;
        }
    })
    .bytes;
    // One extra stat per *wanted* tree, of which there are a handful —
    // far cheaper than teaching the shared walk about a filename only
    // this caller cares about.
    for (rel, tree) in trees.iter_mut() {
        if !tree.present {
            continue;
        }
        tree.blob_bytes = root
            .join(rel)
            .join(BLOBS_FILE)
            .symlink_metadata()
            .ok()
            .filter(|m| !m.is_dir())
            .map_or(0, |m| m.len());
    }
    Measurement { root_bytes, trees }
}

/// One series' newest value plus its recent samples.
#[derive(Debug, Default, Clone)]
struct Series {
    present: bool,
    bytes: u64,
    blob_bytes: u64,
    /// Oldest first. Holds the window, plus at most one sample from
    /// before it as the carry-in value.
    history: VecDeque<UsageSample>,
    /// Monotonic stamp of the last *recorded* sample. Monotonic rather
    /// than the wall clock in `history`, because it is what
    /// [`MIN_SAMPLE_GAP`] is measured against and a wall clock can step.
    last_recorded: Option<Instant>,
}

#[derive(Debug, Default)]
struct MonitorState {
    series: BTreeMap<String, Series>,
    measured_at_utc: Option<String>,
    /// When a walk last *finished*. Finished, not started: the question
    /// a refresh asks is "has anything looked at the disk since I got
    /// here", and a walk that began before the caller arrived may have
    /// read the tree before the change the caller is asking about.
    walk_finished: Option<Instant>,
}

/// The live view of what the root weighs.
pub struct UsageMonitor {
    state: RwLock<MonitorState>,
    /// Free space on the root's disk, sampled on its own clock
    /// (`disk_free`).
    pub free: crate::disk_free::DiskFreeMonitor,
    /// Held for the length of a walk, so two never overlap. Walks are
    /// I/O-bound over the same tree; running them concurrently would
    /// double the reads to produce one answer.
    walking: tokio::sync::Mutex<()>,
}

impl Default for UsageMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageMonitor {
    pub fn new() -> Self {
        Self {
            state: RwLock::new(MonitorState::default()),
            free: crate::disk_free::DiskFreeMonitor::default(),
            walking: tokio::sync::Mutex::default(),
        }
    }

    pub async fn walked_since(&self, arrived: Instant) -> bool {
        self.state
            .read()
            .await
            .walk_finished
            .is_some_and(|t| t >= arrived)
    }

    pub async fn observe(
        &self,
        m: &Measurement,
        now_mono: Instant,
        now_iso: &str,
    ) -> Vec<DiskUsageRow> {
        let now = datalib_time::split_stamp(now_iso);
        let mut st = self.state.write().await;
        st.measured_at_utc = Some(now.utc.clone());
        st.walk_finished = Some(now_mono);
        let mut rows = Vec::new();
        let mut record = |st: &mut MonitorState, path: &str, u: &TreeUsage| {
            let s = st.series.entry(path.to_string()).or_default();
            s.present = u.present;
            s.bytes = u.bytes;
            s.blob_bytes = u.blob_bytes;
            // Both rules, and both have to hold: a repeat says nothing,
            // and two samples closer than the floor are noise even when
            // they differ.
            let unchanged = s.history.back().is_some_and(|last| last.bytes == u.bytes);
            let too_soon = s
                .last_recorded
                .is_some_and(|t| now_mono.duration_since(t) < MIN_SAMPLE_GAP);
            if unchanged || too_soon {
                return;
            }
            s.history.push_back(UsageSample {
                at: now.utc.clone(),
                bytes: u.bytes,
            });
            s.last_recorded = Some(now_mono);
            prune(&mut s.history);
            rows.push(DiskUsageRow {
                path: path.to_string(),
                measured_at_utc: now.utc.clone(),
                tz_offset: now.tz_offset.clone(),
                bytes: u.bytes as i64,
            });
        };
        record(
            &mut st,
            ROOT_PATH,
            &TreeUsage {
                present: true,
                bytes: m.root_bytes,
                blob_bytes: 0,
            },
        );
        // `record` borrows `st` mutably per call, so the tree loop can't
        // hold an iterator into `m.trees` and `st` at once — clone the
        // small map of names first.
        let trees: Vec<(String, TreeUsage)> = m
            .trees
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (path, u) in &trees {
            record(&mut st, path, u);
        }
        rows
    }

    pub async fn seed(&self, rows: Vec<DiskUsageRow>) {
        let mut by_series: BTreeMap<String, Vec<UsageSample>> = BTreeMap::new();
        for r in rows {
            by_series.entry(r.path).or_default().push(UsageSample {
                at: r.measured_at_utc,
                bytes: r.bytes.max(0) as u64,
            });
        }
        let mut st = self.state.write().await;
        for (path, samples) in by_series {
            let s = st.series.entry(path).or_default();
            s.history = seeded_window(samples);
            // The newest seeded sample is also the value to show until
            // the first fresh walk lands — otherwise a restart reads as
            // an empty disk for a few seconds.
            if let Some(last) = s.history.back() {
                s.bytes = last.bytes;
                s.present = last.bytes > 0;
            }
            // `last_recorded` stays None: these samples are from a
            // previous process, so the gap rule has nothing to measure
            // against and the first fresh measurement should record.
        }
    }

    /// Build the API's answer for a config's declared trees — see
    /// [`declared_trees`] — in the order given.
    pub async fn snapshot(&self, root: &Path, tree_ids: &[String]) -> PipelineStorage {
        let st = self.state.read().await;
        let outputs = tree_ids
            .iter()
            .map(|id| st.output(id, root.join(id)))
            .collect();
        PipelineStorage {
            root: st.output(ROOT_PATH, root.to_path_buf()),
            outputs,
            window_secs: HISTORY_WINDOW.as_secs(),
            measured_at_utc: st.measured_at_utc.clone(),
        }
    }
}

impl MonitorState {
    fn output(&self, path: &str, abs: PathBuf) -> OutputStorage {
        let s = self.series.get(path);
        let bytes = s.map(|s| s.bytes).unwrap_or(0);
        let blob_bytes = s.map(|s| s.blob_bytes).unwrap_or(0);
        let parts = if blob_bytes > 0 {
            vec![
                StoragePart {
                    label: "entities".into(),
                    bytes: bytes.saturating_sub(blob_bytes),
                },
                StoragePart {
                    label: "attachments".into(),
                    bytes: blob_bytes,
                },
            ]
        } else {
            Vec::new()
        };
        OutputStorage {
            path: path.to_string(),
            abs: abs.to_string_lossy().into_owned(),
            present: s.map(|s| s.present).unwrap_or(false),
            bytes,
            parts,
            history: s
                .map(|s| s.history.iter().cloned().collect())
                .unwrap_or_default(),
        }
    }
}

/// An ISO-8601 stamp as epoch milliseconds, or `None` if it doesn't
/// parse. Every stamp here is written by us, so a failure means a row
/// hand-edited or written by an older format — skip it rather than
/// guess.
fn parse_ms(at: &str) -> Option<i64> {
    datalib_time::parse_strict(at)
        .ok()
        .map(|t| t.to_unix_millis())
}

/// Samples read back from a store, in any order, as a series' history:
/// everything inside the window, led by the newest sample from before it
/// — the value the window opens at. With nothing inside, only the last
/// known value, which draws as a flat line until a new sample lands.
pub(crate) fn seeded_window(samples: Vec<UsageSample>) -> VecDeque<UsageSample> {
    let cutoff = jiff::Timestamp::now().as_millisecond() - HISTORY_WINDOW.as_millis() as i64;
    let mut timed: Vec<(i64, UsageSample)> = samples
        .into_iter()
        .filter_map(|s| Some((parse_ms(&s.at)?, s)))
        .collect();
    timed.sort_by_key(|(ms, _)| *ms);
    let start = match timed.iter().position(|(ms, _)| *ms >= cutoff) {
        Some(0) => 0,
        Some(i) => i - 1,
        None => timed.len().saturating_sub(1),
    };
    timed.into_iter().skip(start).map(|(_, s)| s).collect()
}

pub(crate) fn prune(history: &mut VecDeque<UsageSample>) {
    let Some(newest) = history.back().and_then(|s| parse_ms(&s.at)) else {
        return;
    };
    let cutoff = newest - HISTORY_WINDOW.as_millis() as i64;
    // Drop the front while the one behind it would still serve as the
    // carry-in — i.e. while it too is at or before the cutoff.
    while history.len() > 1 {
        match history.get(1).and_then(|s| parse_ms(&s.at)) {
            Some(ms) if ms <= cutoff => {
                history.pop_front();
            }
            _ => break,
        }
    }
}

/// Every tree the config declares, in config order: each group's
/// directory, then each step's. A group's directory holds its steps'
/// trees, and the walk records a subtotal at both levels, so the Manage
/// screen's group row has a measured series of its own rather than a sum
/// of two step functions sampled at different instants.
/// The trees the walker records: every declared one, and two no config
/// names — `system/`, and the run store's directory inside it — for the
/// Manage screen's System group.
pub fn measured_trees(config_path: &Path) -> Vec<String> {
    let mut trees = declared_trees(config_path);
    trees.push(datalib_core::layout::SYSTEM_DIR.to_string());
    trees.push(datalib_core::layout::RUNS_DIR_REL.to_string());
    trees
}

pub fn declared_trees(config_path: &Path) -> Vec<String> {
    match datalib_config::load(config_path) {
        Ok((cfg, _root)) => {
            let mut seen = BTreeSet::new();
            cfg.groups
                .iter()
                .map(|g| g.id.clone())
                .chain(cfg.steps.iter().map(|s| s.id.clone()))
                .filter(|id| seen.insert(id.clone()))
                .collect()
        }
        Err(_) => Vec::new(),
    }
}

/// Walk the root once and fold what it finds into the monitor and the
/// store, then say so on `events`: a writer in this process knows what
/// it wrote, which the filesystem watcher never would for a doltlite
/// file. Returns false when the walk did not happen.
pub async fn sample_once(
    monitor: &UsageMonitor,
    repo: &DynAppRepo,
    root: Arc<PathBuf>,
    coalesce_since: Option<Instant>,
    events: &crate::watch::RootTx,
) -> bool {
    let queued_at = Instant::now();
    // Serialize first, then re-check: while this was queued behind
    // another walk, that walk may have answered the question.
    let _walking = monitor.walking.lock().await;
    let queued = queued_at.elapsed();
    let on_demand = coalesce_since.is_some();
    if let Some(arrived) = coalesce_since {
        if monitor.walked_since(arrived).await {
            tracing::debug!(
                queued_ms = queued.as_millis() as u64,
                "usage: a walk that finished while this one queued answered it"
            );
            return false;
        }
    }
    let walk_started = Instant::now();
    let config_path = datalib_config::root_config_path(&root);
    // A recursive read_dir of a large root is not something to do on
    // the async executor.
    let measured = tokio::task::spawn_blocking(move || {
        let want: BTreeSet<String> = measured_trees(&config_path).into_iter().collect();
        measure(&root, &want)
    })
    .await;
    let m = match measured {
        Ok(m) => m,
        Err(e) => {
            // Skipping beats taking the server's whole usage history
            // down with it.
            tracing::warn!("usage: the walk of the data root panicked, so it is skipped: {e}");
            return false;
        }
    };
    let walk = walk_started.elapsed();
    let now_iso = datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339();
    let rows = monitor.observe(&m, Instant::now(), &now_iso).await;
    let record_started = Instant::now();
    if let Err(e) = repo.record_disk_usage(&rows).await {
        tracing::warn!("usage: could not record {} sample(s): {e}", rows.len());
    }
    tracing::debug!(
        on_demand,
        queued_ms = queued.as_millis() as u64,
        walk_ms = walk.as_millis() as u64,
        record_ms = record_started.elapsed().as_millis() as u64,
        samples = rows.len(),
        "usage: walked the data root"
    );
    // `Err` means nobody is subscribed. The Manage rows carry each
    // tree's bytes, so they moved too. A walk a request asked for is
    // that request's echo, and the frames say so.
    let chain = crate::loop_guard::from_this_request();
    for table in [Table::Storage, Table::ManageRows] {
        let event = RootEvent::TableChanged { table };
        let _ = events.send(RootFrame { event, chain });
    }
    true
}

/// A measurement asked for by a request, rather than by the clock.
pub async fn sample_on_demand(
    monitor: &UsageMonitor,
    repo: &DynAppRepo,
    root: Arc<PathBuf>,
    events: &crate::watch::RootTx,
) {
    let arrived = Instant::now();
    sample_once(monitor, repo, root, Some(arrived), events).await;
}

/// The stamp before which a sample is dropped: `days` before `now`, in the
/// store's UTC form, so text order is instant order.
fn retention_cutoff(now: &datalib_time::IsoOffsetTimestamp, days: u32) -> String {
    now.bump_micros(-i64::from(days) * 86_400 * 1_000_000)
        .to_utc_and_offset()
        .0
}

/// The config's `disk_usage_days`, read at each use so an edit takes effect
/// at the next run's end; the default when the config cannot be read, which
/// is reported where it is edited.
fn disk_usage_days_of(config_path: &Path) -> u32 {
    std::fs::read_to_string(config_path)
        .ok()
        .and_then(|text| datalib_config::parse_graded(&text).0.run_history)
        .unwrap_or_default()
        .disk_usage_days
}

async fn delete_old_samples(repo: &DynAppRepo, root: &Path) {
    let days = disk_usage_days_of(&datalib_config::root_config_path(root));
    let cutoff = retention_cutoff(&datalib_time::IsoOffsetTimestamp::now_local(), days);
    match repo.delete_disk_stats_before(&cutoff).await {
        Ok(0) => {}
        Ok(n) => tracing::debug!("usage: dropped {n} sample(s) older than {days} days"),
        Err(e) => tracing::warn!("usage: could not drop samples older than {days} days: {e}"),
    }
}

fn should_walk(running: bool, was_running: bool, since_last_walk: Duration) -> bool {
    let started = running && !was_running;
    let ended = !running && was_running;
    let due = running && since_last_walk >= SAMPLE_INTERVAL;
    started || ended || due
}

pub async fn run(
    monitor: Arc<UsageMonitor>,
    repo: DynAppRepo,
    root: Arc<PathBuf>,
    events: crate::watch::RootTx,
    sync: crate::supervisor::SyncControl,
) {
    delete_old_samples(&repo, &root).await;
    match repo.recent_disk_usage(SEED_ROWS).await {
        Ok(rows) => monitor.seed(rows).await,
        Err(e) => tracing::warn!("usage: could not read the recorded history: {e}"),
    }
    // Subscribe before the startup walk, so a run that begins during it
    // is not missed.
    let mut rx = events.subscribe();
    sample_once(&monitor, &repo, root.clone(), None, &events).await;

    let mut was_running = false;
    let mut last_walk = Instant::now();
    loop {
        match rx.recv().await {
            Ok(_) => {}
            // Lagged means a burst outran this receiver, which is only
            // ever a reason to look sooner rather than later — the
            // events carry nothing this loop reads.
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            // The watcher and its heartbeat are gone, which happens
            // only at shutdown. Nothing left to wake us.
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
        // This loop's own `storage` frame comes back through `rx` too;
        // it costs one pass through `should_walk`, which a frame never
        // satisfies on its own — a walk needs a run to have started,
        // ended, or been going for the interval.
        let running = sync.running();
        if should_walk(running, was_running, last_walk.elapsed()) {
            sample_once(&monitor, &repo, root.clone(), None, &events).await;
            last_walk = Instant::now();
        }
        if was_running && !running {
            delete_old_samples(&repo, &root).await;
        }
        was_running = running;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(bytes: u64) -> TreeUsage {
        TreeUsage {
            present: true,
            bytes,
            blob_bytes: 0,
        }
    }

    /// One walk answers for the root *and* every tree asked about, and
    /// the subtotals nest — a tree's bytes are part of the root's.
    #[test]
    fn one_walk_totals_the_root_and_each_declared_tree() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        std::fs::create_dir_all(root.join("slack/ingest")).unwrap();
        std::fs::create_dir_all(root.join("slack/render_markdown")).unwrap();
        std::fs::create_dir_all(root.join("system")).unwrap();
        std::fs::write(root.join("slack/ingest").join(BLOBS_FILE), vec![7u8; 300]).unwrap();
        std::fs::write(
            root.join("slack/ingest/entities.doltlite_db"),
            vec![7u8; 100],
        )
        .unwrap();
        std::fs::write(root.join("slack/render_markdown/a.md"), vec![7u8; 50]).unwrap();
        std::fs::write(root.join("system/lock"), vec![7u8; 5]).unwrap();

        let want: BTreeSet<String> = [
            "slack",
            "slack/ingest",
            "slack/render_markdown",
            "pdfs/ingest",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let m = measure(root, &want);

        assert_eq!(m.root_bytes, 455);
        assert_eq!(m.trees["slack/ingest"].bytes, 400);
        assert_eq!(m.trees["slack/ingest"].blob_bytes, 300);
        assert_eq!(m.trees["slack/render_markdown"].bytes, 50);
        // The group's directory is wanted too, and it nests: its total
        // is both steps' trees, measured on the same walk, with no
        // blobs split of its own — that belongs to the raw store.
        assert_eq!(m.trees["slack"].bytes, 450);
        assert_eq!(m.trees["slack"].blob_bytes, 0);
        // Declared but never written: zero *and* absent, which is what
        // lets the UI draw "—" rather than "0 B".
        assert!(!m.trees["pdfs/ingest"].present);
        assert_eq!(m.trees["pdfs/ingest"].bytes, 0);
    }

    /// The wanted set is every group's directory and every step's tree,
    /// so the Manage screen's group row measures the folder it names.
    #[test]
    fn declared_trees_names_each_group_directory_and_each_step() {
        let td = tempfile::tempdir().unwrap();
        let config = td.path().join("config.toml");
        std::fs::write(
            &config,
            r#"
[[groups]]
id = "slack"
type = "slack"

[[steps]]
id = "slack/ingest"
command = "datalib-step run ingest slack"

[[steps]]
id = "slack/render_markdown"
command = "datalib-step run render_markdown slack"
inputs = ["slack/ingest"]
reads = "pinned"

[[steps]]
id = "custom/out"
command = "my-step"
"#,
        )
        .unwrap();
        assert_eq!(
            declared_trees(&config),
            [
                "slack",
                "slack/ingest",
                "slack/render_markdown",
                "custom/out"
            ]
            .map(String::from)
            .to_vec()
        );
    }

    /// A symlink is its own entry, never the tree it points at —
    /// otherwise a cycle never returns and a shared target is counted
    /// twice.
    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/big"), vec![7u8; 1000]).unwrap();
        // Relative, so the link's own size does not depend on where the
        // temp folder is.
        std::os::unix::fs::symlink("a", root.join("loop")).unwrap();
        let m = measure(root, &BTreeSet::new());
        assert!(m.root_bytes < 1100, "followed the link: {}", m.root_bytes);
    }

    /// The two compaction rules, which is the whole contract the stored
    /// timeseries has with its readers.
    #[tokio::test]
    async fn a_repeat_and_a_too_soon_sample_are_both_dropped() {
        let mon = UsageMonitor::new();
        let t0 = Instant::now();
        let mut m = Measurement {
            root_bytes: 100,
            ..Default::default()
        };
        m.trees.insert("a/raw".into(), tree(10));

        let first = mon.observe(&m, t0, "2026-09-02T10:00:00-07:00").await;
        assert_eq!(first.len(), 2, "the first sample of each series records");

        // Same numbers, a full gap later: nothing to say.
        let repeat = mon
            .observe(&m, t0 + MIN_SAMPLE_GAP, "2026-09-02T10:00:05-07:00")
            .await;
        assert!(repeat.is_empty(), "an unchanged measurement recorded");

        // Changed, but inside the gap: still nothing.
        m.root_bytes = 200;
        let hasty = mon
            .observe(&m, t0 + Duration::from_secs(1), "2026-09-02T10:00:01-07:00")
            .await;
        assert!(hasty.is_empty(), "a sample inside the gap recorded");

        // Changed, and far enough out.
        let good = mon
            .observe(
                &m,
                t0 + Duration::from_secs(30),
                "2026-09-02T10:00:30-07:00",
            )
            .await;
        assert_eq!(good.len(), 1);
        assert_eq!(good[0].path, ROOT_PATH);
        assert_eq!(good[0].bytes, 200);
    }

    /// The newest value is always the last measurement, recorded or
    /// not — compaction bounds the *history*, never what the column
    /// says right now.
    #[tokio::test]
    async fn the_current_value_tracks_every_measurement() {
        let mon = UsageMonitor::new();
        let root = std::path::Path::new("/data");
        let t0 = Instant::now();
        let mut m = Measurement::default();
        m.trees.insert("a/raw".into(), tree(10));
        mon.observe(&m, t0, "2026-09-02T10:00:00-07:00").await;

        m.trees.insert("a/raw".into(), tree(99));
        // Inside the gap, so nothing is recorded…
        let rows = mon
            .observe(&m, t0 + Duration::from_secs(1), "2026-09-02T10:00:01-07:00")
            .await;
        assert!(rows.is_empty());

        // …but the number on screen is the fresh one.
        let snap = mon.snapshot(root, &["a/raw".to_string()]).await;
        assert_eq!(snap.outputs[0].bytes, 99);
        assert_eq!(snap.outputs[0].history.len(), 1, "history stays compacted");
        assert_eq!(snap.outputs[0].abs, "/data/a/raw");
    }

    /// A step the config declares but nothing has written yet is
    /// reported as absent rather than omitted — the row exists, it just
    /// has nothing on disk.
    #[tokio::test]
    async fn a_declared_but_unmeasured_step_is_absent_not_missing() {
        let mon = UsageMonitor::new();
        let snap = mon
            .snapshot(std::path::Path::new("/data"), &["never/raw".to_string()])
            .await;
        assert_eq!(snap.outputs.len(), 1);
        assert!(!snap.outputs[0].present);
        assert!(snap.outputs[0].history.is_empty());
        assert_eq!(snap.measured_at_utc, None, "no walk has happened yet");
    }

    /// The cutoff is `days` whole days before the moment given, in UTC,
    /// whatever offset the clock is in.
    #[test]
    fn the_retention_cutoff_is_days_before_now_in_utc() {
        let now = datalib_time::parse_strict("2026-09-30T10:00:00-07:00").unwrap();
        assert_eq!(
            retention_cutoff(&now, 30),
            "2026-08-31T17:00:00.000000+00:00"
        );
        assert_eq!(
            retention_cutoff(&now, 0),
            "2026-09-30T17:00:00.000000+00:00"
        );
    }

    /// No config, or one with no `disk_usage_days`, keeps the default; one
    /// that names it is read.
    #[test]
    fn disk_usage_days_comes_from_run_history() {
        let td = tempfile::tempdir().unwrap();
        let config = td.path().join("config.toml");
        let default = datalib_config::RunHistory::default().disk_usage_days;
        assert_eq!(default, 30);
        assert_eq!(disk_usage_days_of(&config), default);
        std::fs::write(&config, "[run_history]\nmax_runs = 5\n").unwrap();
        assert_eq!(disk_usage_days_of(&config), default);
        std::fs::write(&config, "[run_history]\ndisk_usage_days = 7\n").unwrap();
        assert_eq!(disk_usage_days_of(&config), 7);
    }

    /// When the loop walks, stated as a table.
    #[test]
    fn a_walk_is_owed_at_the_edges_of_a_run_and_never_between_them() {
        let idle = Duration::ZERO;
        let long = SAMPLE_INTERVAL * 2;

        // Nothing running, however long it has been: no walk. This is
        // the whole point of the gate.
        assert!(!should_walk(false, false, idle));
        assert!(!should_walk(false, false, long));

        // A run starts: walk immediately, so the series has a point at
        // the beginning rather than one interval into it.
        assert!(should_walk(true, false, idle));

        // Continuing: on the interval, not on every predicate poll.
        assert!(!should_walk(true, true, idle));
        assert!(should_walk(true, true, SAMPLE_INTERVAL));

        // A run that began and ended inside one interval still gets
        // both its edges — which is the pair a short sync depends on.
        assert!(should_walk(false, true, idle));
    }

    /// Refreshes coalesce on *finished* walks, not on recent ones.
    #[tokio::test]
    async fn a_refresh_coalesces_only_on_a_walk_that_finished_after_it_arrived() {
        let mon = UsageMonitor::new();
        let t0 = Instant::now();
        // Nothing has ever walked: everyone walks.
        assert!(!mon.walked_since(t0).await);

        // A walk finishes at t0+1s.
        mon.observe(
            &Measurement::default(),
            t0 + Duration::from_secs(1),
            "2026-09-02T10:00:01-07:00",
        )
        .await;

        // Someone who arrived before it finished is covered by it…
        assert!(mon.walked_since(t0).await);
        // …and someone who arrived after it is not, however recent it is.
        assert!(!mon.walked_since(t0 + Duration::from_secs(2)).await);
    }

    /// Seeding keeps the newest sample from *before* the window, which
    /// is the value the window opens at. Without it a series that
    /// hasn't moved in an hour arrives empty and draws as nothing.
    #[tokio::test]
    async fn seeding_keeps_one_sample_from_before_the_window() {
        let mon = UsageMonitor::new();
        let old = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(2);
        let older = old - jiff::SignedDuration::from_hours(1);
        mon.seed(vec![
            DiskUsageRow {
                path: "a/raw".into(),
                measured_at_utc: datalib_time::IsoOffsetTimestamp::utc(old).to_rfc3339(),
                tz_offset: None,
                bytes: 42,
            },
            DiskUsageRow {
                path: "a/raw".into(),
                measured_at_utc: datalib_time::IsoOffsetTimestamp::utc(older).to_rfc3339(),
                tz_offset: None,
                bytes: 41,
            },
        ])
        .await;
        let snap = mon
            .snapshot(std::path::Path::new("/data"), &["a/raw".to_string()])
            .await;
        assert_eq!(snap.outputs[0].history.len(), 1);
        assert_eq!(snap.outputs[0].history[0].bytes, 42, "kept the newest");
    }
}
