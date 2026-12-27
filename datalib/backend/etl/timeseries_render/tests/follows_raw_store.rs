//! However a sensor source's raw rows change, the page and the time series
//! that followed them are those a run from nothing makes.

use std::path::Path;

use datalib_etl::doltlite_raw::{commit_run, db_path_for, open_reader, StoreKind};
use datalib_etl_airvisual::ingest::schema_raw::full_ddl as airvisual_ddl;
use datalib_etl_airvisual_render::sensors::SENSORS as AIRVISUAL;
use datalib_etl_organize::Limits;
use datalib_etl_organize_replay::{organize, World};
use datalib_etl_time_series::{store, Summary, EVER};
use datalib_etl_timeseries_render::sensors::{SensorSource, Sensors};
use datalib_etl_yolink::ingest::schema_raw::full_ddl as yolink_ddl;
use datalib_etl_yolink_render::sensors::SENSORS as YOLINK;
use datalib_sql_work::record_under;
use datalib_time_series_schema::{TimeSeriesChunkRow, TimeSeriesRow};
use sqlx::SqlitePool;

const SOURCE: &str = "enterprise";
const DAY: i64 = 86_400_000;
const MONTH: i64 = 30 * DAY;
/// The start of a month, in 2364.
const START: i64 = 4_800 * MONTH;
/// A reading every half hour.
const APART: i64 = 1_800_000;

type Store = (Vec<TimeSeriesRow>, Vec<Vec<TimeSeriesChunkRow>>);

struct Followed {
    world: World<SensorSource>,
    sensors: &'static Sensors,
    kept: tempfile::TempDir,
}

impl Followed {
    async fn new(sensors: &'static Sensors, ddl: &[String]) -> Self {
        let source_id = SOURCE.to_string();
        Followed {
            world: World::new(SensorSource { source_id, sensors }, ddl).await,
            sensors,
            kept: tempfile::tempdir().unwrap(),
        }
    }

    /// Bring the time-series store in `dir` to what the raw store holds.
    async fn bring(&self, dir: &Path) -> (Summary, SqlitePool) {
        let db = dir.join(store::DB);
        let pool = store::open(&db, StoreKind::TimeSeries);
        let pool = pool.await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let raw = self.world.raw_dir();
        let done = self.sensors.follow(&mut tx, raw, SOURCE).await.unwrap();
        tx.commit().await.unwrap();
        commit_run(&pool, "test").await.unwrap();
        (done, pool)
    }

    async fn follow(&self, dir: &Path) -> (Summary, Store) {
        let (done, pool) = self.bring(dir).await;
        let rows = store::rows(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let mut chunks = Vec::new();
        for row in &rows {
            let id = &row.time_series_id;
            chunks.push(store::chunks(&mut conn, id, EVER.0, EVER.1).await.unwrap());
        }
        drop(conn);
        pool.close().await;
        (done, (rows, chunks))
    }

    /// Make the changes, and what the time-series store was written to
    /// follow them.
    async fn after(&self, changes: &[&str]) -> Summary {
        self.world.after(changes).await;
        let (done, kept) = self.follow(self.kept.path()).await;
        let fresh = tempfile::tempdir().unwrap();
        let (_, fresh) = self.follow(fresh.path()).await;
        assert_eq!(kept.0, fresh.0, "after {changes:?}");
        assert!(kept.1 == fresh.1, "other chunks after {changes:?}");
        done
    }
}

/// Months of readings of a device, one every half hour.
fn yolink_history(name: &str, from: i64, months: i64) -> String {
    format!(
        "INSERT INTO yolink_readings (id, device_name, metric, ts_ms, value) \
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < {}), \
              at(ms, i) AS (SELECT {from} + i * {APART}, i FROM n) \
         SELECT '{name}#' || ms || '#temperature_c', '{name}', 'temperature_c', ms, \
                20.0 + (i * 7 % 50) / 10.0 FROM at",
        months * MONTH / APART
    )
}

fn yolink_reading(name: &str, ms: i64) -> String {
    format!(
        "INSERT OR REPLACE INTO yolink_readings (id, device_name, metric, ts_ms, value) \
         VALUES ('{name}#{ms}#temperature_c', '{name}', 'temperature_c', {ms}, 36.6)"
    )
}

const MONITORS: &str = "INSERT INTO airvisual_devices (id, name, timezone) \
     VALUES ('TENFWD10X', 'Ten Forward', 'Europe/Paris'), \
            ('OBSLNG7', 'Observation Lounge', 'Etc/UTC')";

fn airvisual_history(device: &str, months: i64) -> String {
    format!(
        "INSERT INTO airvisual_samples (device_id, wall_ms, source_file, co2_ppm, pm25_ugm3) \
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < {}) \
         SELECT '{device}', {START} + i * {APART}, 'a.txt', 400 + i * 7 % 50, \
                CASE WHEN i % 3 THEN i % 11 END FROM n",
        months * MONTH / APART
    )
}

fn airvisual_sample(device: &str, wall_ms: i64, co2: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO airvisual_samples \
         (device_id, wall_ms, source_file, co2_ppm) VALUES ('{device}', {wall_ms}, 'a.txt', {co2})"
    )
}

