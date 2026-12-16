//! The nodes Datalib composes inside a document so that every piece of
//! it is one node's body: its opening, what it shows above its first
//! part (a title, a breadcrumb, the text before the first heading), and
//! a named part, such as a group's heading over the records under it.
//! Each takes its id from the source's own recipe.

use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};

use crate::kinds::{OPENING, PART};

/// Sorts before any sibling whose key is a number or a stamp.
pub const OPENING_SORT_KEY: &str = "0";

/// The opening of the document `in_document` stands for.
pub fn opening(id: Identity, source_id: &str, in_document: &Lineage) -> DataNodeRow {
    composed(id, source_id, OPENING, "Opening", OPENING_SORT_KEY).under(in_document)
}

/// A part called `name`, sorted among its siblings by `sort_key`.
pub fn named(
    id: Identity,
    source_id: &str,
    at: &Lineage,
    name: &str,
    sort_key: &str,
) -> DataNodeRow {
    composed(id, source_id, PART, name, sort_key).under(at)
}

fn composed(
    id: Identity,
    source_id: &str,
    kind: datalib_schema::kinds::Kind,
    name: &str,
    sort_key: &str,
) -> DataNodeRow {
    DataNodeRow::new(&id.uuid, source_id, kind)
        .named(Some(name.to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .sort_key(sort_key.to_string())
}
