// One decision to load remote media. `(scope, key)` is unique: asking
// twice is one row.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PortableTable)]
#[portable_table(table = "remote_media_allow", primary_key = "allow_uuid")]
pub struct RemoteMediaAllowRow {
    #[col(sql = "TEXT")]
    pub allow_uuid: String,
    /// An [`super::AllowScope`] spelling, bound as text.
    #[col(sql = "TEXT")]
    pub scope: String,
    #[col(sql = "TEXT")]
    pub key: String,
    #[col(sql = "TEXT")]
    pub created_at_utc: String,
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
}
