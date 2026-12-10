// A metric series over time in one run of an older build: appended when a
// value changed, at most every few seconds per series, plus the final
// value. This build writes `invocation_metric_samples` instead.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, PortableTable)]
#[portable_table(
    table = "metric_samples",
    primary_key = "run_id, step, name, labels, ts_utc"
)]
pub struct MetricSampleRow {
    #[col(sql = "TEXT")]
    pub run_id: String,
    #[col(sql = "TEXT")]
    pub step: String,
    #[col(sql = "TEXT")]
    pub name: String,
    #[col(sql = "TEXT")]
    pub labels: String,
    /// UTC.
    #[col(sql = "TEXT")]
    pub ts_utc: String,
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
    #[col(sql = "INTEGER")]
    pub value: i64,
}
