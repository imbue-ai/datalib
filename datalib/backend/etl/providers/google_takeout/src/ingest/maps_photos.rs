//! `Maps/Photos and videos/*.json` + matching media file walker.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{CasEdgeRow as _, CasInsert};
use datalib_etl::bulk::{bulk_upsert_entity_in_tx, bulk_upsert_in_tx};
use datalib_etl::doltlite_raw::{record_object_error, record_object_skipped};
use datalib_etl::download_problems::SkippedRecord;
use datalib_etl::progress::Progress;
use datalib_etl::prune;
use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::export_files::is_regular_file;
use datalib_etl_files::file_changes_scan;
use datalib_etl_files::file_checkpoint;
use datalib_problems::{Problem, Reason, Severity};
use serde_json::Value;

use super::db::RawDb;
use super::held;
use super::schema_raw::{MapsPhotoFileRow, MapsPhotoRow};
use datalib_etl::bulk::BulkUpsertable as _;
use datalib_etl::doltlite_raw::WirePayload;

pub(crate) const DIR_REL: &str = "Maps/Photos and videos";
const SCOPE: &str = "google_takeout/maps_photos";
const TABLE: &str = "maps_photos";

/// One pending CAS write: `(row id, bytes, content_type)`. The
/// per-photo `ingest_one` produces zero or one of these; the
/// outer walker collects them into a `Vec` and hands borrows of
/// each tuple to [`CasInsert`] for the batched `put_many`, whose keys
/// become the rows' `blake3`.
type PendingCas = (String, Vec<u8>, Option<String>);

#[derive(Debug, Default, Clone)]
pub struct MapsPhotosSummary {
    pub rows: usize,
    pub blobs: usize,
    /// Photos whose sidecar is gone.
    pub removed: usize,
    pub files_removed: usize,
}

/// A photo whose sidecar read but whose media did not: the row lands
/// without bytes and the record carries why.
enum MediaProblem {
    NotFound(String),
    Unreadable(String),
}

struct Photo {
    row: MapsPhotoRow,
    cas: Option<PendingCas>,
    media_problem: Option<MediaProblem>,
}

pub async fn ingest(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    progress: &Progress,
    found: &RunProblems,
) -> Result<MapsPhotosSummary> {
    let prev = file_checkpoint::load_cursor(db.pool(), SCOPE).await?;
    let changes = scan.changes_since(&prev, is_sidecar);

    let mut complete: Vec<MapsPhotoRow> = Vec::new();
    let mut without_media: Vec<(MapsPhotoRow, MediaProblem)> = Vec::new();
    let mut cas_inserts_owned: Vec<PendingCas> = Vec::new();
    // Each sidecar finished with, and whether its row holds all of it.
    let mut done: Vec<(file_changes_scan::ScannedFile, bool)> = Vec::new();
    let mut skipped: Vec<SkippedRecord> = Vec::new();
    for &f in changes.to_read() {
        let file = match changes.read_if_changed(f).await {
            Ok(Some(file)) => Ok(file),
            Ok(None) => continue,
            Err(e) => Err(e),
        };
        let photo = file.and_then(|file| {
            let photo = ingest_one(&f.path, &file.bytes)?;
            let rows = photo.as_ref().map(|p| std::slice::from_ref(&p.row));
            let held = held::by_rows(&f.rel, &file.bytes, rows.unwrap_or_default());
            Ok((file.file, held, photo))
        });
        match photo {
            Ok((file, held, Some(photo))) => {
                if let Some(c) = photo.cas {
                    cas_inserts_owned.push(c);
                }
                // A sidecar whose media did not read stays unstamped, so the
                // next run looks for the media again.
                match photo.media_problem {
                    None => {
                        complete.push(photo.row);
                        done.push((file, held));
                    }
                    Some(problem) => without_media.push((photo.row, problem)),
                }
            }
            Ok((file, held, None)) => done.push((file, held)),
            // Not stamped, so it is read again next run, and its row is
            // re-reported until it reads.
            Err(e) => skipped.push(SkippedRecord {
                entry: f.rel.clone(),
                severity: Severity::Error,
                problem: Problem::record(
                    Reason::FetchFailed,
                    &format!("{}: {}", super::shape::shape_rel(&f.rel), e.root_cause()),
                ),
            }),
        }
    }

    let row_count = complete.len() + without_media.len();
    let blob_count = cas_inserts_owned.len();
    progress.set_message(&format!(
        "maps_photos: {row_count} rows, {blob_count} blobs"
    ));

    let cas: Vec<CasInsert<'_, &str>> = cas_inserts_owned
        .iter()
        .map(|(id, bytes, ct)| CasInsert {
            id: id.as_str(),
            bytes: bytes.as_slice(),
            content_type: ct.as_deref(),
        })
        .collect();
    let stored = db.cas().put_many(cas).await?;
    // Each complete photo's media, under the key the CAS gave its bytes.
    let files: Vec<MapsPhotoFileRow> = complete
        .iter()
        .map(|row| {
            let id = row.id_and_payload.id.as_str();
            MapsPhotoFileRow::new(id, stored.get(id).map(String::as_str))
        })
        .collect();
    let now = found.now();
    let mut tx = db.pool().begin().await.context("begin maps_photos tx")?;
    bulk_upsert_in_tx(&mut tx, &complete, now).await?;
    bulk_upsert_in_tx(&mut tx, &files, now).await?;
    // Without the bookkeeping a complete row gets: the attempt below is
    // its stamp, and it keeps when the problem was first seen.
    let rows: Vec<MapsPhotoRow> = without_media.iter().map(|(r, _)| r.clone()).collect();
    bulk_upsert_entity_in_tx(&mut tx, &rows).await?;
    for (row, problem) in &without_media {
        let id = &row.id_and_payload.id;
        match problem {
            MediaProblem::NotFound(detail) => {
                record_object_skipped(&mut tx, TABLE, id, Reason::NotFound, detail, now).await?
            }
            MediaProblem::Unreadable(detail) => {
                record_object_error(&mut tx, TABLE, id, detail, now).await?
            }
        }
    }
    for (f, held) in &done {
        file_checkpoint::record_file(&mut tx, SCOPE, f, now).await?;
        held::record(&mut tx, f, *held, now).await?;
    }
    tx.commit().await.context("commit maps_photos tx")?;
    found.skipped("maps_photos", skipped);

    // A photo row is keyed by its sidecar's stem, so a row whose stem no
    // sidecar here carries is gone — read as "not exported" when the
    // folder is missing, and as nothing when the walk could not see it all.
    let removed = if scan.any_under(DIR_REL) && changes.walk_errors == 0 {
        // A sidecar there and unread is there.
        let present: HashSet<String> = scan
            .files
            .iter()
            .map(|f| f.rel.as_str())
            .chain(scan.present_unread.iter().map(String::as_str))
            .filter(|rel| is_sidecar(rel))
            .filter_map(stem)
            .map(str::to_string)
            .collect();
        let gone = prune::prune_scope(db.pool(), TABLE, prune::Scope::All, &present).await?;
        prune::delete_owned(
            db.pool(),
            MapsPhotoFileRow::TABLE,
            MapsPhotoFileRow::OWNED_BY,
            &gone,
        )
        .await?;
        gone.len()
    } else {
        0
    };
    let gone = changes.gone();
    file_checkpoint::delete_file_stamps(db.pool(), SCOPE, &gone).await?;
    Ok(MapsPhotosSummary {
        rows: row_count,
        blobs: blob_count,
        removed,
        files_removed: gone.len(),
    })
}

