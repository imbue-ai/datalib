//! When a walk prunes. A listing that did not come back as an
//! enumeration — a wrapped object with no array inside, a 204/404/empty
//! body, a page walk that hit an error — leaves the stored rows alone
//! and leaves a `problems` row saying so; a phase that fails wholesale
//! leaves its row and the run stays green. The next run that lists
//! clears the row and prunes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_garmin::ingest::api::{base_url, req_get, req_get_bytes};
use datalib_etl_garmin::ingest::{db_path_for, fetch, FetchOptions, FetchSummary, RawDb};
use datalib_etl_garmin::synthesize::GarminSynth;
use datalib_etl_garmin_config::GarminApi;
use datalib_etl_web::http::HttpResponse;
use datalib_etl_web::playback;
use datalib_etl_web::retry::{self, RetryGuard};
use datalib_etl_web::synthesize::{write_fixture, Synthesizer};
use datalib_sql::{test_sql, Sql};
use serde_json::{json, Value};

/// The day every run but a `run_on` believes it is.
pub(crate) const TODAY: chrono::NaiveDate = match chrono::NaiveDate::from_ymd_opt(2369, 4, 15) {
    Some(d) => d,
    None => panic!("a real date"),
};

fn spec_path() -> PathBuf {
    let rel = "datalib/backend/etl/providers/garmin/tests/fixtures/garmin_tng/tng.json";
    if Path::new(rel).exists() {
        return PathBuf::from(rel);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/garmin_tng/tng.json")
}

pub(crate) struct Account {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) playback: PathBuf,
    raw: PathBuf,
    spec_file: PathBuf,
    pub(crate) spec: Value,
    pub(crate) api: GarminApi,
}

impl Account {
    pub(crate) fn tng() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let playback = dir.path().join("playback");
        let raw = dir.path().join("garmin").join("ingest");
        std::fs::create_dir_all(&raw).unwrap();
        let spec: Value = serde_json::from_slice(&std::fs::read(spec_path()).unwrap()).unwrap();
        let spec_file = dir.path().join("spec.json");
        let account = Self {
            dir,
            playback,
            raw,
            spec_file,
            spec,
            api: GarminApi {
                since: Some("2369-04-01".into()),
                ..Default::default()
            },
        };
        account.resynthesize();
        account
    }

    /// Rewrite every fixture from the (possibly edited) spec.
    pub(crate) fn resynthesize(&self) {
        std::fs::write(&self.spec_file, serde_json::to_vec(&self.spec).unwrap()).unwrap();
        GarminSynth::new(&self.spec_file)
            .synthesize(&self.playback)
            .unwrap();
    }

    /// Make one request answer differently from what the spec says.
    pub(crate) fn answer(&self, path: &str, resp: HttpResponse) {
        let req = req_get(&format!("{}{path}", base_url("garmin.com")));
        write_fixture(&self.playback, &req, &resp).unwrap();
    }

    /// As [`Self::answer`], for a file download.
    pub(crate) fn answer_bytes(&self, path: &str, resp: HttpResponse) {
        let req = req_get_bytes(&format!("{}{path}", base_url("garmin.com")));
        write_fixture(&self.playback, &req, &resp).unwrap();
    }

    pub(crate) async fn run(&self) -> FetchSummary {
        self.run_with(DownloadControl::default(), Progress::noop())
            .await
    }

    /// A run whose transport honours `control.stop`, as the step
    /// driver's retry scope makes it in production.
    pub(crate) async fn run_with(
        &self,
        control: DownloadControl,
        progress: Progress,
    ) -> FetchSummary {
        self.run_on_with(TODAY, control, progress).await
    }

    /// A run whose clock reads `today`.
    pub(crate) async fn run_on(&self, today: chrono::NaiveDate) -> FetchSummary {
        self.run_on_with(today, DownloadControl::default(), Progress::noop())
            .await
    }

    async fn run_on_with(
        &self,
        today: chrono::NaiveDate,
        control: DownloadControl,
        progress: Progress,
    ) -> FetchSummary {
        let db = RawDb::open(&db_path_for(&self.raw)).await.unwrap();
        let fast = std::time::Duration::from_millis(1);
        let guard = RetryGuard::new(
            std::time::Duration::from_secs(3600),
            100,
            fast,
            fast,
            control.stop.clone(),
        );
        let download = retry::scope(
            guard,
            fetch(FetchOptions {
                db: db.clone(),
                latchkey: Default::default(),
                api: self.api.clone(),
                today,
                progress,
                control,
                sealer: None,
                now: datalib_time::IsoOffsetTimestamp::now_local(),
            }),
        );
        let summary = playback::scope(&self.playback, download).await;
        db.commit_all("test").await.unwrap();
        db.close().await;
        summary.unwrap()
    }

    pub(crate) async fn count(&self, sql: Sql) -> i64 {
        let pool = datalib_pin::open_reader(&db_path_for(&self.raw))
            .await
            .unwrap();
        let n: i64 = sql.query_scalar().fetch_one(&pool).await.unwrap();
        pool.close().await;
        n
    }

    /// Every fetch-stage `problems` row, `scope_key → sample`.
    pub(crate) async fn problems(&self) -> BTreeMap<String, String> {
        let pool = datalib_pin::open_reader(&db_path_for(&self.raw))
            .await
            .unwrap();
        let rows: Vec<(String, String)> = test_sql!(
            "SELECT scope_key, sample FROM problems WHERE stage = 'fetch' ORDER BY scope_key"
        )
        .query_as()
        .fetch_all(&pool)
        .await
        .unwrap();
        pool.close().await;
        rows.into_iter().collect()
    }

    /// `(id, blake3)` pairs, as `sql` selects them.
    pub(crate) async fn pairs(&self, sql: Sql) -> Vec<(String, Option<String>)> {
        let pool = datalib_pin::open_reader(&db_path_for(&self.raw))
            .await
            .unwrap();
        let rows = sql.query_as().fetch_all(&pool).await.unwrap();
        pool.close().await;
        rows
    }

    /// One statement against the store, the way an earlier build would
    /// have left it.
    pub(crate) async fn exec(&self, sql: Sql) {
        let db = RawDb::open(&db_path_for(&self.raw)).await.unwrap();
        sql.query().execute(db.pool()).await.unwrap();
        db.commit_all("test").await.unwrap();
        db.close().await;
    }
}

