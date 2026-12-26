//! What AirVisual's raw store says of a monitor and of its samples: a row
//! holds a column for each thing it measures, at the device's own count of
//! time, which its clock changes put right.

use anyhow::{Context, Result};
use datalib_etl_airvisual::ingest::clock::{clock_model, ClockChange, ClockModel};
use datalib_etl_airvisual::ingest::schema_raw::SAMPLES_BY_MONTH;
use datalib_etl_organize::{text, value, Function, Row, Table};
use datalib_etl_render::blocks::{text as plain, Inline};
use datalib_etl_timeseries_render::page::{Device, PageProfile};
use datalib_etl_timeseries_render::sensors::{functions, Sensors, Told};
use datalib_etl_timeseries_render::series::Series;
use datalib_id::IdNamespace;
use datalib_schema::providers::Provider;

use crate::units::{METRICS, QUANTITIES};

/// Bump when what this crate writes for the same rows changes.
pub const RENDER_VERSION: u32 = 14;

/// By serial, which IQAir issues per unit.
static DEVICES: Table = Table {
    name: "airvisual_devices",
    key: "id",
    columns: &[
        text("name"),
        text("model"),
        text("app_version"),
        text("system_version"),
        text("timezone"),
    ],
};
/// Keyed by the device and its count of time.
static SAMPLES: Table = Table {
    name: "airvisual_samples",
    key: "device_id",
    columns: &[
        value(&SAMPLES_BY_MONTH),
        text("wall_ms"),
        text("source_file"),
        text("pm25_ugm3"),
        text("pm10_ugm3"),
        text("pm1_ugm3"),
        text("aqi_us"),
        text("aqi_cn"),
        text("outdoor_aqi_us"),
        text("outdoor_aqi_cn"),
        text("temperature_c"),
        text("humidity_pct"),
        text("co2_ppm"),
        text("voc_ppb"),
    ],
};
/// Keyed by the device and the number of the change.
static CLOCK_CHANGES: Table = Table {
    name: "airvisual_clock_changes",
    key: "device_id",
    columns: &[
        text("archive"),
        text("previous_wall_s"),
        text("after_wall_s"),
        text("after_timezone"),
    ],
};
static FUNCTIONS: [Function; 3] = functions(&DEVICES, &SAMPLES, SAMPLES_BY_MONTH.name);

pub static SENSORS: Sensors = Sensors {
    profile: PageProfile {
        provider: Provider::Airvisual,
        tag: "airvisual",
        source_label: "AirVisual",
        id_namespace: IdNamespace::Airvisual,
        title_prefix: "AirVisual monitors",
        noun: "samples",
        intro: "Every value is as the device logged it; the sampling interval follows \
                the device's own sensor-mode schedule, so the markers are unevenly spaced \
                by design.",
        metric_word: "column",
        decimals: 1,
        metrics: METRICS,
        quantities: QUANTITIES,
        devices_preamble: None,
        render_version: RENDER_VERSION,
    },
    devices: &DEVICES,
    readings: &SAMPLES,
    by: "device_id",
    month: SAMPLES_BY_MONTH.name,
    reach: |told| Ok(clock(told)?.reach_ms()),
    beside: Some(&CLOCK_CHANGES),
    functions: &FUNCTIONS,
    device,
    series,
};

fn device(row: &Row) -> Device {
    let (id, name) = (row.key(), row.get("name").unwrap_or(row.key()));
    let mut facts = vec![vec![plain("serial "), Inline::Code(id.to_string())]];
    let mut say = |s: String| facts.push(vec![plain(s)]);
    let mut words = format!("{name} (serial {id})");
    if let Some(m) = row.get("model") {
        say(format!("model {m}"));
        words += &format!("\nAirVisual model {m}");
    }
    if let (Some(app), Some(system)) = (row.get("app_version"), row.get("system_version")) {
        say(format!("firmware {app} / {system}"));
    }
    if let Some(zone) = row.get("timezone") {
        say(format!("clock in {zone}"));
    }
    Device {
        id: id.to_string(),
        name: name.to_string(),
        facts,
        words,
    }
}

fn clock_change(row: &Row) -> Result<ClockChange> {
    let number = |c| {
        row.number(c)?
            .with_context(|| format!("a clock change has no {c}"))
    };
    Ok(ClockChange {
        archive: number("archive")?,
        previous_wall_s: number("previous_wall_s")?,
        after_wall_s: number("after_wall_s")?,
        after_timezone: row.get("after_timezone").map(str::to_string),
    })
}

fn clock(told: &Told<'_>) -> Result<ClockModel> {
    let changes = told.beside.iter().map(clock_change);
    let mut changes = changes.collect::<Result<Vec<_>>>()?;
    changes.sort_by_key(|c| c.archive);
    let zone = told.device.and_then(|d| d.get("timezone"));
    // What is doubtful about a clock is the download's to report.
    Ok(clock_model(&changes, zone).0)
}

/// One per column that has a value, in real time.
fn series(told: &Told<'_>) -> Result<Vec<Series>> {
    let clock = clock(told)?;
    let mut all: Vec<Series> = METRICS.iter().map(|m| Series::new(m.metric)).collect();
    for row in told.readings {
        let wall = row.number("wall_ms")?.context("a sample has no time")?;
        let at = clock.real_ms(row.get("source_file").unwrap_or_default(), wall);
        for series in &mut all {
            if let Some(value) = row.number(&series.metric)? {
                series.push(at, value);
            }
        }
    }
    all.iter_mut().for_each(Series::in_order);
    Ok(all)
}
