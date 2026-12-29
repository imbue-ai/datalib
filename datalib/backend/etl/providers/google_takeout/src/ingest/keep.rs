//! `Keep/<note>.json`: a note a file, and beside them the pictures and
//! recordings on them. The `.html` of the same name is the same note.
//!
//! A note's file is named after its title, or after when it was made, so
//! a note is keyed by when it was made, which an edit does not change. By
//! the millisecond: one export gives the microsecond and another gives
//! the same note's as `…000`.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{CasEdgeAccumulator, CasEdgeRow as _};
use datalib_etl::bulk::BulkUpsertable as _;
use datalib_etl::download_problems::SkippedRecord;
use datalib_etl::prune;
use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::{file_changes_scan, file_checkpoint};
use datalib_problems::{Problem, Reason, Severity};
use datalib_sql::sql;
use datalib_time::{record_stamp_from_unix_millis_at, RecordStampPrecision};
use serde_json::Value;

use super::attachment_path::is_plain_file_name;
use super::db::RawDb;
use super::export_records::Record;
use super::gemini_apps::on_disk;
use super::held;
use super::per_file::Feed;
use super::schema_raw::KeepAttachmentRow;
use super::shape::shape_name;

const DIR: &str = "Keep";

pub const FEED: Feed = Feed {
    name: "keep",
    dir: DIR,
    reads: |rel| rel.ends_with(".json"),
    products_inside: false,
};

pub fn parse(rel: &str, bytes: &[u8]) -> Result<Vec<Record>> {
    let note: Value = serde_json::from_slice(bytes).context("parse the note's JSON")?;
    let shape = || super::shape::shape_rel(rel);
    let made = note
        .get("createdTimestampUsec")
        .and_then(Value::as_i64)
        .map(|usec| usec.div_euclid(1000))
        .ok_or_else(|| super::unknown_layout(&shape(), "has no `createdTimestampUsec`"))?;
    Ok(vec![Record {
        key: made.to_string(),
        occurred_at: record_stamp_from_unix_millis_at(
            Some(made),
            None,
            RecordStampPrecision::Millis,
        ),
        payload: note,
    }])
}

/// Store the files notes name whose bytes are not held, and delete the
/// edges no note names any more. Returns how many blobs it stored.
pub async fn ingest_attachments(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    found: &RunProblems,
) -> Result<usize> {
    if !scan.any_under(DIR) {
        return Ok(0);
    }
    report_notes_made_at_once(db, found).await?;
    drop_unnamed(db).await?;
    let owed: Vec<(String, String, Option<String>)> = sql!(
        "google_takeout.list_keep_attachments_owed",
        "SELECT DISTINCT r.id, a.value ->> '$.filePath', a.value ->> '$.mimetype'
           FROM export_records r, json_each(r.payload, '$.attachments') a
          WHERE r.feed = 'keep' AND a.value ->> '$.filePath' IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM keep_attachments e
                             WHERE e.id = r.id || '#' || (a.value ->> '$.filePath')
                               AND e.blake3 IS NOT NULL)"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("list the Keep attachments with no bytes")?;
    if owed.is_empty() {
        return Ok(0);
    }
    let dir = scan.root.join(DIR);
    let mut acc = CasEdgeAccumulator::new();
    for (note, name, mime) in owed {
        let path = is_plain_file_name(&name)
            .then(|| on_disk(&dir, &name))
            .flatten();
        let Some(path) = path else {
            let why = format!("{} is not in the export", shape_name(&name));
            acc.add_skipped(&note, &name, Reason::NotFound, why);
            continue;
        };
        match std::fs::read(&path) {
            Ok(bytes) => acc.add_fetched(&note, &name, bytes, mime),
            Err(e) => acc.add_failed(&note, &name, format!("read {}: {e}", shape_name(&name))),
        }
    }
    let stored = acc.fetched_len();
    acc.flush(db.pool(), db.cas(), found.now(), |note, name, blake3| {
        KeepAttachmentRow {
            id: KeepAttachmentRow::pk_recipe(note, name),
            owner_id: note.to_string(),
            name: name.to_string(),
            blake3: blake3.map(str::to_string),
        }
    })
    .await?;
    Ok(stored)
}

/// Two notes made in one millisecond share a row, and only one is held.
async fn report_notes_made_at_once(db: &RawDb, found: &RunProblems) -> Result<()> {
    let files: Vec<(String,)> = sql!(
        "google_takeout.list_keep_files_without_a_note",
        "SELECT i.rel_path FROM ingested_files i
          WHERE i.scope = 'google_takeout/keep'
            AND NOT EXISTS (SELECT 1 FROM export_records r INDEXED BY export_records_by_file
                             WHERE r.file = i.rel_path)"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("list the Keep files no note is held from")?;
    if !files.is_empty() {
        let mut tx = db.pool().begin().await.context("begin keep_notes tx")?;
        for (file,) in &files {
            file_checkpoint::delete_file_stamp(&mut tx, held::SCOPE, file).await?;
        }
        tx.commit().await.context("commit keep_notes tx")?;
    }
    let lost: Vec<SkippedRecord> = files
        .into_iter()
        .map(|(file,)| SkippedRecord {
            entry: file,
            severity: Severity::Error,
            problem: Problem::record(
                Reason::Undeserializable,
                "a note made in the same millisecond as another, which is held instead",
            ),
        })
        .collect();
    found.skipped("keep_notes", lost);
    Ok(())
}

async fn drop_unnamed(db: &RawDb) -> Result<()> {
    let unnamed: Vec<(String, String)> = sql!(
        "google_takeout.list_keep_attachments_unnamed",
        "SELECT e.owner_id, e.name FROM keep_attachments e
          WHERE NOT EXISTS (SELECT 1 FROM export_records r, json_each(r.payload, '$.attachments') a
                             WHERE r.id = e.owner_id AND a.value ->> '$.filePath' = e.name)"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("list the Keep attachments no note names")?;
    if unnamed.is_empty() {
        return Ok(());
    }
    // By owner: a note that still names other files is owed them again.
    let owners: BTreeSet<String> = unnamed.into_iter().map(|(owner, _)| owner).collect();
    let owners: Vec<String> = owners.into_iter().collect();
    let mut tx = db
        .pool()
        .begin()
        .await
        .context("begin keep_attachments tx")?;
    prune::delete_owned_in_tx(
        &mut tx,
        KeepAttachmentRow::TABLE,
        KeepAttachmentRow::OWNED_BY,
        &owners,
    )
    .await?;
    tx.commit().await.context("commit keep_attachments tx")?;
    Ok(())
}
