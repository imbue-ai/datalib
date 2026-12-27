// The images a document's rows carry: a message's attached picture, a
// note's embedded one, an email's image part, each by the BLAKE3 of its
// bytes, in a blob store or in a message one keeps. Carried by the document, the way it carries its photos: a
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
    /// Where the bytes are a part of a message that store keeps, not a
    /// row of their own: an email's attachment or inline image.
    pub part_of: Option<PartOf>,
}

/// The message an image is a part of: the key `(edge, message)` the blob
/// store keeps it under (`datalib_blob_store::get_ref`). The image's
/// BLAKE3 is that of the part's decoded bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PartOf {
    pub edge: String,
    pub message: String,
}

/// An image a node carries: a message's attached picture, one in a note or an
/// email.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "row_images", primary_key = "document_uuid, row_uuid, blake3")]
pub struct RowImageRow {
    /// The document the node is in.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// The node that carries it: a message, or the document itself.
    #[col(sql = "TEXT")]
    pub row_uuid: String,
    /// The BLAKE3 hash of the image's bytes, in hex, which the blob store
    /// keeps them under.
    #[col(sql = "TEXT")]
    pub blake3: String,
    /// The source, as in `datalib_nodes.source_id`.
    #[col(sql = "TEXT")]
    pub source_id: String,
    /// The step whose blob store has the bytes, as its folder in the
    /// library: `discord/ingest`.
    #[col(sql = "TEXT")]
    pub blob_step: String,
    /// Where the image is a part of a stored email rather than a file of
    /// its own: that email's row in the blob store's `refs` table, by its
    /// `edge`. NULL otherwise.
    #[col(sql = "TEXT")]
    pub message_edge: Option<String>,
    /// With `message_edge`, that row's `ref`.
    #[col(sql = "TEXT")]
    pub message_ref: Option<String>,
}

impl RowImageRow {
    pub fn image(&self) -> RowImage {
        RowImage {
            row_uuid: self.row_uuid.clone(),
            blake3: self.blake3.clone(),
            blob_step: self.blob_step.clone(),
            part_of: match (&self.message_edge, &self.message_ref) {
                (Some(edge), Some(message)) => Some(PartOf {
                    edge: edge.clone(),
                    message: message.clone(),
                }),
                _ => None,
            },
        }
    }
}
