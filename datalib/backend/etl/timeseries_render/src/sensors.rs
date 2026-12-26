//! A source of devices that take readings, whole: what a provider says in a
//! [`Sensors`] is its tables, how a row reads as a device, and how a
//! device's readings read as series. Its page and its time series are both
//! made from those here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::doltlite_raw::{db_path_for, open_reader};
use datalib_etl_organize::{
    changed_rows, raw_shapes, rows_of, text, values_of, Cursor, Function, Output, Reader, Row,
    Source, Table, Units,
};
use datalib_etl_time_series::chunk::{self, month_of, MONTH};
use datalib_etl_time_series::{apply, store, Summary, EVER};
use sqlx::{SqliteConnection, SqlitePool};

use crate::page::{Device, PageProfile};
use crate::series::Series;
use crate::sums::{Sum, MONTHS};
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
    /// The column of `readings` that is `<device>#<month>`, a [`MONTH`] of
    /// the time it is stored under.
    pub month: &'static str,
    /// How far, in milliseconds, that time can be from the real one.
    pub reach: fn(&Told<'_>) -> Result<i64>,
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

/// `month` is [`Sensors::month`].
pub const fn functions(
    devices: &'static Table,
    readings: &'static Table,
    month: &'static str,
) -> [Function; 3] {
    [
        Function::new("month", Units::Values(readings, month)).writes(&MONTHS),
        Function::new("device", Units::Rows(devices))
            .and(Units::Values(&MONTHS, "device"))
            .writes(&SERIES),
        Function::new("page", Units::One("page")),
    ]
}

impl Sensors {
    fn device(&self, id: &str, row: Option<&Row>) -> Device {
        row.map_or_else(|| Device::unlisted(id), self.device)
    }

    fn tables(&self) -> Vec<&'static Table> {
        let own = [self.devices, self.readings];
        own.into_iter().chain(self.beside).collect()
    }

    /// Make the time-series store on `conn` what a raw store comes to at its
    /// head, reading of it only what changed since it last was.
    pub async fn follow(
        &self,
        conn: &mut SqliteConnection,
        raw_path: &Path,
        source_id: &str,
    ) -> Result<Summary> {
        let path = db_path_for(raw_path);
        let tag = self.profile.tag;
        anyhow::ensure!(
            path.exists(),
            "no {tag} raw store at {}: run the ingest step first",
            path.display()
        );
        let Some(raw) = open_reader(&path, None).await? else {
            store::clear(conn).await?;
            return Ok(Summary::default());
        };
        let followed = async {
            let (shapes, _) = raw_shapes(&raw, &self.tables(), &[]).await?;
            let settings = serde_json::json!({ "chunks": chunk::VERSION }).to_string();
            let version = self.profile.render_version;
            let cursor = Cursor::at(&raw, &path, version, &settings, &shapes)?;
            let stale = match cursor.goes_on_from(conn, &raw).await? {
                Ok(from) => self.stale(raw.pool(), (&from, &cursor.commit)).await?,
                Err(why) => {
                    tracing::info!(source_id, why, "making every time series");
                    store::clear(conn).await?;
                    let all = values_of(raw.pool(), self.readings, self.by).await?;
                    let whole = |id| (id, Spans::from([EVER]));
                    all.into_iter().map(whole).collect()
                }
            };
            let mut summary = Summary::default();
            if stale.is_empty() {
                return Ok(summary);
            }
            for (id, spans) in &stale {
                summary += self.update(conn, raw.pool(), source_id, id, spans).await?;
            }
            cursor.write(conn, &raw).await?;
            anyhow::Ok(summary)
        }
        .await;
        raw.close().await;
        followed.with_context(|| format!("read the {tag} raw store at {}", path.display()))
    }

    /// By device, the months its real readings changed in between two
    /// commits: every one where what they are read with did.
    async fn stale(
        &self,
        raw: &SqlitePool,
        commits: (&str, &str),
    ) -> Result<BTreeMap<String, Spans>> {
        let mut stale: BTreeMap<String, Spans> = BTreeMap::new();
        for table in [Some(self.devices), self.beside].into_iter().flatten() {
            for row in changed_rows(raw, table, commits).await? {
                stale.insert(row.key().to_string(), Spans::from([EVER]));
            }
        }
        let mut readings: BTreeMap<String, Vec<Row>> = BTreeMap::new();
        for row in changed_rows(raw, self.readings, commits).await? {
            let of = row.by(self.by).context("a reading names no device")?;
            readings.entry(of.to_string()).or_default().push(row);
        }
        for (id, readings) in readings {
            if stale.contains_key(&id) {
                continue;
            }
            let known = self.known(raw, &id).await?;
            let series = (self.series)(&known.told(&id, &readings))?;
            let times = series.iter().flat_map(|s| &s.ts_ms);
            stale.insert(id, times.map(|t| month_of(*t)).collect());
        }
        Ok(stale)
    }

    /// Make the time series of the device `id` what its readings come to in
    /// `spans`.
    async fn update(
        &self,
        conn: &mut SqliteConnection,
        raw: &SqlitePool,
        source_id: &str,
        id: &str,
        spans: &Spans,
    ) -> Result<Summary> {
        let known = self.known(raw, id).await?;
        let readings = if spans.contains(&EVER) {
            rows_of(raw, self.readings, self.by, &[id.to_string()]).await?
        } else {
            // The raw store files a reading under the month its own clock
            // said, which may not be the one it was taken in.
            let reach = (self.reach)(&known.told(id, &[]))?;
            let of = |(from, to): &(i64, i64)| (from - reach) / MONTH..=(to + reach) / MONTH;
            let months: BTreeSet<i64> = spans.iter().flat_map(of).collect();
            let months: Vec<String> = months.iter().map(|m| format!("{id}#{m}")).collect();
            rows_of(raw, self.readings, self.month, &months).await?
        };
        let device = self.device(id, known.device.as_ref());
        let mut series = (self.series)(&known.told(id, &readings))?;
        let mut wanted = Vec::new();
        for series in &mut series {
            series.keep(|t| spans.iter().any(|(from, to)| (*from..=*to).contains(&t)));
            wanted.push(time_series(&self.profile, source_id, &device, series)?);
        }
        let about = self.profile.device_uuid(source_id, id);
        let spans: Vec<(i64, i64)> = spans.iter().copied().collect();
        apply(conn, source_id, Some(&about), &spans, &wanted).await
    }

    async fn known(&self, raw: &SqlitePool, id: &str) -> Result<Known> {
        let id = [id.to_string()];
        let device = rows_of(raw, self.devices, self.devices.key, &id).await?;
        let beside = match self.beside {
            Some(table) => rows_of(raw, table, table.key, &id).await?,
            None => Vec::new(),
        };
        let device = device.into_iter().next();
        Ok(Known { device, beside })
    }
}

