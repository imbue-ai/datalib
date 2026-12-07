// The data nodes a render emitted on their own rather than inside a
// document: a folder, a label, an account, a channel. Each owns itself
// as a document owns its rows: its one `data_nodes` row is filed under
// its own uuid, and a render unit that stops emitting it removes it, as a
// thread deleted upstream goes. A document is a data node too, with its
// owner facts in `documents`; these are the ones that are no document.
// Held by the render store alone: the grid index writes such a node's
// grid row when it applies the node, and keeps nothing else of it.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// What a render unit's sweep and the index ask a node by, as they ask a
/// document by `documents_by_render_unit`.
pub const BY_RENDER_UNIT_INDEX: &str = "CREATE INDEX IF NOT EXISTS node_renders_by_render_unit \
     ON node_renders (render_unit_key)";

/// One data node that owns itself, and what a document's `documents` row
/// says of its document: which source and render unit made it, under which
/// version; and the provider, label and, on a diff group's container,
/// `diff_status` its grid row is written with, which a document takes from
/// its own row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "node_renders", primary_key = "uuid")]
pub struct RenderedNodeRow {
    /// The node's uuid, which its `data_nodes` row is filed under as its
    /// `owner_uuid`.
    #[col(sql = "VARCHAR(96)")]
    pub uuid: String,
    #[col(sql = "VARCHAR(64)")]
    pub source_id: String,
    /// As `datalib_nodes.provider`.
    #[col(sql = "VARCHAR(32)")]
    pub provider: String,
    /// As `datalib_nodes.source_label`.
    #[col(sql = "VARCHAR(128)")]
    pub source_label: String,
    /// As `documents.renderer_version`: `"<index>.<render>"`.
    #[col(sql = "VARCHAR(32)")]
    pub renderer_version: String,
    #[col(sql = "VARCHAR(256)")]
    pub render_unit_key: String,
    /// As `datalib_nodes.diff_status`, for what lies under the node: a diff
    /// group's container says how the documents below it differ. NULL on
    /// every real source's node.
    #[col(sql = "VARCHAR(16)")]
    pub diff_status: Option<String>,
}
