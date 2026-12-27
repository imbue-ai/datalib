// Where a track went and when, as cells of the globe and stretches of
// time, carried by the document that is the track, the way it carries its
// photos. In every render store and in the index, where a search by place
// or time reads it (docs/dev/datalib_nodes.md §"Where a track went").

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// The longest stretch of time one row may cover, so that a search for a
/// time knows how far back a row that reaches it can start.
pub const LONGEST_BUCKET_MS: i64 = 24 * 60 * 60 * 1000;

/// The [`TrackCell::bucket_ms`] of points that say no time. No stretch
/// starts there: each starts at a whole minute.
pub const UNDATED: i64 = -1;

/// The points of one track in one cell in one stretch of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TrackCell {
    pub cell: i64,
    pub bucket_ms: i64,
    /// `None` just when `bucket_ms` is [`UNDATED`].
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    pub point_count: i64,
}

/// Where a track was during one stretch of time: its points in one H3 cell,
/// as one row.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "track_cells", primary_key = "document_uuid, cell, bucket_ms")]
pub struct TrackCellRow {
    /// The track's document, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// The H3 cell, at the resolution the source's config names.
    /// `printf('%x', cell)` is the cell as H3 tools write it.
    #[col(sql = "INTEGER")]
    pub cell: i64,
    /// When the stretch of time starts, in milliseconds since 1970 in UTC.
    /// -1 for points that say no time.
    #[col(sql = "INTEGER")]
    pub bucket_ms: i64,
    /// The time of the first point there in that stretch, in milliseconds
    /// since 1970 in UTC: `datetime(first_ms / 1000, 'unixepoch')`. NULL for
    /// points that say no time.
    #[col(sql = "INTEGER")]
    pub first_ms: Option<i64>,
    /// The time of the last one.
    #[col(sql = "INTEGER")]
    pub last_ms: Option<i64>,
    /// How many points there are.
    #[col(sql = "INTEGER")]
    pub point_count: i64,
}

impl TrackCellRow {
    pub fn track_cell(&self) -> TrackCell {
        TrackCell {
            cell: self.cell,
            bucket_ms: self.bucket_ms,
            first_ms: self.first_ms,
            last_ms: self.last_ms,
            point_count: self.point_count,
        }
    }
}
