// Photos and videos as sources describe them (`NormalizedPhoto`, in
// `datalib_photo_schema`), carried by the document that is the photo, the
// way a document carries its contacts: a re-render replaces its own rows.
// In every render store and in the index; the photos applet reads it.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// A photo or video, as this source describes it.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "source_photos", primary_key = "document_uuid, photo_uuid")]
pub struct SourcePhotoRow {
    /// The document that holds it, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// The photo's own node.
    ///
    /// `NormalizedPhoto::uuid`.
    #[col(sql = "TEXT")]
    pub photo_uuid: String,
    /// The source, as in `datalib_nodes.source_id`.
    #[col(sql = "TEXT")]
    pub source_id: String,
    /// All the source says of it, as JSON: its files, size, camera, place and
    /// time.
    ///
    /// The whole `NormalizedPhoto`, so the type can grow without a column per
    /// field.
    #[col(sql = "TEXT")]
    pub photo_json: String,
}
