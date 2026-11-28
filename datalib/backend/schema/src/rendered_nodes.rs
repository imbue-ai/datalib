// The data nodes a render emitted on their own rather than inside a
// document: a folder, a label, an account, a channel. Each owns itself
// as a document owns its rows: its one `data_nodes` row is filed under
// its own uuid, and a render unit that stops emitting it removes it, as a
// thread deleted upstream goes. A document is a data node too, with its
// owner facts in `markdowns`; these are the ones that are no document.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// What a render unit's sweep and the index ask a node by, as they ask a
/// document by `markdowns_by_render_unit`.
pub const BY_RENDER_UNIT_INDEX: &str = "CREATE INDEX IF NOT EXISTS rendered_nodes_by_render_unit \
     ON rendered_nodes (render_unit_key)";

/// One data node that owns itself, and what a document's `markdowns` row
/// says of its document: which source and render unit made it, under which
/// version, and the provider and label its grid row is written with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "rendered_nodes", primary_key = "uuid")]
pub struct RenderedNodeRow {
    /// The node's uuid, which its `data_nodes` row is filed under as its
    /// `markdown_uuid`.
    #[col(sql = "VARCHAR(96)")]
    pub uuid: String,
    #[col(sql = "VARCHAR(64)")]
    pub source_id: String,
    /// As `grid_rows.provider`.
    #[col(sql = "VARCHAR(32)")]
    pub provider: String,
    /// As `grid_rows.source_label`.
    #[col(sql = "VARCHAR(128)")]
    pub source_label: String,
    /// As `markdowns.renderer_version`: `"<index>.<render>"`.
    #[col(sql = "VARCHAR(32)")]
    pub renderer_version: String,
    #[col(sql = "VARCHAR(256)")]
    pub render_unit_key: String,
}