/// Runs of whole months, as [`apply`] takes them.
type Spans = BTreeSet<(i64, i64)>;

/// What a raw store says of a device besides its readings.
struct Known {
    device: Option<Row>,
    beside: Vec<Row>,
}

impl Known {
    fn told<'a>(&'a self, id: &'a str, readings: &'a [Row]) -> Told<'a> {
        Told {
            id,
            device: self.device.as_ref(),
            readings,
            beside: &self.beside,
        }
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
        self.sensors.tables()
    }
    fn functions(&self) -> &'static [Function] {
        self.sensors.functions
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        let (of, source_id) = (self.sensors, self.source_id.as_str());
        match name {
            "month" => {
                let readings = read.list(of.readings, of.month, unit).await?;
                let device = readings.first().and_then(|r| r.by(of.by));
                let device = device.context("a reading names no device")?;
                let row = read.get(of.devices, device).await?;
                let beside = match of.beside {
                    Some(table) => read.list(table, table.key, device).await?,
                    None => Vec::new(),
                };
                let series = (of.series)(&Told {
                    id: device,
                    device: row.as_ref(),
                    readings: &readings,
                    beside: &beside,
                })?;
                let mut rows = Vec::new();
                for series in &series {
                    let to_si = of.profile.metric_spec(&series.metric)?.to_si;
                    if let Some(sum) = Sum::of(series, to_si) {
                        rows.push(sum.row(unit, device)?);
                    }
                }
                Ok(Output::rows(rows))
            }
            "device" => {
                let row = read.get(of.devices, unit).await?;
                let device = of.device(unit, row.as_ref());
                let sums = Sum::of_months(&read.list(&MONTHS, "device", unit).await?)?;
                let row = |s| of.profile.series_row(source_id, &device, s);
                Ok(Output {
                    rows: sums.iter().map(row).collect::<Result<_>>()?,
                    nodes: vec![of.profile.device(source_id, &device, &sums)?],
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