fn is_sidecar(rel: &str) -> bool {
    file_changes_scan::is_under(rel, DIR_REL) && rel.ends_with(".json")
}

fn stem(rel: &str) -> Option<&str> {
    Path::new(rel).file_stem()?.to_str()
}

fn ingest_one(json_path: &Path, bytes: &[u8]) -> Result<Option<Photo>> {
    let payload: Value =
        serde_json::from_slice(bytes).with_context(|| format!("parse {}", json_path.display()))?;
    let stem = json_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if stem.is_empty() {
        return Ok(None);
    }
    let occurred_at = payload
        .get("creationTime")
        .and_then(|v| v.get("timestamp"))
        .and_then(|v| v.as_str())
        .map(unix_seconds_as_rfc9557);
    let (cas, media_problem) = match media_beside(json_path) {
        None => (
            None,
            Some(MediaProblem::NotFound(format!(
                "{} is not in the export beside its sidecar",
                super::shape::shape_name(&stem)
            ))),
        ),
        Some(media_path) => match std::fs::read(&media_path) {
            Ok(bytes) => {
                let ct = content_type_for(&media_path);
                (Some((stem.clone(), bytes, ct)), None)
            }
            Err(e) => (
                None,
                Some(MediaProblem::Unreadable(format!(
                    "read {}: {e}",
                    super::shape::shape_rel(&format!("{}/{stem}", super::maps_photos::DIR_REL))
                ))),
            ),
        },
    };
    let payload_str = serde_json::to_string(&payload).context("serialize photo payload")?;
    Ok(Some(Photo {
        row: MapsPhotoRow {
            id_and_payload: WirePayload {
                id: stem,
                payload: payload_str,
            },
            occurred_at,
        },
        cas,
        media_problem,
    }))
}

/// Google names a sidecar after its media, extension and all:
/// `2026-06-04-tenfwd.jpg.json` describes `2026-06-04-tenfwd.jpg`.
fn media_beside(json_path: &Path) -> Option<PathBuf> {
    let media = json_path.with_extension("");
    is_regular_file(&media).then_some(media)
}

fn content_type_for(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let ct = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "heic" => "image/heic",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => return None,
    };
    Some(ct.to_string())
}

/// The export's `creationTime.timestamp`, Unix seconds written as text,
/// as the RFC 9557 time every other `occurred_at` holds: `Z`, since a Unix
/// stamp names no clock. Text that is not a whole number of seconds is
/// kept as written, and the render reports it.
pub fn unix_seconds_as_rfc9557(written: &str) -> String {
    written
        .parse::<i64>()
        .ok()
        .and_then(|secs| secs.checked_mul(1000))
        .and_then(datalib_time::IsoOffsetTimestamp::from_unix_millis)
        .map_or_else(|| written.to_string(), |t| t.to_rfc9557_secs())
}

#[cfg(test)]
mod tests {
    use super::unix_seconds_as_rfc9557;

    /// A Maps photo's time is stored as RFC 9557 like every other
    /// `occurred_at`, and the rung's SQL writes the same text.
    #[test]
    fn a_unix_time_is_written_as_rfc9557_with_no_clock() {
        assert_eq!(
            unix_seconds_as_rfc9557("1693526400"),
            "2023-09-01T00:00:00Z"
        );
        assert_eq!(unix_seconds_as_rfc9557("soon"), "soon");
    }
}
