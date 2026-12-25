//! Google Takeout extractor entry point.

pub mod attachment_path;
pub mod coverage;
pub mod db;
pub mod export_records;
pub mod gemini_apps;
pub mod google_chat;
pub mod google_meet;
pub mod google_voice;
pub mod held;
pub mod keep;
pub mod maps_photos;
pub mod maps_reviews;
pub mod maps_saved_places;
pub mod mdl_html;
pub mod my_activity;
pub mod my_maps;
pub mod notebooklm;
pub mod other_files;
pub mod per_file;
pub mod play_books;
pub mod play_store;
pub mod saved_lists;
pub mod schema_raw;
pub mod shape;
pub mod tasks;
pub mod time;
pub mod unpack;
pub mod youtube_subscriptions;
pub mod youtube_watch_history;

pub use db::{db_path_for, RawDb};
use export_records::ExportFeed;

use datalib_etl::download_problems::{RunProblem, RunProblemKind};
use datalib_etl_files::fingerprint_cache::{abs_key, canonical_root, FingerprintCache};
use datalib_etl_files::{file_changes_scan, file_checkpoint};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_problems::{Reason, Severity};
use datalib_sql::{sql_id, Sql};
use serde::{Deserialize, Serialize};
use strum::VariantArray as _;
use tracing::{info, warn};

/// One switch per Takeout feed. Defaults are all `false` — a fresh
/// user has to enable each feed consciously; INGEST.md says why
/// that matters and what each flag writes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncFlags {
    pub maps_reviews: bool,
    pub maps_saved_places: bool,
    pub maps_photos: bool,
    pub youtube_watch_history: bool,
    pub youtube_subscriptions: bool,
    pub google_chat: bool,
    pub gemini_apps: bool,
    /// Google Voice (`Voice/` subtree): texts, voicemails, calls, bills.
    pub google_voice: bool,
    /// When `google_voice` is on, also process the `Voice/Spam/` folder
    /// (download + render). Off by default — spam is bulky and only
    /// useful for parser hardening / practice corpora.
    pub google_voice_include_spam: bool,
    /// Maps lists under `Saved/`, with the notes on their places.
    pub maps_saved_lists: bool,
    /// My Maps maps (`My Maps/*.kmz`): pins, lines and shapes.
    pub my_maps: bool,
    /// Play Books highlights, notes, bookmarks and listening positions.
    pub play_books: bool,
    /// Keep notes and lists, with the pictures and recordings on them.
    pub keep: bool,
    /// Google Tasks lists.
    pub tasks: bool,
    /// My Activity's page for each product but Gemini: searches, files opened,
    /// videos watched.
    pub my_activity: bool,
    /// NotebookLM notebooks: their chats, and what their sources are.
    pub notebooklm: bool,
    /// What was installed, acquired and bought on Google Play.
    pub play_store: bool,
    /// Google Meet's history of calls.
    pub google_meet: bool,
    /// Every file the feeds above do not keep all of, whole
    /// ([`other_files`]).
    pub other_files: bool,
}

