//! Every file of the export the rows do not hold all of, kept whole, so an
//! export that was read can be deleted. A file another source copies, or
//! that would be the export over again, is left out: [`left_to`] lists them.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{CasEdgeAccumulator, CasEdgeRow as _};
use datalib_etl::bulk::BulkUpsertable as _;
use datalib_etl::download_problems::SkippedRecord;
use datalib_etl::progress::Progress;
use datalib_etl::prune;
use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::file_changes_scan::{self, is_under, ScannedFile};
use datalib_etl_files::file_checkpoint;
use datalib_problems::{Problem, Reason, Severity};
use datalib_sql::sql;

use super::db::RawDb;
use super::held;
use super::schema_raw::ExportFileRow;
use super::shape::shape_rel;

pub const NAME: &str = "other_files";
const SCOPE: &str = "google_takeout/other_files";

/// Bytes held in memory before they are written.
const FLUSH_AT: i64 = 64 * 1024 * 1024;

/// SQLite's own limit on one value.
const MOST_BYTES: i64 = 990_000_000;

#[derive(Debug, Default, Clone, Copy)]
pub struct Summary {
    pub stored: usize,
    pub removed: usize,
}

/// What a person would have to get from elsewhere before deleting the
/// export, or `None` for a file this feed keeps.
pub fn left_to(rel: &str) -> Option<&'static str> {
    if is_under(rel, "Drive") {
        Some("files, which the google_drive source reads")
    } else if is_under(rel, "Mail") && rel.ends_with(".mbox") {
        Some("email, which the email source reads")
    } else if is_under(rel, "Google Photos") {
        Some("photos and videos")
    } else if is_under(rel, "YouTube and YouTube Music/videos") {
        Some("the videos the account uploaded")
    } else {
        None
    }
}

/// A file the computer made, not Google.
pub fn is_the_computers(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name == ".DS_Store" || name.starts_with("._")
}

pub fn keeps(rel: &str) -> bool {
    left_to(rel).is_none() && !is_the_computers(rel)
}

/// Products whose folders a person picks one by one for an export, so one
/// that is missing was left out, not emptied.
const PICKED_BY_FOLDER: [&str; 3] = ["Maps", "My Activity", "YouTube and YouTube Music"];

/// The folder that stands for what `rel` is part of: while it is in the
/// export, a file gone from it is gone.
fn part_of(rel: &str) -> &str {
    let mut slashes = rel.match_indices('/').map(|(at, _)| at);
    let Some(first) = slashes.next() else {
        return rel;
    };
    let product = &rel[..first];
    match slashes.next() {
        Some(second) if PICKED_BY_FOLDER.contains(&product) => &rel[..second],
        _ => product,
    }
}

pub async fn ingest(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    progress: &Progress,
    found: &RunProblems,
) -> Result<Summary> {
    let held = file_checkpoint::load_cursor(db.pool(), held::SCOPE).await?;
    let prev = file_checkpoint::load_cursor(db.pool(), SCOPE).await?;
    let known_held = |rel: &str| {
        let known = scan.file(rel).and_then(|f| f.known);
        known.is_some() && known.as_ref() == held.get(rel)
    };
    let changes = scan.changes_since(&prev, |rel| keeps(rel) && !known_held(rel));

    let mut summary = Summary::default();
    let mut skipped: Vec<SkippedRecord> = Vec::new();
    let mut batch = Batch::default();
    let mut in_rows: BTreeSet<&str> = scan
        .files
        .iter()
        .map(|f| f.rel.as_str())
        .filter(|rel| known_held(rel))
        .collect();
    for &f in changes.to_read() {
        let not_kept = |why: String| SkippedRecord {
            entry: f.rel.clone(),
            severity: Severity::Error,
            problem: Problem::record(
                Reason::FetchFailed,
                &format!("{}: {why}; it is not kept", shape_rel(&f.rel)),
            ),
        };
        if f.size > MOST_BYTES {
            skipped.push(not_kept(format!("{} bytes is too large to store", f.size)));
            continue;
        }
        let read = match changes.read_if_changed_by_path(f).await {
            Ok(Some(read)) => read,
            Ok(None) => continue,
            Err(e) => {
                skipped.push(not_kept(e.root_cause().to_string()));
                continue;
            }
        };
        if held.get(&f.rel) == Some(&read.file.blake3) {
            in_rows.insert(&f.rel);
            continue;
        }
        batch.add(read);
        if batch.bytes >= FLUSH_AT {
            summary.stored += std::mem::take(&mut batch).store(db, found).await?;
            progress.set_message(&format!("{NAME}: {} files kept", summary.stored));
        }
    }
    summary.stored += batch.store(db, found).await?;
    progress.set_message(&format!("{NAME}: {} files kept", summary.stored));
    found.skipped(NAME, skipped);

    if changes.walk_errors == 0 {
        summary.removed = drop_let_go(db, scan, &in_rows, held.keys()).await?;
    }
    Ok(summary)
}

