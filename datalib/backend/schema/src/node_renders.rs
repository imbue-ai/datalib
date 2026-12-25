// What only the render knows of each node it emitted, a document or a node
// in no document (a folder, a label, a channel): which render unit made it,
// under which version, and for a document the hash of its text, its
// front matter and the heading its reader draws. What the grid shows of a
// node is its `datalib_nodes` row, and that row's `is_document` says
// whether it is a document. A render unit that stops emitting a node
// removes it, as a thread deleted upstream goes. Held by the render store
// alone.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// What a render unit's sweep and the index ask a node by.
pub const BY_RENDER_UNIT_INDEX: &str = "CREATE INDEX IF NOT EXISTS node_renders_by_render_unit \
     ON node_renders (render_unit_key)";

/// One node a render emitted. Nothing here is stamped per run: a re-render
/// that produces the same node writes the same row, and doltlite's
/// content-addressed tables then carry no diff for it, which is the whole
/// of how "unchanged" is decided downstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "node_renders", primary_key = "uuid")]
pub struct RenderedNodeRow {
    /// The node's uuid, and its `datalib_nodes` row's.
    #[col(sql = "TEXT")]
    pub uuid: String,
    /// `"<index>.<render>"`. NULL on a uuid an earlier build's table named,
    /// carried so the next render's sweep finds it, until that render
    /// writes the node again.
    #[col(sql = "TEXT")]
    pub renderer_version: Option<String>,
    /// The render unit that emitted it — a conversation, a thread, a page —
    /// so a render unit that re-renders to fewer nodes can drop the extras.
    /// From a source organized node by node (`etl/organize`), the document's
    /// own uuid: which function made which node is that crate's to keep.
    /// NULL on a carried uuid, and on a document its renderer named no
    /// render unit for, which only tests do.
    #[col(sql = "TEXT")]
    pub render_unit_key: Option<String>,
    /// What a document says, as blake3 hex: what the search index compares
    /// to learn whether it holds this rendering. Of its sections end to
    /// end, or from a source organized node by node, of each node's own
    /// hash in any order, so one node's change needs no other node.
    /// NULL on a node in no document, and from a renderer that declares no
    /// sections.
    #[col(sql = "TEXT")]
    pub text_hash_blake3: Option<String>,
    /// A document's front matter as its renderer handed it, as JSON: its
    /// keys in order, each with its value
    /// (`datalib_etl_render::front_matter::Front`). NULL on a node in no
    /// document.
    #[col(sql = "TEXT")]
    pub front: Option<String>,
    /// The `<h1>` of a document whose renderer draws no heading itself
    /// and leaves its layout to whatever reads it: a chat's. Its reader
    /// draws the heading, folds each run of tool steps and each version
    /// of the conversation the account left, and draws a message under
    /// the header of its author's message before it. NULL on a document
    /// that draws its own heading, and on a node in no document.
    #[col(sql = "TEXT")]
    pub heading: Option<String>,
}
