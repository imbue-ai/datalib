//! The `media` download side: walk a tree, work out what each audio,
//! image, video and playlist file is, and record it.

pub mod db;
pub mod kind;
pub mod meta;
pub mod payload;
pub mod playlist;
pub mod schema_raw;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use datalib_etl::download_problems::{RecordProblem, SkippedRecord};
use datalib_etl::progress::Progress;
use datalib_etl::prune;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::stop::StopFlag;
use datalib_etl_files::deleted_files::{self, ByPath};
use datalib_etl_files::file_changes_scan;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_files::fswalk;

use datalib_etl_media_config::WhenDeletedUpstream;
use datalib_problems::{Problem, Reason, Severity};

pub use db::{db_path_for, RawDb, WriteBatch};
use kind::{Container, MediaClass};
use schema_raw::{
    MediaAudioRow, MediaFileRow, MediaItemRow, MediaPlaylistEntryRow, MediaPlaylistRow,
    MediaScanMetaRow, MediaVisualRow, MEDIA_DELETED_FILES,
};

/// Rows flushed to the store at a time. Bounded so memory stays flat on
/// a library of any size; the batch is a transaction, not a commit.
const BATCH_SIZE: usize = 2_000;

/// Refuse to parse a playlist bigger than this. A real one is
/// kilobytes; a multi-megabyte `.m3u8` is a generated stream manifest
/// or a corrupt file.
const MAX_PLAYLIST_BYTES: u64 = 16 * 1024 * 1024;

pub struct FetchOptions {
    pub db: RawDb,
    /// The source's id, used as the `media_scan_meta` key.
    pub source_id: String,
    /// Tree to scan.
    pub root: PathBuf,
    pub ignore: Vec<String>,
    /// This host's shared fingerprint cache. Host state, so it lives
    /// outside the scan store — see [`datalib_etl_files::fingerprint_cache`].
    pub cache: FingerprintCache,
    pub max_bytes: Option<u64>,
    pub payload_max_bytes: Option<u64>,
    pub playlists: bool,
    pub skip_dataless: bool,
    pub when_deleted: WhenDeletedUpstream,
    /// Run-pinned "now", per AGENTS.md — steps prefer `DATALIB_DAG_NOW`
    /// over sampling their own clock so one run's outputs agree. Every
    /// stamp this scan writes is this instant, as UTC with its offset
    /// beside it.
    pub now: String,
    pub progress: Progress,
}

#[derive(Debug, Default, Clone)]
pub struct FetchSummary {
    /// Everything the walk covered, playlists included. `hashed +
    /// reused` accounts for exactly this — which `files_seen` does not,
    /// since it excludes playlists.
    pub entries_scanned: usize,
    /// Media files visited (playlists excluded).
    pub files_seen: usize,
    /// Files whose bytes were actually read and hashed — playlists
    /// among them. They are hashed once, by the scan, rather than again
    /// when they are parsed.
    pub hashed: usize,
    /// Files whose digest came from this host's fingerprint cache, so
    /// no bytes were read.
    pub reused: usize,
    /// Distinct items (by content) behind those paths.
    pub items: usize,
    pub audio: usize,
    pub images: usize,
    pub videos: usize,
    /// Items that got a metadata-excluding payload hash.
    pub payload_hashed: usize,
    /// Items whose container has no payload recipe, or which were past
    /// `payload_max_bytes`.
    pub payload_skipped: usize,
    pub playlists: usize,
    pub playlist_entries: usize,
    /// Entries naming a path inside the scanned tree. Says nothing
    /// about whether a file is at that path — that is a join, not a
    /// scan-time fact.
    pub playlist_entries_in_tree: usize,
    /// `.m3u8` files that turned out to be HLS stream manifests.
    pub hls_skipped: usize,
    /// Files skipped for being cloud placeholders with no local data.
    pub dataless_skipped: usize,
    /// Paths skipped for exceeding `max_bytes`.
    pub too_large: usize,
    /// Path rows dropped because this scan did not see them — files and
    /// playlists that are gone from the tree.
    pub removed: usize,
    /// Files and playlists that are gone and whose rows are kept, whenever
    /// they went.
    pub kept_deleted: usize,
    /// Items no path names any more, dropped with their class rows.
    pub items_removed: usize,
    pub errors: usize,
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    fetch_with(opts, identify).await
}

/// What reads one file's bytes into its rows: [`identify`], or in a
/// test, one that panics.
type Identify = fn(&Path, i64, &str, &FetchOptions) -> Result<Identified>;

