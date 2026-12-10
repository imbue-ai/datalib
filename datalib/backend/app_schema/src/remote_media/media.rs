// One URL the server's retired proxy fetched: the bytes are at
// `system/remote_media/<sha256>`, and this row is what they are.
// Nothing writes it; a download reads it (`Kept`).

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PortableTable)]
#[portable_table(table = "remote_media", primary_key = "url")]
pub struct RemoteMediaRow {
    #[col(sql = "TEXT")]
    pub url: String,
    #[col(sql = "TEXT")]
    pub sha256: String,
    /// `type/subtype` as the host sent it, lowercased, no parameters.
    #[col(sql = "TEXT")]
    pub content_type: String,
    #[col(sql = "INTEGER")]
    pub byte_size: i64,
    #[col(sql = "TEXT")]
    pub fetched_at_utc: String,
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
}
