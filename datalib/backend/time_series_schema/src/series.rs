// One row per time series, in a source's store and, copied, in the
// index. `time_series_id` names a time series anywhere, and its chunks in
// the source's store.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

use crate::{TimeKind, ValueType};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable)]
#[portable_table(table = "time_series", primary_key = "time_series_id")]
pub struct TimeSeriesRow {
    #[col(sql = "TEXT")]
    pub time_series_id: String,
    #[col(sql = "TEXT")]
    pub source_id: String,
    #[col(sql = "TEXT")]
    pub about_uuid: Option<String>,
    #[col(sql = "TEXT")]
    pub about_name: Option<String>,
    #[col(sql = "TEXT")]
    pub name: String,
    #[col(sql = "TEXT")]
    pub human_name: String,
    #[col(sql = "TEXT")]
    pub unit: String,
    #[col(sql = "TEXT", enum)]
    pub value_type: ValueType,
    #[col(sql = "TEXT", enum)]
    pub time_kind: TimeKind,
    #[col(sql = "INTEGER")]
    pub point_count: i64,
    #[col(sql = "INTEGER")]
    pub first_t: Option<i64>,
    #[col(sql = "INTEGER")]
    pub last_t: Option<i64>,
}