async fn fetch_with(opts: FetchOptions, identify: Identify) -> Result<FetchSummary> {
    let pool = opts.db.pool().clone();
    // The scan has no stop to honour, so it always covers the whole tree.
    let never_stops = StopFlag::new();
    let now = datalib_time::parse_strict(&opts.now)
        .with_context(|| format!("parse the run's now {:?}", opts.now))?;
    run_problems::collecting(&pool, &never_stops, &now, |found| {
        scan_tree(opts, found, identify)
    })
    .await
}

async fn scan_tree(
    opts: FetchOptions,
    found: RunProblems,
    identify: Identify,
) -> Result<FetchSummary> {
    let mut summary = FetchSummary::default();
    let now = found.now().clone();

    // The rescan cache, read once so the walk never touches the
    // database. Nothing is deleted here: stale rows are deleted at the
    // *end* of the scan, which is what lets an interrupted run leave
    // usable cursors behind (see the reconcile at the end of this function).
    let mut prev = opts.db.load_prev().await.context("load rescan cache")?;

    // Written before the walk, so an interrupted scan still leaves a
    // record of which tree it was reading.
    opts.db
        .write_scan_meta(
            &MediaScanMetaRow {
                id: opts.source_id.clone(),
                root: opts.root.to_string_lossy().to_string(),
            },
            &now,
        )
        .await
        .context("record scan root")?;

    // One walk, hashing only what this host's shared cache cannot
    // vouch for. `scan_with` rather than `scan` because a dataless file
    // — evicted to iCloud — must not be read at all: it has a size and
    // an mtime, and touching a byte silently pulls the whole thing back
    // over the network.
    let dataless = std::sync::Mutex::new(Vec::new());
    let scan = file_changes_scan::scan_with(
        &opts.cache,
        &opts.root,
        &file_changes_scan::ScanOptions {
            ignore: opts.ignore.clone(),
            max_bytes: opts.max_bytes,
            progress: opts.progress.clone(),
            ..Default::default()
        },
        kind::accept,
        |walked| {
            if opts.skip_dataless && is_dataless(walked) {
                tracing::info!(path = %walked.path.display(), "media_skipped_dataless");
                dataless.lock().unwrap().push(walked.rel.clone());
                return false;
            }
            true
        },
    )
    .await?;
    summary.errors += scan.errors.len();
    scan.report_problems(&found, "files");
    let dataless = dataless.into_inner().unwrap();
    summary.dataless_skipped = dataless.len();
    found.skipped("cloud_placeholders", cloud_placeholders(&dataless));
    // A file the scan found and did not read — evicted to the cloud, or
    // over `max_bytes` — is still there, so its rows stay.
    let declined = scan.present_unread.clone();
    let mut there: HashMap<String, String> = HashMap::with_capacity(scan.files.len());
    for rel in &declined {
        let held = [prev.paths.remove(rel), prev.playlists.remove(rel)];
        there.extend(held.into_iter().flatten().map(|hash| (rel.clone(), hash)));
    }
    let hashed = scan.files.iter();
    there.extend(hashed.map(|f| (f.rel.clone(), fswalk::to_hex(&f.blake3))));
    summary.entries_scanned = scan.files.len();
    summary.too_large = scan.over_max_bytes.len();
    summary.hashed = scan.stats.hashed;
    summary.reused = scan.stats.reused;
    opts.progress.set_length(Some(scan.files.len() as u64));

    let mut playlist_files = Vec::new();
    let mut batch = WriteBatch::default();
    // Items identified during *this* scan, so N copies of one file are
    // parsed once rather than N times.
    let mut seen_items: std::collections::HashSet<String> = std::collections::HashSet::new();

    for f in &scan.files {
        opts.progress.inc(1);

        if kind::is_playlist_extension(&f.path) {
            playlist_files.push(f.clone());
            continue;
        }
        summary.files_seen += 1;
        let hash_hex = fswalk::to_hex(&f.blake3);
        // Taking the entry out is how this path is marked as still
        // indexed; what remains in `prev.paths` at the end is the set
        // of rows to delete.
        prev.paths.remove(&f.rel);

        // ── Identify, once per distinct content ──────────────────────
        if !prev.known_items.contains(&hash_hex) && !seen_items.contains(&hash_hex) {
            // The parsers are third-party code reading untrusted bytes,
            // so a panic in one is this file's failure, not the scan's.
            let read = || identify(&f.path, f.size, &hash_hex, &opts);
            match run_problems::catching_panics(read) {
                Ok(id) => {
                    seen_items.insert(hash_hex.clone());
                    summary.items += 1;
                    match id.item.media_class {
                        MediaClass::Audio => summary.audio += 1,
                        MediaClass::Image => summary.images += 1,
                        MediaClass::Video => summary.videos += 1,
                    }
                    if id.item.payload_blake3.is_some() {
                        summary.payload_hashed += 1;
                    } else {
                        summary.payload_skipped += 1;
                    }
                    batch.items.push(id.item);
                    if let Some(a) = id.audio {
                        batch.audio.push(a);
                    }
                    if let Some(v) = id.visual {
                        batch.visual.push(v);
                    }
                }
                // Retried every scan: an item that never identified is
                // not in `known_items`.
                Err(e) => {
                    summary.errors += 1;
                    found.record_failed("media_files", &f.rel, format!("{e:#}"));
                    continue;
                }
            }
        }

        batch.files.push(MediaFileRow {
            id: f.rel.clone(),
            blake3: hash_hex,
        });

        if batch.len() >= BATCH_SIZE {
            opts.db.write_batch(&batch, &now).await?;
            batch.clear();
        }
    }
    opts.db.write_batch(&batch, &now).await?;

    if opts.playlists {
        scan_playlists(
            &opts,
            &now,
            &playlist_files,
            &mut prev,
            &mut summary,
            &found,
        )
        .await?;
    }

    // Reconcile last. Whatever is still in the cache was never visited,
    // so it is a path that is gone — unless the walk reported errors, when
    // an unreadable folder's files look gone too, and nothing is deleted.
    let is_whole = scan.errors.is_empty();
    // A playlist still in the folder and not visited is one the settings
    // leave out now.
    let left_out = prev.playlists.keys().filter(|rel| there.contains_key(*rel));
    let left_out: Vec<String> = left_out.cloned().collect();
    let gone = is_whole.then(|| {
        prev.paths
            .into_iter()
            .chain(prev.playlists)
            .collect::<ByPath>()
    });
    let marked = deleted_files::load(opts.db.pool(), MEDIA_DELETED_FILES).await?;
    let settled = deleted_files::settle(marked, &there, gone, opts.when_deleted);
    opts.db.mark_deleted(&settled, &now).await?;
    summary.kept_deleted = settled.kept;
    prune::record_kept("media_files", settled.kept);
    if is_whole {
        let playlists = [settled.delete.as_slice(), &left_out].concat();
        summary.removed = (opts.db.delete_files(&settled.delete).await?
            + opts
                .db
                .delete_playlists(&playlists)
                .await
                .context("delete vanished playlists")?) as usize;
        // An item is reached only through a path, so one no path names is
        // gone from the tree. A file moved within it is named at its new
        // path by now, and keeps its item.
        summary.items_removed = opts.db.delete_unnamed_items().await? as usize;
    }
    // Every scan retries every file it could not read, so a row stands
    // only on a path this scan did not try: under an entry the walk could
    // not read, or found and not read (dataless, or over `max_bytes`).
    let declined: std::collections::HashSet<String> = declined.into_iter().collect();
    for table in ["media_files", "media_playlists"] {
        let (declined, unseen) = (declined.clone(), scan.unseen());
        found.records_tried_all_but(table, move |id| declined.contains(id) || unseen(id));
    }
    Ok(summary)
}