impl SyncFlags {
    pub fn all() -> Self {
        Self {
            maps_reviews: true,
            maps_saved_places: true,
            maps_photos: true,
            youtube_watch_history: true,
            youtube_subscriptions: true,
            google_chat: true,
            gemini_apps: true,
            google_voice: true,
            google_voice_include_spam: true,
            maps_saved_lists: true,
            my_maps: true,
            play_books: true,
            keep: true,
            tasks: true,
            my_activity: true,
            notebooklm: true,
            play_store: true,
            google_meet: true,
            other_files: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The store this run writes into, opened and closed by the caller.
    /// A download never opens a store of its own: one writer per file
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    /// Root of the user's Takeout export: the unpacked `Takeout/` folder
    /// (the one holding `Maps (your places)/`, `Google Chat/` and the
    /// rest), or a folder holding the `.zip` or `.tgz` parts of one export.
    pub input_path: PathBuf,
    /// Host-wide fingerprint cache: the shared answer to "did this
    /// file change?". Every feed's resume cursor is a content hash
    /// read through it, so an unchanged export costs a `stat` per
    /// file and no re-reads.
    pub cache: FingerprintCache,
    /// Per-feed opt-in switches.
    pub sync: SyncFlags,
    pub progress: Progress,
    pub control: DownloadControl,
    /// The run's now, which every stamp this download writes says.
    pub now: datalib_time::IsoOffsetTimestamp,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct FetchSummary {
    pub maps_reviews: usize,
    pub maps_saved_places: usize,
    pub maps_photos: usize,
    pub youtube_watch_history: usize,
    pub youtube_subscriptions: usize,
    pub chat_groups: usize,
    pub chat_users: usize,
    pub chat_messages: usize,
    pub chat_attachments: usize,
    pub gemini_activity: usize,
    pub gemini_attachments: usize,
    pub voice_messages: usize,
    pub voice_bills: usize,
    pub voice_greetings: usize,
    pub voice_attachments: usize,
    pub maps_saved_lists: usize,
    pub my_maps_placemarks: usize,
    pub play_books_annotations: usize,
    /// Rows of `export_records`, whichever feed they are of.
    pub export_records: usize,
    pub blobs_stored: usize,
    /// Files kept whole that were not before.
    pub other_files: usize,
    /// Files kept whole that the export no longer has.
    pub other_files_removed: usize,
    /// Feeds that failed as a whole, each a `phase:<feed>` problem row.
    pub feeds_failed: usize,
    /// Records deleted because the export no longer holds them.
    pub removed: usize,
    /// Export files that are gone since the last run, in the feeds read.
    pub files_removed: usize,
    /// The archive parts the export came as; 0 for an unpacked one.
    pub archives: usize,
    /// Files unpacked from them. 0 with parts means nothing in them
    /// changed since a run last finished reading them, so none was read.
    pub unpacked: usize,
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let now = opts.now.clone();
    run_problems::collecting(&pool, &stop, &now, |found| read_export(opts, found)).await
}

/// A person may delete an export once it is read, so one that is not there,
/// or has nothing in it, is only a warning to a store that has read one: it
/// lists nothing, so nothing is deleted.
fn export_not_there(path: &Path) -> RunProblem {
    RunProblem {
        kind: RunProblemKind::Listing,
        name: "export".to_string(),
        detail: format!(
            "{} holds no export; what was read from it before is kept",
            path.display()
        ),
        reason: Reason::NotFound,
        severity: Severity::Warning,
    }
}

async fn holds_records(db: &RawDb) -> Result<bool> {
    for table in schema_raw::DATA_TABLES
        .iter()
        .chain(schema_raw::EDGE_TABLES)
    {
        // Audited: `table` is one of this source's own.
        let any: bool = Sql::dynamic(
            sql_id!("google_takeout.find_any_record"),
            format!("SELECT EXISTS(SELECT 1 FROM {table})"),
        )
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .with_context(|| format!("look for a row of {table}"))?;
        if any {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn read_export(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    if !opts.input_path.exists() && holds_records(&opts.db).await? {
        found.push(export_not_there(&opts.input_path));
        return Ok(FetchSummary::default());
    }
    let parts = datalib_etl_files::archive::parts_in(&opts.input_path)?;
    if parts.is_empty() {
        let (summary, scan) = read_tree(&opts, &opts.input_path, &found).await?;
        let nothing_there = scan
            .files
            .iter()
            .all(|f| other_files::is_the_computers(&f.rel));
        if nothing_there && holds_records(&opts.db).await? {
            found.push(export_not_there(&opts.input_path));
        }
        let files = scan.files.iter().map(|f| (f.rel.as_str(), f.size));
        found.skipped(
            coverage::PART,
            coverage::unread(files, &opts.sync).into_problems(),
        );
        return Ok(summary);
    }
    read_archives(&opts, &parts, &found).await
}

/// Hash the parts (a `stat` each once the cache has them), and unless the
/// feeds that are on already finished reading these very parts, unpack what
/// they read into a temporary directory and read that.
async fn read_archives(
    opts: &FetchOptions,
    parts: &[String],
    found: &RunProblems,
) -> Result<FetchSummary> {
    let names: BTreeSet<&str> = parts.iter().map(String::as_str).collect();
    let scan_opts = file_changes_scan::ScanOptions {
        max_depth: Some(1),
        progress: opts.progress.clone(),
        ..Default::default()
    };
    let hashed = file_changes_scan::scan(&opts.cache, &opts.input_path, &scan_opts, |p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| names.contains(n))
    })
    .await?;
    if hashed.files.len() != parts.len() {
        let read: BTreeSet<&str> = hashed.files.iter().map(|f| f.rel.as_str()).collect();
        let missing: Vec<&str> = names.difference(&read).copied().collect();
        bail!(
            "{} of the export's {} parts could not be read: {}",
            missing.len(),
            parts.len(),
            missing.join(", ")
        );
    }

    let pool = opts.db.pool();
    let stamps = unpack::stamps(&opts.sync, &hashed.files);
    let prev = file_checkpoint::load_cursor(pool, unpack::SCOPE).await?;
    if unpack::unchanged(&opts.sync, &prev, &stamps) {
        info!(
            event = "takeout_archives_unchanged",
            parts = parts.len(),
            "the export's parts are the ones last read; nothing to read"
        );
        return Ok(FetchSummary {
            archives: parts.len(),
            ..FetchSummary::default()
        });
    }

    let tmp = tempfile::tempdir().context("create a directory to unpack the export into")?;
    let root = tmp.path().join("Takeout");
    std::fs::create_dir_all(&root).with_context(|| format!("create {}", root.display()))?;
    opts.progress
        .set_message(&format!("unpacking {} parts of the export", parts.len()));
    let unpacked = {
        let paths: Vec<PathBuf> = hashed.files.iter().map(|f| f.path.clone()).collect();
        let (sync, dest, stop) = (opts.sync.clone(), root.clone(), opts.control.stop.clone());
        tokio::task::spawn_blocking(move || unpack::unpack(&paths, &sync, &dest, &stop))
            .await
            .context("unpack task panicked")??
    };
    let listed = unpacked
        .listed
        .iter()
        .map(|(rel, size)| (rel.as_str(), *size));
    found.skipped(
        coverage::PART,
        coverage::unread(listed, &opts.sync).into_problems(),
    );
    let read = read_tree(opts, &root, found).await;
    delete_fingerprints_under(&opts.cache, &root).await?;
    let (mut summary, scan) = read?;

    let finished =
        !opts.control.stop.requested() && summary.feeds_failed == 0 && scan.errors.is_empty();
    if finished {
        file_checkpoint::clear_scope(pool, unpack::SCOPE).await?;
        for stamp in &stamps {
            file_checkpoint::record_file_pool(pool, unpack::SCOPE, stamp, found.now()).await?;
        }
    }
    summary.archives = parts.len();
    summary.unpacked = unpacked.files;
    Ok(summary)
}

/// The host-wide cache keeps a fingerprint per path, and a temporary
/// directory's paths are never seen again.
async fn delete_fingerprints_under(cache: &FingerprintCache, root: &Path) -> Result<()> {
    let root = canonical_root(root);
    let cached = cache.load_under(&root).await?;
    let keys: Vec<String> = cached.paths().map(|rel| abs_key(&root, rel)).collect();
    cache.delete_paths(&keys).await?;
    Ok(())
}

/// Every feed that is on, over the unpacked export at `root`.
async fn read_tree(
    opts: &FetchOptions,
    root: &Path,
    found: &RunProblems,
) -> Result<(FetchSummary, file_changes_scan::Listing)> {
    let db = opts.db.clone();

    let mut summary = FetchSummary::default();
    let progress = &opts.progress;
    // One listing of the export, up front, so the walk happens once rather
    // than nine times in nine slightly different shapes. Nothing is hashed
    // here: this folder is new every time, so each feed reads and hashes only
    // the files that are its own.
    let walked = file_changes_scan::list(
        &opts.cache,
        root,
        &file_changes_scan::ScanOptions {
            links: datalib_etl_files::fswalk::Links::Refused,
            progress: opts.progress.clone(),
            ..Default::default()
        },
        |_| true,
    )
    .await?;
    for e in &walked.errors {
        warn!(event = "takeout_walk_error", path = %e.path.display(), error = %e.error, "an entry of the export could not be walked");
    }
    let scan = &walked;
    scan.report_problems(found, "files");

    if opts.sync.maps_reviews {
        if let Some(n) = found
            .run_phase(
                "maps_reviews",
                maps_reviews::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.maps_reviews = n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.maps_saved_places {
        if let Some(n) = found
            .run_phase(
                "maps_saved_places",
                maps_saved_places::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.maps_saved_places = n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.maps_photos {
        if let Some(s) = found
            .run_phase(
                "maps_photos",
                maps_photos::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.maps_photos = s.rows;
            summary.blobs_stored += s.blobs;
            summary.removed += s.removed;
            summary.files_removed += s.files_removed;
        }
    }
    if opts.sync.youtube_watch_history {
        if let Some(n) = found
            .run_phase(
                "youtube_watch_history",
                youtube_watch_history::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.youtube_watch_history = n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.youtube_subscriptions {
        if let Some(n) = found
            .run_phase(
                "youtube_subscriptions",
                youtube_subscriptions::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.youtube_subscriptions = n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.google_chat {
        if let Some(s) = found
            .run_phase(
                "google_chat",
                google_chat::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.chat_groups += s.groups;
            summary.chat_users += s.users;
            summary.chat_messages += s.messages;
            summary.chat_attachments += s.attachments;
            summary.blobs_stored += s.blobs_stored;
            summary.removed += s.removed;
            summary.files_removed += s.files_removed;
        }
    }
    if opts.sync.gemini_apps {
        if let Some(s) = found
            .run_phase(
                "gemini_apps",
                gemini_apps::ingest(&db, scan, progress, found),
            )
            .await
        {
            summary.gemini_activity += s.activity;
            summary.gemini_attachments += s.attachments;
            summary.blobs_stored += s.blobs_stored;
            summary.removed += s.removed;
        }
    }
    if opts.sync.google_voice {
        // Records here are keyed by what they say, so this feed needs every
        // Voice file's hash before it can decide which to read.
        let voice_files = scan
            .hashed_where(|f| file_changes_scan::is_under(&f.rel, "Voice"))
            .await?;
        voice_files.report_unreadable(found, "files");
        let voice = google_voice::ingest(
            &db,
            &voice_files,
            opts.sync.google_voice_include_spam,
            progress,
            found,
        );
        if let Some(s) = found.run_phase("google_voice", voice).await {
            summary.voice_messages += s.messages;
            summary.voice_bills += s.bills;
            summary.voice_greetings += s.greetings;
            summary.voice_attachments += s.attachments;
            summary.blobs_stored += s.blobs_stored;
            summary.removed += s.removed;
            summary.files_removed += s.files_removed;
            found.extend(s.held_back);
        }
    }
    if opts.sync.maps_saved_lists {
        let feed = saved_lists::ingest(&db, scan, progress, found);
        if let Some(n) = found.run_phase("maps_saved_lists", feed).await {
            summary.maps_saved_lists = n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.my_maps {
        let feed = my_maps::ingest(&db, scan, progress, found);
        if let Some(n) = found.run_phase("my_maps", feed).await {
            summary.my_maps_placemarks = n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.play_books {
        let feed = play_books::ingest(&db, scan, progress, found);
        if let Some(n) = found.run_phase("play_books", feed).await {
            summary.play_books_annotations = n.written;
            summary.removed += n.removed;
        }
    }
    for &feed in ExportFeed::VARIANTS {
        if !feed.is_on(&opts.sync) {
            continue;
        }
        let read = export_records::ingest(&db, scan, feed, progress, found);
        if let Some(n) = found.run_phase(feed.as_str(), read).await {
            summary.export_records += n.written;
            summary.removed += n.removed;
        }
    }
    if opts.sync.keep {
        let files = keep::ingest_attachments(&db, scan, found);
        if let Some(stored) = found.run_phase("keep_attachments", files).await {
            summary.blobs_stored += stored;
        }
    }
    // Last: a feed that ran says which files its rows hold all of.
    if opts.sync.other_files {
        let files = other_files::ingest(&db, scan, progress, found);
        if let Some(s) = found.run_phase(other_files::NAME, files).await {
            summary.other_files = s.stored;
            summary.other_files_removed = s.removed;
        }
    }
    summary.feeds_failed = found.count(RunProblemKind::Phase);
    walked.finish().await?;

    Ok((summary, walked))
}

/// A file that is not in the layout its reader knows: `what` says how.
/// Nothing is stored or deleted on its word, and the feed fails where a
/// person sees it, so a newer export Google reshaped cannot empty a table.
pub(crate) fn unknown_layout(file: &str, what: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{file} {what}, so it is not in a layout this reader knows; nothing was stored or deleted"
    )
}

/// A file that lists entries none of which could be read is a layout
/// that moved, not a product emptied upstream.
pub(crate) fn require_some_read(file: &str, listed: usize, read: usize) -> Result<()> {
    if listed > 0 && read == 0 {
        return Err(unknown_layout(
            file,
            &format!("lists {listed} entries and none could be read"),
        ));
    }
    Ok(())
}
