// How much text each rendered document holds, in bytes: what a reader of
// the render store sums to say how much work is ahead of it before it
// reads a document. Kept apart from `documents`, whose every row a
// reader diffs to learn what changed: the render store's ladder filled
// this table in stores rendered before it, and a column on `documents`
// would have made every document look changed. Held by the render store
// alone.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One document's size: its sections' text end to end, in UTF-8 bytes. A
/// document with no sections has no row, and holds no text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "document_sizes", primary_key = "markdown_uuid")]
pub struct DocumentSizeRow {
    #[col(sql = "VARCHAR(96)")]
    pub markdown_uuid: String,
    #[col(sql = "BIGINT")]
    pub text_bytes: i64,
}