/// The one warning on every file the scan left in the cloud. One, because a
/// library evicted to iCloud is most of a library. The file it names is the
/// first by path, so an unchanged tree says the same thing and writes nothing.
fn cloud_placeholders(dataless: &[String]) -> Option<SkippedRecord> {
    let first = dataless.iter().min()?;
    let count = match dataless.len() {
        1 => "1 file is".to_string(),
        n => format!("{n} files are"),
    };
    Some(SkippedRecord {
        entry: "cloud_placeholders".to_string(),
        severity: Severity::Warning,
        problem: Problem::explained(
            Reason::DeliberateLoss,
            None,
            &format!("{count} in the cloud and not on this computer, so not read. One is {first}"),
        ),
    })
}

/// A cloud placeholder: the file has a size but no allocated blocks, so its
/// bytes are not here.
///
/// Reading one asks Dropbox or iCloud to materialize the file, so a first scan
/// of an evicted library would try to pull the whole thing down. Consulted
/// through [`file_changes_scan::scan_with`]'s admit hook, the only place that sees a stat
/// *before* anything reads.
///
/// A heuristic: a filesystem reporting no block counts at all looks entirely
/// evicted, which is why `skip_dataless` can be turned off. iCloud's `.icloud`
/// markers need no handling — `kind::accept` never visits them.
fn is_dataless(walked: &datalib_etl_files::fswalk::WalkedFile) -> bool {
    walked.no_blocks && walked.stat.size > 0
}

