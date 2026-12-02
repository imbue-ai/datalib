//! The TNG corpus's Granola fixture, synthesized and synced: the tapes
//! answer every request a first sync and a second at a later start make,
//! so `//tests/fixtures:ingested_tng` cannot miss one.

use std::path::{Path, PathBuf};

use datalib_etl::doltlite_raw::commit_run;
use datalib_etl_granola::ingest::{self, db_path_for, FetchSummary, RawDb};
use datalib_etl_granola::synthesize::GranolaSynth;
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;
use datalib_sql::{test_sql, Sql};

fn fixture() -> PathBuf {
    let rel = "datalib/backend/etl/providers/granola/tests/fixtures/granola_tng";
    if Path::new(rel).is_dir() {
        return PathBuf::from(rel);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/granola_tng")
}

async fn sync(store: &Path, tapes: &Path, now: &str) -> FetchSummary {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let r = playback::scope(
        tapes,
        ingest::fetch(ingest::FetchOptions {
            now: Some(datalib_time::parse_strict(now).unwrap()),
            ..ingest::FetchOptions::new(db.clone())
        }),
    )
    .await;
    commit_run(db.pool(), "test").await.unwrap();
    db.close().await;
    r.unwrap()
}

async fn ids(store: &Path, sql: Sql) -> Vec<String> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let v: Vec<String> = sql.query_scalar().fetch_all(db.pool()).await.unwrap();
    db.close().await;
    v
}

async fn problems(store: &Path) -> i64 {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let n: i64 = test_sql!("SELECT count(*) FROM problems")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    db.close().await;
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tng_fixture_answers_a_first_sync_and_a_later_one() {
    let d = tempfile::tempdir().unwrap();
    let tapes = d.path().join("tapes");
    let report = GranolaSynth::new(fixture()).synthesize(&tapes).unwrap();
    // The account, the listing, four meetings, four transcript pages.
    assert_eq!(report.fixtures_written, 10);

    let store = d.path().join("store");
    let s = sync(&store, &tapes, "2369-04-15T00:00:00+00:00").await;
    assert_eq!(
        (s.pages, s.listed, s.owed, s.fetched, s.failed),
        (1, 4, 4, 4, 0),
        "{s:?}"
    );
    // The account, one listing, four meetings, four transcript pages.
    assert_eq!(s.requests, 10, "{s:?}");
    assert_eq!(problems(&store).await, 0);
    assert_eq!(
        ids(&store, test_sql!("SELECT id FROM meetings ORDER BY id")).await,
        [
            "not_1701briefing01",
            "not_1701engineer01",
            "not_1701readyroom1",
            "not_1701tenforward"
        ]
    );
    assert_eq!(
        ids(&store, test_sql!("SELECT id FROM transcripts ORDER BY id")).await,
        ["not_1701briefing01", "not_1701tenforward"],
        "a deleted transcript and one never recorded have no row"
    );

    let again = sync(&store, &tapes, "2369-04-15T00:05:00+00:00").await;
    assert_eq!(
        (again.pages, again.listed, again.owed, again.requests),
        (1, 4, 0, 2),
        "{again:?}"
    );
    assert_eq!(problems(&store).await, 0);
}

/// The live golden pins its clock months before the account's meetings,
/// and a listing that ended at the run's clock found none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_pinned_before_every_meeting_still_lists_them() {
    let d = tempfile::tempdir().unwrap();
    let tapes = d.path().join("tapes");
    GranolaSynth::new(fixture()).synthesize(&tapes).unwrap();
    let store = d.path().join("store");
    let s = sync(&store, &tapes, "2300-01-01T00:00:00+00:00").await;
    assert_eq!((s.listed, s.fetched, s.failed), (4, 4, 0), "{s:?}");
}
