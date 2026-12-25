//! TEI files a person put in a folder, read into the raw store.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl::run_problems;
use datalib_etl::stop::StopFlag;
use datalib_etl_files::file_changes_scan::{self, ScanOptions};
use datalib_etl_files::file_checkpoint;
use datalib_etl_files::fingerprint_cache::FingerprintCache;

use super::schema_raw::PERSEUS_FILES;
use super::{FetchSummary, RawDb};

const CHECKPOINT_SCOPE: &str = "perseus/files";

pub struct FolderOptions {
    pub db: RawDb,
    pub root: PathBuf,
    pub cache: FingerprintCache,
    /// The run's pinned now.
    pub now: String,
    pub progress: Progress,
}

/// The `.xml` files right in the folder: a file is known by its name
/// alone, and two folders inside it may each hold one of the same name.
pub async fn fetch(opts: FolderOptions) -> Result<FetchSummary> {
    let FolderOptions {
        db,
        root,
        cache,
        progress,
        ..
    } = &opts;
    let now = datalib_time::parse_strict(&opts.now).context("parse the run's now")?;
    let never_stops = StopFlag::new();
    run_problems::collecting(db.pool(), &never_stops, &now, |found| async move {
        let options = ScanOptions {
            ignore: vec!["*/".to_string()],
            progress: progress.clone(),
            ..Default::default()
        };
        let is_xml = |p: &Path| p.extension().is_some_and(|e| e == "xml");
        let scan = file_changes_scan::list(cache, root, &options, is_xml).await?;
        scan.report_problems(&found, PERSEUS_FILES);
        let prev = file_checkpoint::load_cursor(db.pool(), CHECKPOINT_SCOPE).await?;
        let changes = scan.changes_since(&prev, |_| true);
        let mut summary = FetchSummary::default();
        let mut read = BTreeSet::new();
        for &f in changes.to_read() {
            match changes.read_if_changed_by_path(f).await {
                Ok(None) => {}
                Ok(Some(file)) => {
                    let scanned = (CHECKPOINT_SCOPE, &file.file, found.now());
                    db.write_file(&f.rel, &file.bytes, Some(scanned)).await?;
                    summary.fetched += 1;
                    summary.bytes += file.bytes.len() as u64;
                    read.insert(f.rel.as_str());
                }
                Err(e) => {
                    summary.failed += 1;
                    found.record_failed(PERSEUS_FILES, &f.rel, format!("{e:#}"));
                }
            }
        }
        for name in changes.gone_by_path(&read) {
            db.delete_scanned(CHECKPOINT_SCOPE, name).await?;
        }
        scan.finish().await?;
        Ok(summary)
    })
    .await
}
