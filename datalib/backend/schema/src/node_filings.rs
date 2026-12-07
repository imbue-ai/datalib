// What a document or a container read together is filed under besides the
// container that holds it: an email thread under each of its labels, a
// photo under its keywords. A place is never filed: it lives in one place.
// Carried by the document that names it, like `data_nodes`. A person's
// filings are the Annotations store's (`annotations/README.md`), read live.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// What is read together, filed under a container that does not hold it:
/// an email thread under each of its labels, a photo under a keyword. The
/// rows under it are those whose `document_uuid` it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(
    table = "node_filings",
    primary_key = "owner_uuid, node_uuid, under_uuid"
)]
pub struct FilingRow {
    /// The data node that owns this row, as on `data_nodes`.
    #[col(sql = "VARCHAR(96)")]
    pub owner_uuid: String,
    #[col(sql = "VARCHAR(96)")]
    pub node_uuid: String,
    #[col(sql = "VARCHAR(96)")]
    pub under_uuid: String,
}

impl FilingRow {
    pub fn new(
        owner_uuid: impl Into<String>,
        node_uuid: impl Into<String>,
        under_uuid: impl Into<String>,
    ) -> Self {
        FilingRow {
            owner_uuid: owner_uuid.into(),
            node_uuid: node_uuid.into(),
            under_uuid: under_uuid.into(),
        }
    }
}
