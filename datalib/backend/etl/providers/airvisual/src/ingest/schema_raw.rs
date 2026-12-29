//! Raw-store schema for the AirVisual provider: one row per device and
//! one row per sample, a typed column per measurement and nothing else
//! — no payload, no bookkeeping sidecar. A blank cell in the history
//! file is a NULL here. Every column of a line is typed, so the line
//! itself would only repeat them; and a sensor sample has no fetch to
//! retry, so the sidecar would double the row count for nothing (the
//! same call `file_inventory` makes).

use datalib_etl::bulk::SQL_CHUNK;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload};
use datalib_etl::raw_index::RawIndex;
use datalib_etl_macros::RawTable;
use sqlx::{Sqlite, Transaction};

use super::parse::Sample;
use datalib_sql::{sql, sql_id, Sql};

pub const DATA_TABLES: &[&str] = &[
    "airvisual_devices",
    "airvisual_samples",
    "airvisual_unplaced_samples",
];

/// Prefix of the `file_checkpoint` scopes holding which history files
/// this source has finished with — one scope per device, since two Pros
/// name their files identically.
pub const CURSOR_SCOPE_PREFIX: &str = "airvisual/export/";

pub fn cursor_scope(device_id: &str) -> String {
    format!("{CURSOR_SCOPE_PREFIX}{device_id}")
}

/// One row per device. `id` is the serial number: the device's own
/// identity, which keys every sample. `name` is what a person calls it
/// — the config's `name`, else the device's own `node_name` — and may
/// change without re-keying anything. The rest comes from the folder's
/// `latest_config_measurements.json` when it is there; `last_wall_ms` is
/// the newest sample stored, rewritten after each run.
#[derive(Debug, Clone, Default, RawTable)]
#[raw_table(table = "airvisual_devices")]
pub struct AirvisualDeviceRow {
    pub id: String,
    pub name: String,
    pub model: Option<String>,
    pub mac_address: Option<String>,
    pub app_version: Option<String>,
    pub system_version: Option<String>,
    pub timezone: Option<String>,
    pub last_wall_ms: Option<i64>,
}

/// One row per line of a history file, keyed on the device and the
/// second it was logged. The measurement columns are the device's own,
/// in its own units; `Temperature(F)` is left out because it is
/// `temperature_c` converted. The `outdoor_*` pair is the followed
/// public station's index, not this sensor's.
pub const AIRVISUAL_SAMPLES_DDL: &str = "CREATE TABLE IF NOT EXISTS airvisual_samples (
    device_id      TEXT NOT NULL,
    wall_ms          INTEGER NOT NULL,
    pm25_ugm3      REAL NULL,
    pm10_ugm3      REAL NULL,
    pm1_ugm3       REAL NULL,
    aqi_us         REAL NULL,
    aqi_cn         REAL NULL,
    outdoor_aqi_us REAL NULL,
    outdoor_aqi_cn REAL NULL,
    temperature_c  REAL NULL,
    humidity_pct   REAL NULL,
    co2_ppm        REAL NULL,
    voc_ppb        REAL NULL,
    source_file    TEXT NOT NULL,
    PRIMARY KEY (device_id, wall_ms)
)";

/// A device's samples of one thirty-day stretch of its own clock, counted
/// from 1970: what a render reads again when one of them changes.
pub const SAMPLES_BY_MONTH: RawIndex = RawIndex::new(
    "airvisual_samples_by_month",
    "airvisual_samples",
    "{device_id} || '#' || ({wall_ms} / 2592000000)",
);

/// One row per line of a device's `history.txt`, the record of its clock
/// jumping, which is what says when each reading really happened
/// (`clock.rs`). Replaced whole each run, so an unchanged file writes
/// nothing. Both times are as the device counts them.
pub const AIRVISUAL_CLOCK_CHANGES_DDL: &str = "CREATE TABLE IF NOT EXISTS airvisual_clock_changes (
    device_id       TEXT NOT NULL,
    archive         INTEGER NOT NULL,
    previous_wall_s INTEGER NOT NULL,
    after_wall_s    INTEGER NOT NULL,
    after_timezone  TEXT NULL,
    PRIMARY KEY (device_id, archive)
)";

pub async fn replace_clock_changes(
    tx: &mut Transaction<'_, Sqlite>,
    device: &str,
    changes: &[super::clock::ClockChange],
) -> anyhow::Result<()> {
    sql!(
        "airvisual.delete_device_clock_changes",
        "DELETE FROM airvisual_clock_changes WHERE device_id = ?"
    )
    .query()
    .bind(device)
    .execute(&mut **tx)
    .await?;
    for c in changes {
        sql!(
            "airvisual.upsert_clock_change",
            "INSERT OR REPLACE INTO airvisual_clock_changes \
             (device_id, archive, previous_wall_s, after_wall_s, after_timezone) \
             VALUES (?, ?, ?, ?, ?)"
        )
        .query()
        .bind(device)
        .bind(c.archive)
        .bind(c.previous_wall_s)
        .bind(c.after_wall_s)
        .bind(&c.after_timezone)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// A device's clock changes, oldest first.
pub async fn load_clock_changes<'e, E>(
    db: E,
    device: &str,
) -> anyhow::Result<Vec<super::clock::ClockChange>>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let rows: Vec<(i64, i64, i64, Option<String>)> = sql!(
        "airvisual.list_device_clock_changes",
        "SELECT archive, previous_wall_s, after_wall_s, after_timezone \
         FROM airvisual_clock_changes WHERE device_id = ? ORDER BY archive"
    )
    .query_as()
    .bind(device)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(archive, previous_wall_s, after_wall_s, after_timezone)| super::clock::ClockChange {
                archive,
                previous_wall_s,
                after_wall_s,
                after_timezone,
            },
        )
        .collect())
}

