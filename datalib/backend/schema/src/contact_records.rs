// The person or group a document is the card of, as its source describes
// them (`NormalizedContact`, in `datalib_contact_schema`), one row per
// card a render store holds: a re-render replaces its document's row, as
// it does the document's edges. The grid index keeps a table of the same
// name with a `record_id` of its own, which its handles name
// (`etl/render/src/grid_index/contact_records.rs`).

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// The person or group a document is the card of, as this source describes
/// them.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "contact_records", primary_key = "document_uuid")]
pub struct ContactRecordRow {
    /// The card's document, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// The source's own id for the person.
    ///
    /// `NormalizedContact::key`.
    #[col(sql = "TEXT")]
    pub contact_key: String,
    /// The source, as in `datalib_nodes.source_id`.
    #[col(sql = "TEXT")]
    pub source_id: String,
    /// The name the source prefers.
    #[col(sql = "TEXT")]
    pub name: Option<String>,
    /// All the source says of them, as JSON: names, handles, addresses,
    /// dates.
    ///
    /// The whole `NormalizedContact`, so the type can grow without a column
    /// per field. Its handles are in it; no table repeats them.
    #[col(sql = "TEXT")]
    pub contact_json: String,
}
