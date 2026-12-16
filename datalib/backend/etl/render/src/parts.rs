//! The nodes Datalib composes inside a document so that every piece of
//! it is one node's body: a named part, such as a group's heading over
//! the records under it. What a document shows above its first part is
//! the document's own body. Each takes its id from the source's own
//! recipe.

use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};

use crate::kinds::PART;

/// A part called `name`, sorted among its siblings by `sort_key`.
pub fn named(
    id: Identity,
    source_id: &str,
    at: &Lineage,
    name: &str,
    sort_key: &str,
) -> DataNodeRow {
    DataNodeRow::new(&id.uuid, source_id, PART)
        .named(Some(name.to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .sort_key(sort_key.to_string())
        .under(at)
}
