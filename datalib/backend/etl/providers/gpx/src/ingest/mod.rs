//! The `gpx` download side: walk a folder, and record what names each GPX
//! file in it.

pub mod schema_raw;

use std::path::Path;

use anyhow::{Context, Result};

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl::run_problems;
use datalib_etl::stop::StopFlag;
use datalib_etl_files::in_place::{self, Folder, Summary};
use datalib_gpx::Fix;

use schema_raw::{full_ddl, GpxFileRow, GpxFiles};

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl());

/// Scan `folder` into `db`. `now` is the run's.
pub async fn fetch(db: &RawDb, folder: &Folder, now: &str) -> Result<Summary> {
    // The scan has no stop to honour, so it always covers the whole tree.
    let never_stops = StopFlag::new();
    let now =
        datalib_time::parse_strict(now).with_context(|| format!("parse the run's now {now:?}"))?;
    run_problems::collecting(db.pool(), &never_stops, &now, |found| async move {
        in_place::scan::<GpxFiles>(db, folder, &found, is_gpx, |_, bytes| describe(bytes)).await
    })
    .await
}

fn is_gpx(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gpx"))
}

fn describe(bytes: &[u8]) -> Result<GpxFileRow> {
    let gpx = datalib_gpx::parse(bytes)?;
    let blake3 = blake3_hex(bytes);
    let stamp = |fix: &Fix| fix.at.as_ref().map(|at| at.to_rfc3339());
    Ok(GpxFileRow {
        recording: gpx.key().unwrap_or_else(|| format!("no points {blake3}")),
        size_bytes: bytes.len() as i64,
        name: gpx.name.clone(),
        creator: gpx.creator.clone(),
        started_at: gpx.ends().and_then(|(first, _)| stamp(first)),
        ended_at: gpx.ends().and_then(|(_, last)| stamp(last)),
        track_point_count: gpx.track_points().count() as i64,
        route_point_count: gpx.route_points().count() as i64,
        waypoint_count: gpx.waypoints.len() as i64,
        blake3,
    })
}
