// How far a source's render has consumed its raw store. One row per
// render store, written in the same transaction as the last document of
// the run it describes, so it can never claim more than the store holds.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// How far this store has followed the source's raw store, the one its
/// download writes. One row.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "render_cursor", primary_key = "source_id")]
pub struct RenderCursorRow {
    /// The source, as in `datalib_nodes.source_id`.
    ///
    /// The store belongs to one source, so this is the one row; it is keyed
    /// so `dolt_diff` can read it.
    #[col(sql = "TEXT")]
    pub source_id: String,
    /// The commit of the raw store that this store was made from.
    ///
    /// The next run passes it as `from_ref` to the `dolt_diff` scan.
    #[col(sql = "TEXT")]
    pub raw_commit: String,
    /// The settings and code versions it was made with, as JSON. When they
    /// change, everything is made again.
    ///
    /// A run whose params differ keeps `raw_commit` for the diff.
    #[col(sql = "TEXT")]
    pub params: String,
    /// When this row was last written, in UTC.
    #[col(sql = "TEXT")]
    pub rendered_at_utc: String,
    /// The clock's offset from UTC when it was.
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
}
