// Free-space timeseries: how much the data root's disk had left, sampled
// over time. Lives in the disk-stats store beside `disk_usage`.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One look at the volume the data root lives on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable)]
#[portable_table(table = "disk_free", primary_key = "measured_at_utc")]
pub struct DiskFreeRow {
    #[col(sql = "TEXT")]
    pub measured_at_utc: String,
    /// The server's offset when it stamped `measured_at_utc`.
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
    /// What an unprivileged process could still write (`statvfs`'s
    /// `f_bavail`).
    #[col(sql = "INTEGER")]
    pub available_bytes: i64,
    #[col(sql = "INTEGER")]
    pub total_bytes: i64,
}