pub(crate) fn status(code: u16, body: &str) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    HttpResponse {
        status: code,
        headers,
        body: body.as_bytes().to_vec(),
        duration_ms: 0,
    }
}

/// A 200 carrying `body` as a download.
pub(crate) fn bytes(body: &[u8]) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/zip".into());
    HttpResponse {
        status: 200,
        headers,
        body: body.to_vec(),
        duration_ms: 0,
    }
}

const BADGES: &str = "/badge-service/badge/earned";
const PERSONAL_RECORDS: &str = "/personalrecord-service/personalrecord/prs/jean-luc.picard";
const DEVICES: &str = "/device-service/deviceregistration/devices";

/// A 200 whose object wraps no array is not an enumeration: the badge
/// stays, and the run says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrapped_listing_with_no_array_does_not_prune() {
    let a = Account::tng();
    let s1 = a.run().await;
    assert_eq!(s1.errors, 0, "{}", s1.line());
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'badges'"
        ))
        .await,
        1
    );

    a.answer(
        BADGES,
        status(200, &json!({"status": "ok", "count": 0}).to_string()),
    );
    let s2 = a.run().await;
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'badges'"
        ))
        .await,
        1,
        "a listing with no array inside must not prune: {}",
        s2.line()
    );
    assert_eq!(s2.errors, 1, "{}", s2.line());
    let problems = a.problems().await;
    assert_eq!(
        problems.keys().collect::<Vec<_>>(),
        ["listing:badges"],
        "{problems:?}"
    );

    // The listing answers again: the row goes, and nothing is pruned
    // because nothing left.
    a.resynthesize();
    let s3 = a.run().await;
    assert_eq!(s3.errors, 0, "{}", s3.line());
    assert!(a.problems().await.is_empty());
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'badges'"
        ))
        .await,
        1
    );
}

/// A device or an item upstream listed with no id cannot be keyed on, so
/// it is not stored. That was a line in the log and nothing else. It is a
/// row until upstream lists it with an id, or no longer lists it.
#[tokio::test]
async fn a_listed_thing_with_no_id_is_a_row() {
    let parts = |problems: BTreeMap<String, String>| -> Vec<String> {
        problems
            .into_keys()
            .map(|key| key.rsplit_once(':').unwrap().0.to_string())
            .collect()
    };
    let a = Account::tng();
    a.run().await;
    assert!(a.problems().await.is_empty());

    let no_id = json!([{"productDisplayName": "Tricorder"}]).to_string();
    a.answer(DEVICES, status(200, &no_id));
    a.answer(BADGES, status(200, &no_id));
    let s = a.run().await;
    assert_eq!(s.errors, 0, "{}", s.line());
    assert_eq!(
        parts(a.problems().await),
        ["skipped:badges", "skipped:devices"]
    );

    a.resynthesize();
    a.run().await;
    assert!(a.problems().await.is_empty());

    // The listing starts a day back once the window is covered.
    let mut a = Account::tng();
    a.api.refresh_days = Some(1);
    a.run().await;
    a.answer(
        "/activitylist-service/activities/search/activities?start=0&limit=100&startDate=2369-04-14",
        status(200, &no_id),
    );
    a.run().await;
    assert_eq!(parts(a.problems().await), ["skipped:activities"]);
}