fn wrote(written: usize, chunks_written: usize) -> Summary {
    Summary {
        written,
        chunks_written,
        ..Summary::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn yolink_readings_come_late_change_and_go() {
    let sensors = Followed::new(&YOLINK, &yolink_ddl()).await;
    let device =
        |name: &str| format!("INSERT INTO yolink_devices VALUES ('{name}', 'x', 'TH', {START})");
    let end = START + 4 * MONTH;

    let first = [
        device("sickbay"),
        yolink_history("sickbay", START, 4),
        yolink_history("bridge", START - MONTH / 2, 4),
    ];
    let first: Vec<&str> = first.iter().map(String::as_str).collect();
    sensors.after(&first).await;
    let nothing = sensors.after(&["UPDATE yolink_devices SET start_ms = start_ms"]);
    assert_eq!(nothing.await, Summary::default());

    // One reading writes one chunk and its row, wherever it falls.
    let new = sensors
        .after(&[&yolink_reading("sickbay", end - APART / 2)])
        .await;
    assert_eq!(new, wrote(1, 1));
    let begins_a_month = sensors.after(&[&yolink_reading("sickbay", end)]).await;
    assert_eq!(begins_a_month, wrote(1, 1));
    let changed = sensors
        .after(&[&yolink_reading("sickbay", START + 50 * DAY)])
        .await;
    assert_eq!(changed, wrote(0, 1));
    // A late one moves those after it in its month, and no other's.
    let late = sensors
        .after(&[&yolink_reading("bridge", START + DAY + 1)])
        .await;
    assert_eq!((late.written, late.chunks_written <= 2), (1, true));
    let edges = [START + MONTH - 1, START + 2 * MONTH];
    let edges = edges.map(|ms| yolink_reading("sickbay", ms));
    sensors.after(&[&edges[0], &edges[1]]).await;

    let gone = format!("DELETE FROM yolink_readings WHERE ts_ms = {}", START + DAY);
    sensors.after(&[&gone]).await;
    let month_gone = format!(
        "DELETE FROM yolink_readings WHERE device_name = 'sickbay' \
         AND ts_ms BETWEEN {} AND {}",
        START + MONTH,
        START + 2 * MONTH - 1
    );
    let month_gone = sensors.after(&[&month_gone]).await;
    assert_eq!((month_gone.written, month_gone.chunks_written), (1, 0));

    let more = "INSERT INTO yolink_readings (id, device_name, metric, ts_ms, value) \
                SELECT id || 'x', device_name, 'humidity_pct', ts_ms, value \
                  FROM yolink_readings WHERE device_name = 'bridge'";
    sensors.after(&[more]).await;
    sensors
        .after(&[
            &device("bridge"),
            &device("holodeck"),
            &yolink_reading("holodeck", START),
        ])
        .await;
    sensors
        .after(&[
            "DELETE FROM yolink_devices WHERE id = 'sickbay'",
            &yolink_reading("sickbay", end + 1),
        ])
        .await;
    let removed = sensors
        .after(&["DELETE FROM yolink_readings WHERE device_name = 'bridge'"])
        .await;
    assert_eq!(removed.removed, 2);
}

/// A sample is stored under the time its device's own clock said, which a
/// change to what is known of that clock moves, and may put in a month its
/// real time is not in.
#[tokio::test(flavor = "multi_thread")]
async fn airvisual_samples_move_with_the_clock() {
    let sensors = Followed::new(&AIRVISUAL, &airvisual_ddl()).await;
    let end = START + 4 * MONTH;

    let first = [
        airvisual_history("TENFWD10X", 4),
        airvisual_history("OBSLNG7", 4),
    ];
    sensors.after(&[MONITORS, &first[0], &first[1]]).await;

    let new = sensors
        .after(&[&airvisual_sample("TENFWD10X", end - 1_000, "610")])
        .await;
    assert_eq!((new.written, new.chunks_written), (1, 1));
    // Real time is an hour or two behind the clock, so in the month before.
    for month in 1..=4 {
        let at = START + month * MONTH + APART + 1_000;
        sensors
            .after(&[&airvisual_sample("TENFWD10X", at, "611")])
            .await;
    }
    sensors
        .after(&[&airvisual_sample("OBSLNG7", START + MONTH, "612")])
        .await;
    sensors
        .after(&[&airvisual_sample("OBSLNG7", START + MONTH, "NULL")])
        .await;

    // The clock went back nine hours in the second month, across its start.
    let jumped = START + MONTH + 3 * 3_600_000;
    let change = format!(
        "INSERT INTO airvisual_clock_changes VALUES \
         ('TENFWD10X', 1, {}, {}, 'America/Los_Angeles')",
        jumped / 1_000,
        jumped / 1_000 - 9 * 3_600
    );
    let archived = format!(
        "UPDATE airvisual_samples SET source_file = 'archive1/a.txt' \
         WHERE device_id = 'TENFWD10X' AND wall_ms <= {jumped}"
    );
    let moved = sensors.after(&[&change, &archived]).await;
    assert_eq!((moved.written, moved.removed), (2, 0));
    let after_it = airvisual_sample("TENFWD10X", jumped - 8 * 3_600_000 + 5_000, "613");
    let new = sensors.after(&[&after_it]).await;
    assert_eq!(new.written, 1);
    let next =
        [end + DAY, START + 2 * MONTH - 1].map(|at| airvisual_sample("TENFWD10X", at, "614"));
    sensors.after(&[&next[0], &next[1]]).await;

    sensors
        .after(&["UPDATE airvisual_devices SET timezone = 'Asia/Tokyo'"])
        .await;
    sensors
        .after(&["UPDATE airvisual_devices SET name = 'Lounge' WHERE id = 'OBSLNG7'"])
        .await;
    let gone = sensors
        .after(&["DELETE FROM airvisual_samples WHERE device_id = 'OBSLNG7'"])
        .await;
    assert_eq!(gone.removed, 2);
}

/// The steps SQLite takes to make a source's page and its time series:
/// from nothing, and then again after one new reading.
async fn cost(
    sensors: &'static Sensors,
    ddl: &[String],
    history: &[&str],
    new: &str,
) -> [[u64; 2]; 2] {
    let sensors = Followed::new(sensors, ddl).await;
    let kept = sensors.kept.path();
    let raw = sensors.world.raw_dir();
    let recorded = [record_under(raw), record_under(kept)];
    let steps = || {
        let ran = recorded.iter().flat_map(|r| r.take());
        ran.map(|r| r.work.vm_steps).sum::<u64>()
    };
    let source = SensorSource {
        source_id: SOURCE.to_string(),
        sensors: sensors.sensors,
    };
    let mut costs = Vec::new();
    for changes in [history, &[new]] {
        sensors.world.after(changes).await;
        let db = db_path_for(raw);
        let reader = open_reader(&db, None).await.unwrap().unwrap();
        let at = reader.pin().commit().to_string();
        reader.close().await;
        steps();
        let page = kept.join("tng/render_markdown");
        organize(&source, &db, &at, &page, Limits::default())
            .await
            .unwrap();
        let page = steps();
        sensors.bring(kept).await.1.close().await;
        costs.push([page, steps()]);
    }
    [costs[0], costs[1]]
}

/// Guards the cost, not the answer: a source that reads its whole history
/// again for one reading is as right as this one, and passes every other test.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_reading_costs_no_more_with_more_history() {
    let mut yolink = Vec::new();
    let mut airvisual = Vec::new();
    for months in [3, 9] {
        let next = START + months * MONTH - APART / 2;
        let history = [yolink_history("sickbay", START, months)];
        let new = yolink_reading("sickbay", next);
        yolink.push(cost(&YOLINK, &yolink_ddl(), &[&history[0]], &new).await);
        let history = airvisual_history("TENFWD10X", months);
        let new = airvisual_sample("TENFWD10X", next, "610");
        airvisual.push(cost(&AIRVISUAL, &airvisual_ddl(), &[MONITORS, &history], &new).await);
    }
    for (source, costs) in [("yolink", yolink), ("airvisual", airvisual)] {
        for (i, what) in ["page", "time series"].into_iter().enumerate() {
            let [short, long] = [0, 1].map(|n: usize| costs[n].map(|c| c[i]));
            assert!(
                long[0] > short[0] * 2,
                "the {source} {what} was not measured"
            );
            assert!(
                long[1] < short[1] * 5 / 4,
                "one reading of {source} took its {what} {} steps in three months, {} in nine",
                short[1],
                long[1]
            );
        }
    }
}