/// The measurement columns, in DDL order — the render's metric table
/// is checked against this list.
pub const SAMPLE_MEASUREMENTS: &[&str] = &[
    "pm25_ugm3",
    "pm10_ugm3",
    "pm1_ugm3",
    "aqi_us",
    "aqi_cn",
    "outdoor_aqi_us",
    "outdoor_aqi_cn",
    "temperature_c",
    "humidity_pct",
    "co2_ppm",
    "voc_ppb",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AirvisualSampleRow {
    /// The device's serial — `airvisual_devices.id`.
    pub device_id: String,
    pub sample: Sample,
    /// The history file this row was last read from, relative to the
    /// export path — which of a `corrupt_` / `restored_` pair won.
    pub source_file: String,
}

/// Chunked multi-row upsert, the later row winning on a repeated
/// `(device_id, wall_ms)`.
pub async fn upsert_samples(
    tx: &mut Transaction<'_, Sqlite>,
    rows: &[AirvisualSampleRow],
) -> anyhow::Result<()> {
    const COLS: usize = 14;
    let set: String = SAMPLE_MEASUREMENTS
        .iter()
        .chain(["source_file"].iter())
        .map(|c| format!("{c} = excluded.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    for chunk in rows.chunks(SQL_CHUNK) {
        let mut sql = String::from(
            "INSERT INTO airvisual_samples (device_id, wall_ms, pm25_ugm3, pm10_ugm3, pm1_ugm3, \
             aqi_us, aqi_cn, outdoor_aqi_us, outdoor_aqi_cn, temperature_c, humidity_pct, \
             co2_ppm, voc_ppb, source_file) VALUES ",
        );
        datalib_etl::bulk::push_placeholders(&mut sql, chunk.len(), COLS);
        sql.push_str(" ON CONFLICT(device_id, wall_ms) DO UPDATE SET ");
        sql.push_str(&set);
        // Audited: the column names are the `&'static str` list above, and the
        // VALUES run is `push_placeholders` over `chunk.len()`; every value is
        // bound.
        let mut q = Sql::dynamic(sql_id!("airvisual.upsert_samples"), sql).query();
        for r in chunk {
            q = q
                .bind(&r.device_id)
                .bind(r.sample.wall_ms)
                .bind(r.sample.pm25_ugm3)
                .bind(r.sample.pm10_ugm3)
                .bind(r.sample.pm1_ugm3)
                .bind(r.sample.aqi_us)
                .bind(r.sample.aqi_cn)
                .bind(r.sample.outdoor_aqi_us)
                .bind(r.sample.outdoor_aqi_cn)
                .bind(r.sample.temperature_c)
                .bind(r.sample.humidity_pct)
                .bind(r.sample.co2_ppm)
                .bind(r.sample.voc_ppb)
                .bind(&r.source_file);
        }
        q.execute(&mut **tx).await?;
    }
    datalib_etl::download_metrics::record_upserts("airvisual_samples", rows.len());
    Ok(())
}

/// A line logged before the device's clock was set. Its timestamp is
/// seconds since that boot, not since 1970, and every pre-clock boot
/// counts from zero again — so it is keyed on its place in the file,
/// which is stable because the device only appends. Kept whole so a
/// re-ingest is idempotent and nothing the device wrote is thrown away.
#[derive(Debug, Clone, RawTable)]
#[raw_table(table = "airvisual_unplaced_samples")]
pub struct AirvisualUnplacedSampleRow {
    pub id_and_payload: WirePayload,
    pub device_id: String,
    pub source_file: String,
    /// 1-based line number in `source_file`, the header being line 1.
    pub line_no: i64,
    /// The `Timestamp` cell as logged: seconds since the boot.
    pub since_boot_s: i64,
}

pub fn unplaced_id_recipe(device_id: &str, source_file: &str, line_no: i64) -> String {
    format!("{device_id}#{source_file}#{line_no}")
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "a time on the monitor's own clock is named wall_ms, one since its boot since_boot_s",
    apply: |conn| {
        Box::pin(async move {
            dr::rename_columns(conn, "airvisual_samples", &[("ts_ms", "wall_ms")]).await?;
            dr::rename_columns(conn, "airvisual_devices", &[("last_ts_ms", "last_wall_ms")])
                .await?;
            dr::rename_columns(
                conn,
                "airvisual_unplaced_samples",
                &[("device_ts_s", "since_boot_s")],
            )
            .await
        })
    },
}];

pub fn full_ddl() -> Vec<String> {
    vec![
        AirvisualDeviceRow::ddl(),
        AIRVISUAL_SAMPLES_DDL.to_string(),
        SAMPLES_BY_MONTH.create_sql(),
        AIRVISUAL_CLOCK_CHANGES_DDL.to_string(),
        AirvisualUnplacedSampleRow::ddl(),
        datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_ddl_covers_every_table_and_carries_no_sidecar() {
        let blob = full_ddl().join("\n");
        for t in DATA_TABLES {
            assert!(
                blob.contains(&format!("CREATE TABLE IF NOT EXISTS {t} (")),
                "{t}"
            );
        }
        assert!(!blob.contains("_bookkeeping"), "no sidecar for a sample");
        assert!(blob.contains("ingested_files"));
        assert!(blob.contains("PRIMARY KEY (device_id, wall_ms)"));
        for c in SAMPLE_MEASUREMENTS {
            assert!(blob.contains(&format!("{c} ")), "{c} is a sample column");
        }
    }
}