/// What one distinct item's worth of bytes turned out to be.
struct Identified {
    item: MediaItemRow,
    audio: Option<MediaAudioRow>,
    visual: Option<MediaVisualRow>,
}

fn identify(path: &Path, size: i64, blake3: &str, opts: &FetchOptions) -> Result<Identified> {
    let head = read_head(path)?;
    let container = Container::sniff(&head);
    let class = kind::resolve_class(container, path);

    // The payload hash is a second pass over the file, so it is the one
    // thing gated on size. NULL above the ceiling, and the summary says
    // how often that happened.
    let payload = match opts.payload_max_bytes {
        Some(max) if size as u64 > max => {
            tracing::debug!(path = %path.display(), size, "media_payload_skipped_too_large");
            None
        }
        _ => payload::compute(path, container)
            .with_context(|| format!("payload hash {}", path.display()))?,
    };

    let m = meta::extract(path, class, container);
    let item = MediaItemRow {
        blake3: blake3.to_string(),
        size_bytes: size,
        media_class: class,
        container,
        codec: m.codec.clone(),
        duration_ms: m.duration_ms,
        payload_blake3: payload.as_ref().map(|p| p.blake3.clone()),
        payload_scheme: payload.as_ref().map(|p| p.scheme.to_string()),
    };

    let audio = m.audio.map(|meta| MediaAudioRow {
        blake3: blake3.to_string(),
        meta,
    });
    let visual = m.visual.map(|meta| MediaVisualRow {
        blake3: blake3.to_string(),
        meta,
    });

    Ok(Identified {
        item,
        audio,
        visual,
    })
}

fn read_head(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut buf = vec![0u8; kind::SNIFF_LEN];
    let n = f
        .read(&mut buf)
        .with_context(|| format!("read head of {}", path.display()))?;
    buf.truncate(n);
    Ok(buf)
}

