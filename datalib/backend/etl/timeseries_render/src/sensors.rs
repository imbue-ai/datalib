//! A source of devices that take readings, whole: what a provider says in a
//! [`Sensors`] is its tables, how a row reads as a device, and how a
//! device's readings read as series. Its page and its time series are both
//! made from those here.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::doltlite_raw::{db_path_for, open_reader};
use datalib_etl_organize::{rows_by, text, Function, Output, Reader, Row, Source, Table, Units};
use datalib_time_series_schema::TimeSeries;

use crate::page::{Device, PageProfile};
use crate::series::Series;
use crate::time_series::time_series;

/// What each device's readings on one metric come to: all the page needs of
/// them for its charts.
pub static SERIES: Table = Table {
    name: "organize_series",
    key: "id",
    columns: &[
        // The provider's name for what is measured.
        text("metric"),
        // The series in a chart's legend.
        text("label"),
        // Its time series, which a chart names.
        text("time_series_id"),
        text("points"),
        // When its first and last readings were taken.
        text("first_at"),
        text("last_at"),
    ],
};

pub struct Sensors {
    pub profile: PageProfile,
    /// A row for each device, keyed by what its readings call it.
    pub devices: &'static Table,
    pub readings: &'static Table,
    /// The column of `readings` that names the device.
    pub by: &'static str,
    /// What else a device's readings are read with, keyed by the device.
    pub beside: Option<&'static Table>,
    /// [`functions`] of these tables.
    pub functions: &'static [Function],
    pub device: fn(&Row) -> Device,
    pub series: fn(&Told<'_>) -> Result<Vec<Series>>,
}

/// All a raw store says of one device. It has no row once it is taken out of
/// the config, and keeps its readings.
pub struct Told<'a> {
    pub id: &'a str,
    pub device: Option<&'a Row>,
    pub readings: &'a [Row],
    pub beside: &'a [Row],
}

/// `readings` are the devices readings name.
pub const fn functions(devices: &'static Table, readings: Units) -> [Function; 2] {
    [
        Function::new("device", Units::Rows(devices))
            .and(readings)
            .writes(&SERIES),
        Function::new("page", Units::One("page")),
    ]
}

impl Sensors {
    fn read(&self, told: &Told<'_>) -> Result<(Device, Vec<Series>)> {
        let device = match told.device {
            Some(row) => (self.device)(row),
            None => Device::unlisted(told.id),
        };
        let mut series = (self.series)(told)?;
        series.retain(|s| !s.is_empty());
        series.sort_by(|a, b| a.metric.cmp(&b.metric));
        Ok((device, series))
    }

    /// Every time series of the raw store in `raw_path`, at its head.
    pub async fn time_series(&self, raw_path: &Path, source_id: &str) -> Result<Vec<TimeSeries>> {
        let path = db_path_for(raw_path);
        let tag = self.profile.tag;
        anyhow::ensure!(
            path.exists(),
            "no {tag} raw store at {}: run the ingest step first",
            path.display()
        );
        let Some(raw) = open_reader(&path, None).await? else {
            return Ok(Vec::new());
        };
        let read = async {
            let devices = rows_by(raw.pool(), self.devices, self.devices.key).await?;
            let readings = rows_by(raw.pool(), self.readings, self.by).await?;
            let beside = match self.beside {
                Some(table) => rows_by(raw.pool(), table, table.key).await?,
                None => HashMap::new(),
            };
            let mut ids: Vec<&String> = readings.keys().collect();
            ids.sort();
            let mut all = Vec::new();
            for id in ids {
                let (device, series) = self.read(&Told {
                    id,
                    device: devices.get(id).and_then(|rows| rows.first()),
                    readings: &readings[id],
                    beside: beside.get(id).map_or(&[], Vec::as_slice),
                })?;
                for series in &series {
                    all.push(time_series(&self.profile, source_id, &device, series)?);
                }
            }
            anyhow::Ok(all)
        }
        .await;
        raw.close().await;
        read.with_context(|| format!("read the {tag} raw store at {}", path.display()))
    }
}

pub struct SensorSource {
    pub source_id: String,
    pub sensors: &'static Sensors,
}

#[async_trait]
impl Source for SensorSource {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        self.sensors.profile.render_version
    }
    fn raw(&self) -> Vec<&'static Table> {
        let own = [self.sensors.devices, self.sensors.readings];
        own.into_iter().chain(self.sensors.beside).collect()
    }
    fn functions(&self) -> &'static [Function] {
        self.sensors.functions
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        let (of, source_id) = (self.sensors, self.source_id.as_str());
        match name {
            "device" => {
                let row = read.get(of.devices, unit).await?;
                let readings = read.list(of.readings, of.by, unit).await?;
                let beside = match of.beside {
                    Some(table) => read.list(table, table.key, unit).await?,
                    None => Vec::new(),
                };
                let (device, series) = of.read(&Told {
                    id: unit,
                    device: row.as_ref(),
                    readings: &readings,
                    beside: &beside,
                })?;
                let row = |s| of.profile.series_row(source_id, &device, s);
                Ok(Output {
                    rows: series.iter().map(row).collect::<Result<_>>()?,
                    nodes: vec![of.profile.device(source_id, &device, &series)?],
                })
            }
            "page" => {
                let series = read.whole(&SERIES).await?;
                Ok(Output::nodes(of.profile.page(source_id, &series)?))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }
}
