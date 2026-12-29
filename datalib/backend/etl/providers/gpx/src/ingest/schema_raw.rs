//! Raw-store schema for the `gpx` provider.

use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::Sqlite;

use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw as dr;
use datalib_etl_files::in_place::{self, InPlace};

/// The tables this source shares with every one indexed in place:
/// `gpx_paths` and those beside it.
pub struct GpxFiles;

impl InPlace for GpxFiles {
    const TABLES: in_place::Tables = datalib_etl_files::in_place_tables!("gpx");
    const CONTENT_TYPE: &'static str = "application/gpx+xml";
    const BYTES_AT_ONCE: u64 = 64 * 1024 * 1024;
    type Content = GpxFileRow;
}

/// One row per distinct file, by its bytes. `recording` is what names the
/// recording in it, which two files share where one is an edit of the other.
pub const GPX_FILES_DDL: &str = "CREATE TABLE IF NOT EXISTS gpx_files (
    blake3            TEXT PRIMARY KEY,
    recording         TEXT NOT NULL,
    size_bytes        INTEGER NOT NULL,
    name              TEXT NULL,
    creator           TEXT NULL,
    started_at        TEXT NULL,
    ended_at          TEXT NULL,
    track_point_count INTEGER NOT NULL,
    route_point_count INTEGER NOT NULL,
    waypoint_count    INTEGER NOT NULL
)";

const GPX_FILES_BY_RECORDING: &str =
    "CREATE INDEX IF NOT EXISTS idx_gpx_files_recording ON gpx_files(recording)";

pub fn full_ddl() -> Vec<String> {
    let mut out = vec![
        GPX_FILES_DDL.to_string(),
        GPX_FILES_BY_RECORDING.to_string(),
        dr::bookkeeping_ddl_for("gpx_files"),
    ];
    out.extend(in_place::ddl::<GpxFiles>());
    out
}

/// One row in [`GPX_FILES_DDL`].
#[derive(Debug, Clone)]
pub struct GpxFileRow {
    pub blake3: String,
    pub recording: String,
    pub size_bytes: i64,
    pub name: Option<String>,
    pub creator: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub track_point_count: i64,
    pub route_point_count: i64,
    pub waypoint_count: i64,
}

impl BulkUpsertable for GpxFileRow {
    const TABLE: &'static str = "gpx_files";
    const ID_COLUMN: &'static str = "blake3";
    const TYPED_COLUMNS: &'static [&'static str] = &[
        "recording",
        "size_bytes",
        "name",
        "creator",
        "started_at",
        "ended_at",
        "track_point_count",
        "route_point_count",
        "waypoint_count",
    ];
    const PAYLOAD_COLUMN: Option<&'static str> = None;

    fn id(&self) -> &str {
        &self.blake3
    }

    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.blake3)
            .bind(&self.recording)
            .bind(self.size_bytes)
            .bind(&self.name)
            .bind(&self.creator)
            .bind(&self.started_at)
            .bind(&self.ended_at)
            .bind(self.track_point_count)
            .bind(self.route_point_count)
            .bind(self.waypoint_count)
    }
}