/// 204, 404 and an empty 200 body all reach the walk as "nothing", and
/// nothing is not an enumeration — for the account listings and for
/// the device registration alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listing_answering_nothing_does_not_prune() {
    let a = Account::tng();
    a.run().await;
    assert_eq!(
        a.count(test_sql!("SELECT COUNT(*) FROM garmin_devices"))
            .await,
        1
    );

    for (label, nothing) in [
        ("204", status(204, "")),
        ("404", status(404, r#"{"message": "not found"}"#)),
        ("empty 200", status(200, "")),
    ] {
        a.answer(PERSONAL_RECORDS, nothing.clone());
        a.answer(DEVICES, nothing);
        let s = a.run().await;
        assert_eq!(
            a.count(test_sql!(
                "SELECT COUNT(*) FROM garmin_items WHERE kind = 'personal_records'"
            ))
            .await,
            1,
            "{label}: a listing answering nothing must not prune: {}",
            s.line()
        );
        assert_eq!(
            a.count(test_sql!("SELECT COUNT(*) FROM garmin_devices"))
                .await,
            1,
            "{label}: a device listing answering nothing must not prune: {}",
            s.line()
        );
        assert_eq!(s.errors, 2, "{label}: {}", s.line());
        let problems = a.problems().await;
        assert_eq!(
            problems.keys().collect::<Vec<_>>(),
            ["listing:devices", "listing:personal_records"],
            "{label}: {problems:?}"
        );
        assert!(
            problems["listing:personal_records"].contains("nothing"),
            "{label}: the sample says what came back: {problems:?}"
        );
    }

    a.resynthesize();
    let s = a.run().await;
    assert_eq!(s.errors, 0, "{}", s.line());
    assert!(a.problems().await.is_empty());
}

/// A phase that fails wholesale — here the weight walk, whose table
/// refuses the write — is a `problems` row, not only a log line, and the
/// run still returns `Ok` so the other phases' work is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phase_that_fails_wholesale_is_a_problems_row_and_the_run_stays_green() {
    let a = Account::tng();
    a.run().await;
    assert_eq!(
        a.count(test_sql!("SELECT COUNT(*) FROM garmin_weigh_ins"))
            .await,
        4
    );

    a.exec(test_sql!(
        "CREATE TRIGGER no_weigh_ins BEFORE INSERT ON garmin_weigh_ins \
         BEGIN SELECT RAISE(ABORT, 'the scale is offline'); END"
    ))
    .await;
    let s = a.run().await;
    assert_eq!(s.errors, 1, "{}", s.line());
    assert_eq!(
        s.items,
        4,
        "the phases after the failed one still ran: {}",
        s.line()
    );
    assert_eq!(
        a.count(test_sql!("SELECT COUNT(*) FROM garmin_weigh_ins"))
            .await,
        4
    );
    let problems = a.problems().await;
    assert_eq!(
        problems.keys().collect::<Vec<_>>(),
        ["phase:weight"],
        "{problems:?}"
    );
    assert!(
        problems["phase:weight"].contains("garmin_weigh_ins"),
        "the sample carries the error: {problems:?}"
    );

    a.exec(test_sql!("DROP TRIGGER no_weigh_ins")).await;
    let s = a.run().await;
    assert_eq!(s.errors, 0, "{}", s.line());
    assert!(a.problems().await.is_empty());
}

