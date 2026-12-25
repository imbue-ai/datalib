//! What the playback tests share: a tape of TNG pull requests served
//! request by request, one download into a store, and the store read
//! back.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use datalib_etl::event_store::{diff_and_save, make_record};
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_forge_ingest_common::Bounds;
use datalib_etl_github::ingest::{
    db_path_for, fetch, FetchOptions, FetchSummary, RawDb, ENTITY_PR, ENTITY_SELF,
};
use datalib_etl_github::synthesize::GithubSynth;
use datalib_etl_web::http::{fixture_key, HttpRequest, HttpService};
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;
use datalib_sql::{sql_id, test_sql, Sql};
use serde_json::{json, Map, Value};

pub const REPO: &str = "enterprise-d/holodeck";
/// The top of what a run at the TNG clock covers, as search takes it:
/// where the next run's search starts.
pub const SINCE: &str = "2369-04-15";

pub fn resumed() -> Bounds {
    Bounds {
        lo: Some(SINCE.to_string()),
        hi: None,
    }
}

/// A playback tree for an account on PRs `prs` of [`REPO`], none with
/// comments, captured at the TNG clock — so it also answers the searches
/// a run resumed from that moment sends, with nothing.
pub fn tape(dir: &Path, prs: &[u64]) -> PathBuf {
    let api = dir.join("events");
    fs::create_dir_all(&api).unwrap();
    let mut k = Map::new();
    k.insert("user_id".into(), json!(17010001));
    let mut me = make_record(k, json!({"id": 17010001, "login": "jlpicard"}));
    me["_recorded_at"] = json!(crate::tng_now().to_rfc3339_secs());
    diff_and_save(&api, ENTITY_SELF, &[me], &HashMap::new(), |r| r.to_string()).unwrap();
    for num in prs {
        let mut k = Map::new();
        k.insert("repo_full_name".into(), json!(REPO));
        k.insert("pr_number".into(), json!(num));
        let pr = make_record(
            k,
            json!({"id": 1_701_000 + num, "number": num, "title": "Safety protocols", "state": "open"}),
        );
        diff_and_save(&api, ENTITY_PR, &[pr], &HashMap::new(), |r| r.to_string()).unwrap();
    }
    let pb = dir.join("playback");
    GithubSynth::new(&api).synthesize(&pb).unwrap();
    pb
}

pub fn tape_of(pb: &Path, url: &str) -> PathBuf {
    let path = pb
        .join("github")
        .join(fixture_key(&HttpRequest::get(HttpService::Github, url)));
    assert!(
        path.is_file(),
        "no tape for {url}; if the request shape changed, this test would \
         stage nothing and pass for the wrong reason"
    );
    path
}

pub async fn run(
    out: &Path,
    pb: &Path,
    tweak: impl FnOnce(FetchOptions) -> FetchOptions,
) -> Result<FetchSummary, String> {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let opts = FetchOptions {
        refresh_window_days: 0,
        ..FetchOptions::new(db.clone(), crate::tng_now())
    };
    let summary = playback::scope(pb, fetch(tweak(opts)))
        .await
        .map_err(|e| format!("{e:#}"));
    // As the processor does: a run that fails commits nothing, and the
    // next open of the store drops what it wrote.
    if summary.is_ok() {
        db.commit_all("test").await.unwrap();
    }
    db.close().await;
    summary
}

pub async fn query(out: &Path, sql: Sql) -> Vec<(String, String)> {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let rows = sql.query_as().fetch_all(db.pool()).await.unwrap();
    db.close().await;
    rows
}

pub async fn problems(out: &Path) -> Vec<(String, String)> {
    query(
        out,
        test_sql!("SELECT scope_key, severity FROM problems ORDER BY scope_key"),
    )
    .await
}

/// `(scope, hi)` of every span the searches have covered.
pub async fn coverage(out: &Path) -> Vec<(String, String)> {
    query(
        out,
        test_sql!("SELECT scope, hi FROM coverage ORDER BY scope"),
    )
    .await
}

/// `(id, updated_at)` of every PR the searches have listed.
pub async fn listed(out: &Path) -> Vec<(String, Option<String>)> {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let rows = test_sql!("SELECT id, version FROM listed_change_requests ORDER BY id")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    rows
}

/// What upstream said of each row of `table`, by its id.
pub async fn payloads(out: &Path, table: &str) -> Vec<Value> {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    // Audited: `table` is a table name a test wrote.
    let sql = format!("SELECT json(payload) FROM {table} ORDER BY id");
    let rows: Vec<String> = Sql::dynamic(sql_id!("github_tests.list_payloads"), sql)
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    let says = rows.iter().map(|row| serde_json::from_str(row).unwrap());
    says.collect()
}

pub async fn stored_prs(out: &Path) -> Vec<u64> {
    let says = payloads(out, "pull_requests").await;
    says.iter().filter_map(|p| p["number"].as_u64()).collect()
}

pub fn row(key: &str, severity: &str) -> (String, String) {
    (key.to_string(), severity.to_string())
}
