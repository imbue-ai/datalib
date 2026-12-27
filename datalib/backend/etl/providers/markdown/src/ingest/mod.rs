//! The `markdown` download side: walk a folder, and store each markdown
//! file's text under its path. Turning a note into a page is the render
//! step's job.

pub mod db;
pub mod schema_raw;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};

use datalib_etl::progress::Progress;
use datalib_etl::prune;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::stop::StopFlag;
use datalib_etl_files::deleted_files::{self, ByPath};
use datalib_etl_files::file_changes_scan::{self, ReadFile};
use datalib_etl_files::file_checkpoint;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_markdown_config::WhenDeletedUpstream;
use datalib_problems::{Problem, Reason, Severity};
use datalib_time::RecordStampPrecision;

pub use db::{db_path_for, RawDb};
use schema_raw::{MarkdownFileRow, MarkdownScanMetaRow, MARKDOWN_DELETED_FILES};

/// The cursor's scope in `ingested_files`.
pub const CHECKPOINT_SCOPE: &str = "markdown/files";

/// The `<table>:<id>` table a file the scan could not read is reported under,
/// the one `file_changes_scan` reports its own under.
const FILES: &str = "files";

pub struct FetchOptions {
    pub db: RawDb,
    /// The source's id, the `markdown_scan_meta` key.
    pub source_id: String,
    /// The folder to scan.
    pub root: PathBuf,
    /// Gitignore-shaped patterns the walk prunes, hidden folders included.
    pub ignore: Vec<String>,
    pub max_bytes: Option<u64>,
    pub when_deleted: WhenDeletedUpstream,
    /// This host's shared fingerprint cache, so an unchanged file costs a
    /// `stat`.
    pub cache: FingerprintCache,
    /// The run-pinned now, as `DATALIB_DAG_NOW` gives it.
    pub now: String,
    pub progress: Progress,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FetchSummary {
    /// Notes and images the walk found and read, or could have.
    pub files_seen: usize,
    /// Notes and images stored that were not stored before.
    pub added: usize,
    /// Notes and images whose file now holds other bytes.
    pub changed: usize,
    /// Files whose bytes are what the store already holds.
    pub unchanged: usize,
    /// Notes and images whose file is gone: deleted, or moved (then
    /// `added` at the new path).
    pub removed: usize,
    /// Notes and images whose file is gone and which are kept, whenever it
    /// went.
    pub kept_deleted: usize,
    /// Images stored this run, new or changed.
    pub images: usize,
    /// Files skipped for exceeding `max_bytes`.
    pub too_large: usize,
    pub errors: usize,
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let pool = opts.db.pool().clone();
    // A scan has no stop to honour: it is a stat per unchanged file, and
    // reads only what changed.
    let never_stops = StopFlag::new();
    let now = datalib_time::parse_strict(&opts.now)
        .with_context(|| format!("parse the run's now {:?}", opts.now))?;
    run_problems::collecting(&pool, &never_stops, &now, |found| scan_folder(opts, found)).await
}

async fn scan_folder(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let db = &opts.db;
    let now = found.now().clone();

    let scan = file_changes_scan::list(
        &opts.cache,
        &opts.root,
        &file_changes_scan::ScanOptions {
            ignore: opts.ignore.clone(),
            max_bytes: opts.max_bytes,
            progress: opts.progress.clone(),
            ..Default::default()
        },
        |p| is_markdown(p) || image_type(p).is_some(),
    )
    .await?;
    db.write_scan_meta(
        &MarkdownScanMetaRow {
            id: opts.source_id.clone(),
            root: opts.root.to_string_lossy().to_string(),
        },
        &now,
    )
    .await
    .context("record scan root")?;
    scan.report_problems(&found, FILES);

    let mut summary = FetchSummary {
        files_seen: scan.files.len() + scan.present_unread.len(),
        too_large: scan.over_max_bytes.len(),
        errors: scan.errors.len(),
        ..Default::default()
    };
    let prev = file_checkpoint::load_cursor(db.pool(), CHECKPOINT_SCOPE).await?;
    let changes = scan.changes_since(&prev, |_| true);
    opts.progress.set_length(Some(scan.files.len() as u64));
    opts.progress.inc(changes.unchanged() as u64);

    let mut read: BTreeSet<&str> = BTreeSet::new();
    for &f in changes.to_read() {
        opts.progress.inc(1);
        let file = match changes.read_if_changed_by_path(f).await {
            Ok(Some(file)) => file,
            Ok(None) => continue,
            // Not stamped, so the next run reads it again; and while it
            // stands unread no deletion is made, since it may be where a
            // vanished note went.
            Err(e) => {
                summary.errors += 1;
                found.record_failed(FILES, &f.rel, format!("{e:#}"));
                continue;
            }
        };
        if let Some(content_type) = image_type(&f.path) {
            db.write_attachment(
                &f.rel,
                &file.bytes,
                Some(content_type),
                CHECKPOINT_SCOPE,
                &file.file,
                &now,
            )
            .await?;
            summary.images += 1;
        } else {
            let (row, problem) = note_row(&file, modified_at(&f.path));
            db.write_file(&row, CHECKPOINT_SCOPE, &file.file, problem, &now)
                .await?;
        }
        if prev.contains_key(&f.rel) {
            summary.changed += 1;
        } else {
            summary.added += 1;
        }
        read.insert(f.rel.as_str());
    }

    // A moved file's old path is gone once its new one is stored.
    let gone = changes.gone_by_path(&read);
    let marked = deleted_files::load(db.pool(), MARKDOWN_DELETED_FILES).await?;
    if !(gone.is_empty() && marked.is_empty()) {
        let mut held = db.held().await?;
        let gone: ByPath = gone
            .into_iter()
            .map(|rel| (rel.to_string(), held.remove(rel).unwrap_or_default()))
            .collect();
        let seen = scan.files.iter().map(|f| &f.rel);
        let seen: BTreeSet<&String> = seen.chain(&scan.present_unread).collect();
        let there: HashMap<String, String> = held
            .into_iter()
            .filter(|(path, _)| seen.contains(path))
            .collect();
        let gone = scan.errors.is_empty().then_some(gone);
        let settled = deleted_files::settle(marked, &there, gone, opts.when_deleted);
        if !settled.is_empty() {
            db.settle(CHECKPOINT_SCOPE, &settled, &now).await?;
        }
        summary.removed = settled.delete.len();
        summary.kept_deleted = settled.kept;
        prune::record_kept(FILES, settled.kept);
    }
    summary.unchanged = changes.unchanged();
    scan.finish().await?;
    Ok(summary)
}

/// A file is a note when its name ends `.md` or `.markdown`, in any case.
fn is_markdown(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// An image a note can show, by its extension in any case, as Obsidian
/// embeds them, with the type it is served as. The blob store keeps the
/// type the bytes' own signature names where it knows one.
fn image_type(p: &Path) -> Option<&'static str> {
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

/// One read file as its row, and what the read could not keep: bytes
/// that are not UTF-8 are replaced, and the file says so until it is read
/// again.
fn note_row(
    file: &ReadFile,
    modified_at: Option<String>,
) -> (MarkdownFileRow, Option<(Severity, Problem)>) {
    let (text, problem) = match String::from_utf8(file.bytes.clone()) {
        Ok(text) => (text, None),
        Err(e) => {
            let text = String::from_utf8_lossy(e.as_bytes()).into_owned();
            let problem = Problem::field(
                "text",
                Reason::CoercionFailed,
                &format!(
                    "not UTF-8 from byte {}: each byte that is not is stored as U+FFFD",
                    e.utf8_error().valid_up_to()
                ),
            );
            (text, Some((Severity::Warning, problem)))
        }
    };
    let row = MarkdownFileRow {
        id: file.file.rel.clone(),
        blake3: file_changes_scan::hex(&file.file.blake3),
        size_bytes: file.file.size,
        modified_at,
        text,
    };
    (row, problem)
}

/// The file's mtime, which names no clock: `Z`.
fn modified_at(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let ms = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
    datalib_time::record_stamp_from_unix_millis_at(
        Some(i64::try_from(ms).ok()?),
        None,
        RecordStampPrecision::Seconds,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_extensions_match_in_any_case() {
        for yes in ["a.md", "a.MD", "Log.Markdown", "dir/x.markdown"] {
            assert!(is_markdown(Path::new(yes)), "{yes}");
        }
        for no in ["a.txt", "md", "a.mdx", "a.md.bak"] {
            assert!(!is_markdown(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn an_image_is_known_by_its_extension_in_any_case() {
        assert_eq!(image_type(Path::new("a/Spot.PNG")), Some("image/png"));
        assert_eq!(image_type(Path::new("x.jpeg")), Some("image/jpeg"));
        for no in ["a.md", "a.pdf", "png", "a.png.bak"] {
            assert_eq!(image_type(Path::new(no)), None, "{no}");
        }
    }

    #[test]
    fn the_mtime_of_a_file_names_no_clock() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log.md");
        std::fs::write(&p, "x").unwrap();
        let stamp = modified_at(&p).unwrap();
        assert!(stamp.ends_with('Z'), "{stamp}");
    }
}
