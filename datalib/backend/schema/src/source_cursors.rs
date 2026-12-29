// How far the unified grid and search index has consumed each source's render store.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One source's index cursor.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable)]
#[portable_table(table = "source_cursors", primary_key = "source_id")]
pub struct SourceCursorRow {
    /// The source's id — its group, the same value its rows'
    /// `datalib_nodes.source_id` carries.
    #[col(sql = "TEXT")]
    pub source_id: String,
    /// The render store's `dolt_log()` HEAD at the moment the index
    /// finished consuming it. The next run passes this as `from_ref`.
    #[col(sql = "TEXT")]
    pub store_commit: String,
    /// That commit's tree (`dolt_hashof_db`). When the step's `--compact`
    /// has squashed the render store's history into one commit, so
    /// `store_commit` no longer exists, the next run diffs from the
    /// commit that holds this tree, and the document viewer reads there.
    #[col(sql = "TEXT")]
    pub store_tree: Option<String>,
    /// When this cursor was last advanced, in UTC.
    #[col(sql = "TEXT")]
    pub indexed_at_utc: String,
    /// The offset the index step's clock was in when it stamped
    /// `indexed_at_utc`.
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
}
