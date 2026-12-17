// What a document is filed under besides the node that holds it: an email thread under each of its labels, a
// photo under its keywords. A folder is never filed: it lives in one
// place, and so does what it holds.
// Carried by the document that names it. A person's
// filings are the Annotations store's (`annotations/README.md`), read live.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// A document, filed under a node that does not hold it:
/// an email thread under each of its labels, a photo under a keyword. The
/// rows under it are those whose `document_uuid` it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(
    table = "node_filings",
    primary_key = "document_uuid, node_uuid, under_uuid"
)]
pub struct FilingRow {
    /// The document that carries this row, and goes with it.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    #[col(sql = "TEXT")]
    pub node_uuid: String,
    #[col(sql = "TEXT")]
    pub under_uuid: String,
}

impl FilingRow {
    pub fn new(
        document_uuid: impl Into<String>,
        node_uuid: impl Into<String>,
        under_uuid: impl Into<String>,
    ) -> Self {
        FilingRow {
            document_uuid: document_uuid.into(),
            node_uuid: node_uuid.into(),
            under_uuid: under_uuid.into(),
        }
    }
}
