//! A document's opening: what it shows above its first part (a title,
//! a breadcrumb, the text before the first heading), held by a node of
//! its own under the document, so every piece of a document is one
//! node's body.

use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};

use crate::kinds::OPENING;

/// Sorts before any sibling whose key is a number or a stamp.
pub const SORT_KEY: &str = "0";

/// The opening node of the document `in_document` stands for. `id` is
/// minted by the source's `opening` recipe.
pub fn node(id: Identity, source_id: &str, in_document: &Lineage) -> DataNodeRow {
    DataNodeRow::new(&id.uuid, source_id, OPENING)
        .named(Some("Opening".to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .sort_key(SORT_KEY.to_string())
        .under(in_document)
}
