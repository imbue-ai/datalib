//! What Garmin's raw store holds that is read here, and each row of it as
//! what it says.

use anyhow::Result;
use datalib_etl_organize::{json, text, worked_out, Row, Table};
use serde_json::Value;

/// By what it is of: [`PROFILE`] is who the account is.
pub static ACCOUNT: Table = Table {
    name: "garmin_account",
    key: "id",
    columns: &[json("payload")],
};
pub const PROFILE: &str = "social_profile";

/// A row per metric and day.
pub static DAILY: Table = Table {
    name: "garmin_daily",
    key: "id",
    columns: &[
        text("metric"),
        text("calendar_date"),
        worked_out("said", SAID),
    ],
};
/// What a metric said of the day, of one that [`FIELDS`](crate::daily::FIELDS)
/// are read from: the others go by the minute, and are most of the store.
const SAID: &str = "CASE WHEN {metric} IN ('daily_summary', 'fitness_age', 'hrv', \
     'max_metrics', 'respiration', 'sleep', 'spo2', 'training_readiness') \
     THEN CASE WHEN json_valid({payload}, 10) THEN json({payload}) ELSE 'not JSON' END END";
pub static WEIGH_INS: Table = Table {
    name: "garmin_weigh_ins",
    key: "id",
    columns: &[
        text("timestamp_gmt"),
        text("weight_g"),
        text("source_type"),
        json("payload"),
    ],
};
pub static DEVICES: Table = Table {
    name: "garmin_devices",
    key: "id",
    columns: &[text("product_display_name"), json("payload")],
};
pub static ACTIVITIES: Table = Table {
    name: "garmin_activities",
    key: "id",
    columns: &[json("payload")],
};
/// By the activity's id.
pub static DETAILS: Table = Table {
    name: "garmin_activity_details",
    key: "id",
    columns: &[json("payload")],
};
/// An activity's original files, by `owner_id`.
pub static FILES: Table = Table {
    name: "garmin_activity_files",
    key: "id",
    columns: &[text("owner_id"), text("blake3")],
};
/// Personal records, badges, gear, workouts and goals.
pub static ITEMS: Table = Table {
    name: "garmin_items",
    key: "id",
    columns: &[text("kind"), text("upstream_id"), json("payload")],
};

/// What `payload` says at `key`, as text.
fn said(payload: &Value, key: &str) -> Option<String> {
    payload[key].as_str().map(str::to_string)
}

/// Whose account it is.
#[derive(Debug, Clone, Default)]
pub struct Who {
    pub display_name: Option<String>,
    pub full_name: Option<String>,
}

impl Who {
    pub fn of(profile: &Value) -> Self {
        Who {
            display_name: said(profile, "displayName"),
            full_name: said(profile, "fullName"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WeighIn {
    pub timestamp_gmt_ms: i64,
    pub weight_kg: f64,
    pub bmi: Option<f64>,
    pub body_fat_pct: Option<f64>,
    pub source_type: Option<String>,
}

impl WeighIn {
    /// None where it has no time or no weight.
    pub fn of(row: &Row, payload: &Value) -> Result<Option<Self>> {
        let (at, weight_g) = (row.number("timestamp_gmt")?, row.number::<f64>("weight_g")?);
        let (Some(timestamp_gmt_ms), Some(weight_g)) = (at, weight_g) else {
            return Ok(None);
        };
        Ok(Some(WeighIn {
            timestamp_gmt_ms,
            weight_kg: weight_g / 1000.0,
            bmi: payload["bmi"].as_f64(),
            body_fat_pct: payload["bodyFat"].as_f64(),
            source_type: row.get("source_type").map(str::to_string),
        }))
    }
}

#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub last_sync: Option<String>,
}

impl Device {
    pub fn of(row: &Row, payload: &Value) -> Self {
        let name = row.get("product_display_name").map(str::to_string);
        let name = name.or_else(|| said(payload, "displayName"));
        Device {
            id: row.key().to_string(),
            name: name.unwrap_or_else(|| row.key().to_string()),
            last_sync: said(payload, "lastSyncTimestampGMT"),
        }
    }
}

/// The FIT file of the activity `files` are of: its key in the blob store.
pub fn fit_of(files: &[Row]) -> Option<String> {
    let mut held = files.iter().filter_map(|f| f.get("blake3"));
    held.next().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daily::FIELDS;

    #[test]
    fn a_metric_a_field_is_of_is_read() {
        let mut of: Vec<&str> = FIELDS.iter().map(|f| f.metric).collect();
        of.sort();
        of.dedup();
        let read: Vec<&str> = SAID.split('\'').skip(1).step_by(2).collect();
        assert_eq!(read[..of.len()], of);
        assert_eq!(read[of.len()..], ["not JSON"]);
    }
}