/// A workout listing that stops mid-walk is not an enumeration: the
/// page that failed may have named the rows the first page did not. A
/// walk that reaches its end is, and prunes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_page_that_fails_does_not_prune_and_a_complete_walk_does() {
    use datalib_etl_garmin::ingest::{item_listing_path, ITEM_PAGE};
    let mut a = Account::tng();
    let workouts: Vec<Value> = (0..=ITEM_PAGE)
        .map(|i| json!({"workoutId": 4000 + i, "workoutName": format!("Drill {i}")}))
        .collect();
    a.spec["items"]["workouts"] = Value::Array(workouts);
    a.resynthesize();
    let s1 = a.run().await;
    assert_eq!(s1.errors, 0, "{}", s1.line());
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'workouts'"
        ))
        .await,
        (ITEM_PAGE + 1) as i64,
        "the walk reached the second page: {}",
        s1.line()
    );

    let page_two = item_listing_path("workouts", "jean-luc.picard", None, ITEM_PAGE).unwrap();
    a.answer(&page_two, status(500, "upstream fell over"));
    let s2 = a.run().await;
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'workouts'"
        ))
        .await,
        (ITEM_PAGE + 1) as i64,
        "a walk whose second page failed must not prune: {}",
        s2.line()
    );
    assert_eq!(s2.items_pruned, 0, "{}", s2.line());
    assert_eq!(s2.errors, 1, "{}", s2.line());
    let problems = a.problems().await;
    assert_eq!(
        problems.keys().collect::<Vec<_>>(),
        ["listing:workouts"],
        "{problems:?}"
    );
    assert!(
        problems["listing:workouts"].contains("offset 100"),
        "the sample names the page that failed: {problems:?}"
    );

    // An endpoint that ignores `start` answers the first page again:
    // the walk stops at the repeat, and prunes nothing.
    let first_page: Vec<Value> =
        a.spec["items"]["workouts"].as_array().unwrap()[..ITEM_PAGE].to_vec();
    a.answer(
        &page_two,
        status(200, &Value::Array(first_page).to_string()),
    );
    let s2b = a.run().await;
    assert_eq!(
        s2b.requests,
        s2.requests,
        "one repeat is enough to stop: {}",
        s2b.line()
    );
    assert_eq!(s2b.items_pruned, 0, "{}", s2b.line());
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'workouts'"
        ))
        .await,
        (ITEM_PAGE + 1) as i64,
        "a walk that saw the same page twice must not prune: {}",
        s2b.line()
    );
    assert!(
        a.problems().await["listing:workouts"].contains("repeated"),
        "{:?}",
        a.problems().await
    );

    // Upstream drops the last workout; the walk is one full page and
    // one empty page, reaches its end, and prunes the one that left.
    a.spec["items"]["workouts"].as_array_mut().unwrap().pop();
    a.resynthesize();
    let s3 = a.run().await;
    assert_eq!(s3.errors, 0, "{}", s3.line());
    assert_eq!(s3.items_pruned, 1, "{}", s3.line());
    assert_eq!(
        a.count(test_sql!(
            "SELECT COUNT(*) FROM garmin_items WHERE kind = 'workouts'"
        ))
        .await,
        ITEM_PAGE as i64
    );
    assert!(a.problems().await.is_empty());
}

/// User-settings feeds nothing else the run does, so a transient
/// failure on it costs that row only, which stays as the last run
/// stored it, and does not fail the whole step.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_settings_failure_is_a_listing_row_and_the_stored_row_stays() {
    let a = Account::tng();
    a.run().await;
    a.answer(
        "/userprofile-service/userprofile/user-settings",
        status(500, "upstream fell over"),
    );
    let s = a.run().await;
    assert_eq!(s.errors, 1, "{}", s.line());
    assert_eq!(s.items, 4, "the rest of the run went ahead: {}", s.line());
    assert_eq!(
        a.problems().await.keys().collect::<Vec<_>>(),
        ["listing:user_settings"]
    );
    assert_eq!(
        a.count(test_sql!("SELECT COUNT(*) FROM garmin_account WHERE id = 'user_settings' AND payload IS NOT NULL"))
            .await,
        1
    );

    a.resynthesize();
    let s = a.run().await;
    assert_eq!(s.errors, 0, "{}", s.line());
    assert!(a.problems().await.is_empty());
}

/// Gear is listed by the profile's `profileId`; an account without one
/// cannot list it, and says so rather than only logging it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gear_that_cannot_be_listed_is_a_listing_row() {
    let mut a = Account::tng();
    let profile = a.spec["social_profile"].as_object_mut().unwrap();
    profile.remove("profileId");
    profile.remove("id");
    a.resynthesize();
    let s = a.run().await;
    assert_eq!(s.items, 3, "{}", s.line());
    let problems = a.problems().await;
    assert_eq!(problems.keys().collect::<Vec<_>>(), ["listing:gear"]);
    assert!(
        problems["listing:gear"].contains("profileId"),
        "{problems:?}"
    );
}