async fn scan_playlists(
    opts: &FetchOptions,
    now: &datalib_time::IsoOffsetTimestamp,
    files: &[file_changes_scan::ScannedFile],
    prev: &mut db::PrevCache,
    summary: &mut FetchSummary,
    found: &RunProblems,
) -> Result<()> {
    let mut rows: Vec<MediaPlaylistRow> = Vec::new();
    let mut entries: Vec<MediaPlaylistEntryRow> = Vec::new();

    for f in files {
        let size = f.size as u64;
        if size == 0 {
            continue;
        }
        if size > MAX_PLAYLIST_BYTES {
            prev.playlists.remove(&f.rel);
            found.records_failed([RecordProblem::over_size_limit(
                "media_playlists",
                &f.rel,
                format!("over {MAX_PLAYLIST_BYTES} bytes, so it was not read as a playlist"),
            )]);
            continue;
        }
        // Seen, whatever we decide about it below — an HLS manifest we
        // skip, or one that would not read, is still not a playlist that
        // vanished.
        prev.playlists.remove(&f.rel);
        // No dataless check here: the scan's admit hook already refused
        // to read those, so they never reached this list.
        let bytes = match std::fs::read(&f.path) {
            Ok(b) => b,
            Err(e) => {
                summary.errors += 1;
                found.record_failed("media_playlists", &f.rel, e.to_string());
                continue;
            }
        };

        let parsed = match run_problems::catching_panics(|| Ok(playlist::parse(&bytes))) {
            Ok(p) => p,
            Err(e) => {
                summary.errors += 1;
                found.record_failed("media_playlists", &f.rel, format!("{e:#}"));
                continue;
            }
        };
        if parsed.is_hls {
            // A stream manifest, not something a person made. Counted
            // so a corpus full of them is visible rather than puzzling.
            summary.hls_skipped += 1;
            tracing::debug!(path = %f.rel, "media_playlist_is_hls");
            // A file that *became* an HLS manifest since the last scan
            // must lose its old playlist row. Its path was taken out of
            // `prev.playlists` above, so the reconcile would keep it.
            opts.db
                .delete_playlists(std::slice::from_ref(&f.rel))
                .await?;
            continue;
        }

        // A playlist is rewritten whole. Clearing first is what makes a
        // *shortened* playlist lose its trailing entries, which an
        // upsert keyed on `<path>#<position>` would leave behind.
        opts.db.clear_playlist_entries(&f.rel).await?;

        // Already hashed by the scan; re-reading would be a second
        // pass over bytes we hold the digest for.
        let hash = fswalk::to_hex(&f.blake3);
        for e in &parsed.entries {
            // `resolve` is pure string work against the playlist's own
            // path — no I/O, no database. Whether a file is actually
            // there is a join at read time, not a column: see
            // `MediaPlaylistEntryRow::resolved_path`.
            let resolved_path = playlist::resolve(&e.target_raw, e.target_kind, &f.rel);
            if resolved_path.is_some() {
                summary.playlist_entries_in_tree += 1;
            }
            entries.push(MediaPlaylistEntryRow {
                id: format!("{}#{}", f.rel, e.position),
                playlist_id: f.rel.clone(),
                position: e.position,
                target_raw: e.target_raw.clone(),
                target_kind: e.target_kind.as_str().to_string(),
                resolved_path,
                ext_title: e.ext_title.clone(),
                ext_duration_s: e.ext_duration_s,
            });
        }

        summary.playlists += 1;
        summary.playlist_entries += parsed.entries.len();
        rows.push(MediaPlaylistRow {
            id: f.rel.clone(),
            blake3: hash,
            format: playlist::format_of(&f.path).to_string(),
            title: parsed.title.clone(),
            entry_count: parsed.entries.len() as i64,
        });

        if entries.len() >= BATCH_SIZE {
            opts.db.write_playlists(&rows, &entries, now).await?;
            rows.clear();
            entries.clear();
        }
    }
    opts.db.write_playlists(&rows, &entries, now).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use meta::tests::jpeg_with_date_time_original;

    use datalib_sql::{test_sql, Sql};
    fn panics_on_red_alert(
        path: &Path,
        size: i64,
        blake3: &str,
        opts: &FetchOptions,
    ) -> Result<Identified> {
        if path.ends_with("red_alert.jpg") {
            panic!("a parser met bytes it did not expect");
        }
        identify(path, size, blake3, opts)
    }

    async fn scan(root: &Path, raw: &Path, db: &RawDb, identify: Identify) -> FetchSummary {
        let cache = FingerprintCache::open(&raw.join("fingerprints.sqlite"))
            .await
            .unwrap();
        let summary = fetch_with(
            FetchOptions {
                db: db.clone(),
                source_id: "tng_media".into(),
                root: root.to_path_buf(),
                ignore: vec![],
                cache: cache.clone(),
                max_bytes: None,
                payload_max_bytes: None,
                playlists: true,
                skip_dataless: false,
                when_deleted: WhenDeletedUpstream::default(),
                now: "2364-04-13T08:45:00-07:00".into(),
                progress: Progress::noop(),
            },
            identify,
        )
        .await
        .unwrap();
        cache.pool().close().await;
        summary
    }

    async fn column(db: &RawDb, sql: Sql) -> Vec<String> {
        sql.query_scalar().fetch_all(db.pool()).await.unwrap()
    }

    /// A parser that panicked on one file ended the whole scan, and the
    /// file was never stored, so every later run met it again and the
    /// source never synced another file.
    #[tokio::test]
    async fn a_file_whose_parser_panics_costs_only_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let (root, raw) = (dir.path().join("photos"), dir.path().join("raw"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&raw).unwrap();
        for (name, time) in [
            ("bridge.jpg", "2364:04:13 08:45:00"),
            ("red_alert.jpg", "2364:04:13 08:46:00"),
            ("ten_forward.jpg", "2364:04:13 08:47:00"),
        ] {
            std::fs::write(
                root.join(name),
                jpeg_with_date_time_original(time.as_bytes()),
            )
            .unwrap();
        }
        let db = RawDb::open(&db_path_for(&raw)).await.unwrap();

        let summary = scan(&root, &raw, &db, panics_on_red_alert).await;
        assert_eq!((summary.items, summary.errors), (2, 1));
        assert_eq!(
            column(&db, test_sql!("SELECT id FROM media_files ORDER BY id")).await,
            ["bridge.jpg", "ten_forward.jpg"]
        );
        let problems: Vec<(String, String)> = test_sql!("SELECT scope_key, sample FROM problems")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(
            problems,
            [(
                "media_files:red_alert.jpg".to_string(),
                "panicked: a parser met bytes it did not expect".to_string()
            )]
        );

        scan(&root, &raw, &db, identify).await;
        assert_eq!(
            column(&db, test_sql!("SELECT id FROM media_files ORDER BY id")).await,
            ["bridge.jpg", "red_alert.jpg", "ten_forward.jpg"],
            "the next run tries the file again"
        );
        assert!(column(&db, test_sql!("SELECT scope_key FROM problems"))
            .await
            .is_empty());
        db.pool().close().await;
    }
}
