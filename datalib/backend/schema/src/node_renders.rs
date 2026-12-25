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

/// How each document was made, and each node in no document: by which version
/// of Datalib's code, and what is kept of a document as a whole. A node
/// inside a document has no row here.
///
/// Nothing here is stamped per run: a re-render that produces the same node
/// writes the same row, and doltlite's content-addressed tables then carry no
/// diff for it, which is the whole of how "unchanged" is decided downstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "node_renders", primary_key = "uuid")]
pub struct RenderedNodeRow {
    /// The node, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub uuid: String,
    /// The version of the code that made it, `<Datalib's>.<the source's>`.
    /// NULL on a problem, and on a node an earlier version made that is not
    /// made again yet.
    #[col(sql = "TEXT")]
    pub renderer_version: Option<String>,
    /// What it was made from: the conversation, thread or page, by the key
    /// `render_inputs.render_unit_key` lists its raw rows under. NULL in a
    /// store that has an `organize_nodes` table, which says it there.
    ///
    /// A render unit that re-renders to fewer nodes drops the extras by it.
    /// NULL too on a uuid carried from an earlier build, and on a document
    /// its renderer named no render unit for, which only tests do.
    #[col(sql = "TEXT")]
    pub render_unit_key: Option<String>,
    /// A hash of all that a document says and of who and when: it changes
    /// when anything shown in the document does. `<how it was worked
    /// out>:<BLAKE3 in hex>`. NULL on a node in no document.
    ///
    /// What the search index compares to learn whether it holds this
    /// rendering (`datalib_etl_render::document_key`).
    #[col(sql = "TEXT")]
    pub text_hash_blake3: Option<String>,
    /// A document's front matter, the facts listed above its text, as JSON:
    /// its keys in order, each with its value. NULL on a node in no document.
    ///
    /// `datalib_etl_render::front_matter::Front`.
    #[col(sql = "TEXT")]
    pub front: Option<String>,
    /// The title drawn above a document that keeps its nodes' text apart, as
    /// a chat does. NULL on a document whose own text starts with its title,
    /// and on a node in no document.
    ///
    /// Its reader draws the heading, folds each run of tool steps and each
    /// version of the conversation the account left, and draws a message
    /// under the header of its author's message before it.
    #[col(sql = "TEXT")]
    pub heading: Option<String>,
    /// How far the account has read here, where the source keeps that: a
    /// `sections.order_key`, or the start of one. What comes after it is
    /// unread. NULL where the source does not say.
    ///
    /// Kept once, so reading a channel changes this row and none of its
    /// messages'.
    #[col(sql = "TEXT")]
    pub read_through: Option<String>,
}