#[derive(Default)]
struct Batch {
    files: CasEdgeAccumulator,
    read: Vec<ScannedFile>,
    bytes: i64,
}

impl Batch {
    fn add(&mut self, read: file_changes_scan::ReadFile) {
        self.bytes += read.file.size;
        self.files
            .add_fetched(part_of(&read.file.rel), &read.file.rel, read.bytes, None);
        self.read.push(read.file);
    }

    /// Store the files, then stamp them: a stamp says the bytes are held.
    async fn store(self, db: &RawDb, found: &RunProblems) -> Result<usize> {
        if self.read.is_empty() {
            return Ok(0);
        }
        let row = |part: &str, rel: &str, blake3: Option<&str>| ExportFileRow {
            id: ExportFileRow::pk_recipe(part, rel),
            owner_id: part.to_string(),
            name: rel.to_string(),
            blake3: blake3.map(str::to_string),
        };
        self.files
            .flush(db.pool(), db.cas(), found.now(), row)
            .await?;
        let mut tx = db.pool().begin().await.context("begin other_files tx")?;
        for file in &self.read {
            file_checkpoint::record_file(&mut tx, SCOPE, file, found.now()).await?;
        }
        tx.commit().await.context("commit other_files tx")?;
        Ok(self.read.len())
    }
}

/// Delete the files the export no longer has, and those whose rows have
/// come to hold all of them. Returns how many were gone from the export.
/// A file gone is not one its rows hold any more, `held` or not.
async fn drop_let_go(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    in_rows: &BTreeSet<&str>,
    held: impl Iterator<Item = &String>,
) -> Result<usize> {
    let kept: Vec<(String, String)> = sql!(
        "google_takeout.list_export_files",
        "SELECT id, name FROM export_files"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("list the files kept whole")?;
    let present: BTreeSet<&str> = scan
        .files
        .iter()
        .map(|f| f.rel.as_str())
        .chain(scan.present_unread.iter().map(String::as_str))
        .collect();
    let gone = |rel: &str| !present.contains(rel) && scan.any_under(part_of(rel));
    let let_go: Vec<&(String, String)> = kept
        .iter()
        .filter(|(_, rel)| in_rows.contains(rel.as_str()) || gone(rel))
        .collect();
    let no_longer_held: Vec<&String> = held.filter(|rel| gone(rel)).collect();
    if let_go.is_empty() && no_longer_held.is_empty() {
        return Ok(0);
    }
    let ids: Vec<String> = let_go.iter().map(|(id, _)| id.clone()).collect();
    let mut tx = db.pool().begin().await.context("begin export_files tx")?;
    prune::delete_ids_in_tx(&mut tx, ExportFileRow::TABLE, &ids).await?;
    for (_, rel) in &let_go {
        file_checkpoint::delete_file_stamp(&mut tx, SCOPE, rel).await?;
    }
    for rel in no_longer_held {
        file_checkpoint::delete_file_stamp(&mut tx, held::SCOPE, rel).await?;
    }
    tx.commit().await.context("commit export_files tx")?;
    Ok(let_go.iter().filter(|(_, rel)| gone(rel)).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_but_the_four_large_products_is_kept() {
        for rel in [
            "Calendar/Bridge.ics",
            "Mail/User Settings/Filters.json",
            "YouTube and YouTube Music/video metadata/videos.csv",
            "archive_browser.html",
            "A product Google adds later/data.bin",
        ] {
            assert!(keeps(rel), "{rel}");
        }
        for rel in [
            "Drive/plans.docx",
            "Mail/All mail Including Spam and Trash.mbox",
            "Google Photos/Risa/horizon.jpg",
            "YouTube and YouTube Music/videos/upload.mp4",
            "Keep/.DS_Store",
            "Keep/._Away team.json",
        ] {
            assert!(!keeps(rel), "{rel}");
        }
    }

    #[test]
    fn a_product_picked_by_folder_is_missing_by_folder() {
        assert_eq!(part_of("Keep/Labels.txt"), "Keep");
        assert_eq!(
            part_of("NotebookLM/Warp/Sources/a.html"),
            "NotebookLM",
            "a notebook gone is a notebook deleted"
        );
        assert_eq!(
            part_of("My Activity/Search/MyActivity.html"),
            "My Activity/Search"
        );
        assert_eq!(part_of("archive_browser.html"), "archive_browser.html");
    }
}
