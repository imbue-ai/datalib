//! Spec → playback fixtures → the real ingest walk → the store: every
//! table lands, a second run changes nothing, and a weigh-in the
//! upstream listing stops naming is pruned.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::{Progress, ProgressSink};
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_garmin::ingest::{db_path_for, fetch, FetchOptions, FetchSummary, RawDb};
use datalib_etl_garmin::synthesize::GarminSynth;
use datalib_etl_garmin_config::{GarminApi, DAILY_METRICS};
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;
use datalib_sql::{test_sql, Sql};
use sqlx::Row;

fn spec_path() -> PathBuf {
    let rel = "datalib/backend/etl/providers/garmin/tests/fixtures/garmin_tng/tng.json";
    if Path::new(rel).exists() {
        return PathBuf::from(rel);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/garmin_tng/tng.json")
}

async fn run(playback: &Path, raw: &Path, api: &GarminApi) -> FetchSummary {
    run_with(playback, raw, api, Progress::noop()).await
}

async fn run_with(
    playback: &Path,
    raw: &Path,
    api: &GarminApi,
    progress: Progress,
) -> FetchSummary {
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let download = fetch(FetchOptions {
        db: db.clone(),
        latchkey: Default::default(),
        api: api.clone(),
        today: jiff::civil::date(2369, 4, 15),
        progress,
        control: DownloadControl::default(),
        sealer: None,
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    });
    let summary = playback::scope(playback, download).await;
    db.commit_all("test").await.unwrap();
    db.close().await;
    summary.unwrap()
}

/// Every length the walk gave its bar, in order.
#[derive(Default)]
struct Lengths(Mutex<Vec<Option<u64>>>);
impl ProgressSink for Lengths {
    fn set_length(&self, total: Option<u64>) {
        self.0.lock().unwrap().push(total);
    }
}

/// The test's own store, read back bare after its own run: unpinned is
/// fine here, and what the literal table names in the SQL expect.
async fn count(raw: &Path, sql: Sql) -> i64 {
    let pool = datalib_pin::open_reader_on_main(&db_path_for(raw))
        .await
        .unwrap();
    let n: i64 = sql.query_scalar().fetch_one(&pool).await.unwrap();
    pool.close().await;
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn garmin_synth_playback_ingest_roundtrip() {
    let d = tempfile::tempdir().unwrap();
    let playback = d.path().join("playback");
    let raw = d.path().join("garmin").join("ingest");
    std::fs::create_dir_all(&raw).unwrap();

    let report = GarminSynth::new(spec_path()).synthesize(&playback).unwrap();
    // 3 account/device + 20 metrics × 15 days + 1 weight chunk + an
    // activity page for each of the two starts a listing takes + 2 ×
    // (detail + zip) + 5 item listings.
    assert_eq!(
        report.fixtures_written,
        3 + DAILY_METRICS.len() * 15 + 1 + 2 + 4 + 5
    );

    let api = GarminApi {
        since: Some("2369-04-01".into()),
        ..Default::default()
    };
    let s = run(&playback, &raw, &api).await;
    assert_eq!(s.errors, 0, "{}", s.line());
    assert_eq!(s.metrics, DAILY_METRICS.len());
    assert_eq!(s.days, DAILY_METRICS.len() * 15);
    assert_eq!(s.weigh_ins, 4);
    assert_eq!(s.activities_listed, 2);
    assert_eq!(s.activities_fetched, 2);
    assert_eq!(s.activity_files, 2);
    assert_eq!(s.devices, 1);
    assert_eq!(s.items, 4);
    assert_eq!(s.wellness_files, 0, "off by default");

    assert_eq!(
        count(&raw, test_sql!("SELECT COUNT(*) FROM garmin_account")).await,
        2
    );
    assert_eq!(
        count(&raw, test_sql!("SELECT COUNT(*) FROM garmin_daily")).await,
        (DAILY_METRICS.len() * 15) as i64,
        "every (metric, day) pair is a row, empty days included"
    );
    assert_eq!(
        count(
            &raw,
            test_sql!("SELECT COUNT(*) FROM garmin_daily WHERE json(payload) <> 'null'")
        )
        .await,
        5,
        "only the spec's days carry a payload"
    );
    assert_eq!(
        count(&raw, test_sql!("SELECT COUNT(*) FROM garmin_weigh_ins")).await,
        4
    );
    assert_eq!(
        count(
            &raw,
            test_sql!("SELECT COUNT(*) FROM garmin_weigh_ins WHERE weight_g = 77600.0 AND calendar_date = '2369-04-14'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &raw,
            test_sql!("SELECT COUNT(*) FROM garmin_activities WHERE activity_type = 'running'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &raw,
            test_sql!("SELECT COUNT(*) FROM garmin_activity_details")
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &raw,
            test_sql!("SELECT COUNT(*) FROM garmin_activity_files WHERE blake3 IS NOT NULL")
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &raw,
            test_sql!("SELECT COUNT(*) FROM garmin_items WHERE kind = 'gear'")
        )
        .await,
        1
    );
    assert_eq!(
        count(&raw, test_sql!("SELECT COUNT(*) FROM sync_scope_state")).await,
        0,
        "no walk keeps a cursor"
    );
    assert_eq!(
        count(
            &raw,
            test_sql!(
                "SELECT COUNT(*) FROM garmin_kept_values \
                 WHERE name = 'shared_hash_repair:garmin_activity_files' AND value = 'done'"
            )
        )
        .await,
        1,
        "the FIT edges' repair is recorded as done"
    );
    assert_eq!(
        count(
            &raw,
            test_sql!(
                "SELECT COUNT(*) FROM coverage \
             WHERE scope = 'activities' AND lo = '2369-04-01' AND hi = '2369-04-15'"
            )
        )
        .await,
        1,
        "the activity listing covered the window"
    );
    assert_eq!(
        count(
            &raw,
            test_sql!(
                "SELECT COUNT(*) FROM garmin_daily_bookkeeping WHERE held_version IS NOT NULL"
            )
        )
        .await,
        (DAILY_METRICS.len() * 15) as i64,
        "every day is held at the date it is final from"
    );
    assert_eq!(
        count(
            &raw,
            test_sql!(
                "SELECT COUNT(*) FROM garmin_daily_bookkeeping WHERE held_version = '2369-04-15'"
            )
        )
        .await,
        (DAILY_METRICS.len() * 8) as i64,
        "the 8th settles today; the 9th through the 15th are held as of today, until they settle"
    );

    // The FIT bytes are in the CAS, unzipped.
    {
        let cas = datalib_etl::blob_cas::BlobCas::open_reader(
            &datalib_etl::blob_cas::cas_path_for(&db_path_for(&raw)),
        )
        .await
        .unwrap();
        let pool = datalib_pin::open_reader_on_main(&db_path_for(&raw))
            .await
            .unwrap();
        let row =
            test_sql!("SELECT blake3 FROM garmin_activity_files WHERE owner_id = '17010414002'")
                .query()
                .fetch_one(&pool)
                .await
                .unwrap();
        let hash: String = row.get("blake3");
        pool.close().await;
        let obj = cas.get(&hash).await.unwrap().expect("blob present");
        assert_eq!(obj.bytes, b".FIT ride of 2369-04-14");
        cas.close().await;
    }

    // Second run: everything re-fetched inside the refresh window, and
    // nothing new to fetch beyond it.
    let lengths = Arc::new(Lengths::default());
    let s2 = run_with(&playback, &raw, &api, Progress::new(lengths.clone())).await;
    assert_eq!(s2.errors, 0, "{}", s2.line());
    assert_eq!(
        s2.activities_fetched, 0,
        "unchanged listings fetch no detail"
    );
    assert_eq!(s2.activity_files, 0, "a stored FIT file is not re-pulled");
    assert_eq!(
        s2.days,
        DAILY_METRICS.len() * 7,
        "refresh_days=7: the 8th, fetched on the 15th, has settled; the 9th through the 15th have not"
    );
    assert_eq!(
        lengths.0.lock().unwrap().first().copied().flatten(),
        Some(s2.days as u64),
        "the daily bar counts the days this run walks, not every day since `since`"
    );
    assert_eq!(
        count(&raw, test_sql!("SELECT COUNT(*) FROM garmin_weigh_ins")).await,
        4
    );

    // A weigh-in the range listing stops naming is pruned.
    let mut spec: serde_json::Value =
        serde_json::from_slice(&std::fs::read(spec_path()).unwrap()).unwrap();
    spec["weigh_ins"].as_array_mut().unwrap().pop();
    let edited = d.path().join("edited.json");
    std::fs::write(&edited, serde_json::to_vec(&spec).unwrap()).unwrap();
    GarminSynth::new(&edited).synthesize(&playback).unwrap();
    let s3 = run(&playback, &raw, &api).await;
    assert_eq!(s3.weigh_ins_pruned, 1, "{}", s3.line());
    assert_eq!(
        count(&raw, test_sql!("SELECT COUNT(*) FROM garmin_weigh_ins")).await,
        3
    );
}
