// The documents a render kept although it could not render them again: each
// is what an earlier run made, under that run's renderer version, until a
// render makes it again or removes it. Held by the render store alone.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// Documents left as an earlier run made them, because making them again
/// failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "kept_documents", primary_key = "document_uuid")]
pub struct KeptDocumentRow {
    /// The document, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
}
