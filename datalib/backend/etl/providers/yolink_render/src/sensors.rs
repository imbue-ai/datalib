//! What YoLink's raw store says of a device and of its readings.

use anyhow::{Context, Result};
use datalib_etl_organize::{text, value, Function, Row, Table};
use datalib_etl_render::blocks::text as plain;
use datalib_etl_timeseries_render::page::{Device, PageProfile};
use datalib_etl_timeseries_render::sensors::{functions, Sensors, Told};
use datalib_etl_timeseries_render::series::Series;
use datalib_etl_timeseries_render::text::stamp;
use datalib_etl_yolink::ingest::schema_raw::READINGS_BY_MONTH;
use datalib_id::IdNamespace;
use datalib_schema::providers::Provider;

use crate::units::{METRICS, QUANTITIES};

/// Bump when what this crate writes for the same rows changes.
pub const RENDER_VERSION: u32 = 15;

/// By the name its config gives it: the ids YoLink issues a device are read
/// secrets, so they are neither read here nor a key.
static DEVICES: Table = Table {
    name: "yolink_devices",
    key: "id",
    columns: &[text("kind"), text("start_ms")],
};
static READINGS: Table = Table {
    name: "yolink_readings",
    key: "id",
    columns: &[
        value(&READINGS_BY_MONTH),
        text("device_name"),
        text("metric"),
        text("ts_ms"),
        text("value"),
    ],
};
static FUNCTIONS: [Function; 3] = functions(&DEVICES, &READINGS, READINGS_BY_MONTH.name);

pub static SENSORS: Sensors = Sensors {
    profile: PageProfile {
        provider: Provider::Yolink,
        tag: "yolink",
        source_label: "YoLink",
        id_namespace: IdNamespace::Yolink,
        title_prefix: "YoLink sensors",
        noun: "readings",
        intro: "Values are converted to SI on the way into each plot, so devices \
                reporting in different units share one axis.",
        metric_word: "metric",
        decimals: 3,
        metrics: METRICS,
        quantities: QUANTITIES,
        devices_preamble: Some(
            "Per-device read credentials (family_device_id, device_udid) are \
             deliberately omitted: the pair grants access to that device's entire \
             history.",
        ),
        render_version: RENDER_VERSION,
    },
    devices: &DEVICES,
    readings: &READINGS,
    by: "device_name",
    month: READINGS_BY_MONTH.name,
    reach: |_| Ok(0),
    beside: None,
    functions: &FUNCTIONS,
    device,
    series,
};

fn device(row: &Row) -> Device {
    let name = row.key();
    let kind = row.get("kind").unwrap_or_default();
    let mut facts = vec![vec![plain(kind)]];
    if let Ok(Some(from)) = row.number("start_ms") {
        facts.push(vec![plain("configured from "), stamp(from)]);
    }
    Device {
        id: name.to_string(),
        name: name.to_string(),
        facts,
        words: format!("{name} ({kind})"),
    }
}

/// One per metric, in time order.
fn series(told: &Told<'_>) -> Result<Vec<Series>> {
    let mut all: Vec<Series> = Vec::new();
    for row in told.readings {
        let metric = row.get("metric").context("a reading names no metric")?;
        let at = row.number("ts_ms")?.context("a reading has no time")?;
        let value = row.number("value")?.context("a reading has no value")?;
        match all.iter_mut().find(|s| s.metric == metric) {
            Some(series) => series.push(at, value),
            None => {
                let mut first = Series::new(metric);
                first.push(at, value);
                all.push(first);
            }
        }
    }
    all.iter_mut().for_each(Series::in_order);
    Ok(all)
}
