// The current value of every metric series a step reported in one
// invocation. A value the runner keeps for a step between its invocations
// (a consumer's `queued{from=…}`) is filed under the step's latest one.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, PortableTable)]
#[portable_table(
    table = "invocation_metrics",
    primary_key = "invocation_id, step, name, labels"
)]
pub struct InvocationMetricRow {
    #[col(sql = "TEXT")]
    pub invocation_id: String,
    #[col(sql = "TEXT")]
    pub step: String,
    #[col(sql = "TEXT")]
    pub name: String,
    /// As `metrics.labels`: `k=v` pairs joined with `,` in key order.
    #[col(sql = "TEXT")]
    pub labels: String,
    #[col(sql = "INTEGER")]
    pub value: i64,
    /// UTC.
    #[col(sql = "TEXT")]
    pub updated_at_utc: String,
    #[col(sql = "TEXT")]
    pub tz_offset: Option<String>,
}
