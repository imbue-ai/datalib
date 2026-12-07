// The images a document's rows carry: a message's attached picture, a
// note's embedded one, each by the BLAKE3 its bytes are kept under in a
// blob store. Carried by the document, the way it carries its photos: a
// re-render replaces its own rows. In every render store and in the
// index; a source's `embed_images` reads it.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One image one of a document's rows carries.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RowImage {
    /// The row that carries it: a message, or the document's own row.
    pub row_uuid: String,
    /// The BLAKE3 its bytes are kept under.
    pub blake3: String,
    /// The step whose blob store keeps them: `<group>/<function>`.
    pub blob_step: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "row_images", primary_key = "document_uuid, row_uuid, blake3")]
pub struct RowImageRow {
    #[col(sql = "VARCHAR(96)")]
    pub document_uuid: String,
    #[col(sql = "VARCHAR(96)")]
    pub row_uuid: String,
    #[col(sql = "VARCHAR(64)")]
    pub blake3: String,
    #[col(sql = "VARCHAR(128)")]
    pub source_id: String,
    #[col(sql = "VARCHAR(256)")]
    pub blob_step: String,
}

impl RowImageRow {
    pub fn image(&self) -> RowImage {
        RowImage {
            row_uuid: self.row_uuid.clone(),
            blake3: self.blake3.clone(),
            blob_step: self.blob_step.clone(),
        }
    }
}
