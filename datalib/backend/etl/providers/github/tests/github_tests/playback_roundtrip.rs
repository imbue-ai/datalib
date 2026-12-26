//! End-to-end synth → playback → download round-trip for GitHub.

use std::collections::HashMap;
use std::fs;
use std::time::Duration;

use datalib_etl::event_store::{diff_and_save, make_record};
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_github::ingest::{
    db_path_for, fetch, FetchOptions, RawDb, ENTITY_ISSUE_COMMENT, ENTITY_PR, ENTITY_PR_REVIEW,
    ENTITY_PR_REVIEW_COMMENT, ENTITY_SELF,
};
use datalib_etl_github::synthesize::GithubSynth;
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;
use serde_json::{json, Map, Value};
use tempfile::tempdir;

use crate::support::payloads;

fn write_event(api: &std::path::Path, entity: &str, key: Map<String, Value>, raw: Value) {
    let rec = make_record(key, raw);
    diff_and_save(api, entity, &[rec], &HashMap::new(), |r| r.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_synth_playback_extract_roundtrip() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_events");
    let playback = d.path().join("playback");
    let out_db = d.path().join("out.doltlite_db");
    fs::create_dir_all(&api).unwrap();

    let mut k = Map::new();
    k.insert("user_id".into(), json!(42));
    write_event(
        &api,
        ENTITY_SELF,
        k,
        json!({"id": 42, "login": "octocat", "html_url": "https://github.com/octocat"}),
    );

    let repo = "octocat/hello";
    let num = 7u64;
    let pr_raw = json!({
        "id": 1_701_000 + num,
        "number": num,
        "title": "T",
        "state": "open",
        "html_url": format!("https://github.com/{repo}/pull/{num}"),
        "head": {"sha": "abc", "ref": "br"},
        "base": {"sha": "def", "ref": "main"},
    });
    let mut k = Map::new();
    k.insert("repo_full_name".into(), json!(repo));
    k.insert("pr_number".into(), json!(num));
    write_event(&api, ENTITY_PR, k, pr_raw.clone());

    let ic_raw = json!({"id": 101, "body": "hi", "user": {"login": "alice"}});
    let mut k = Map::new();
    k.insert("repo_full_name".into(), json!(repo));
    k.insert("pr_number".into(), json!(num));
    k.insert("comment_id".into(), json!(101));
    write_event(&api, ENTITY_ISSUE_COMMENT, k, ic_raw.clone());

    let rev_raw = json!({"id": 202, "state": "APPROVED", "user": {"login": "bob"}});
    let mut k = Map::new();
    k.insert("repo_full_name".into(), json!(repo));
    k.insert("pr_number".into(), json!(num));
    k.insert("review_id".into(), json!(202));
    write_event(&api, ENTITY_PR_REVIEW, k, rev_raw.clone());

    let rc_raw = json!({"id": 303, "body": "nit", "user": {"login": "carol"}, "path": "x.rs"});
    let mut k = Map::new();
    k.insert("repo_full_name".into(), json!(repo));
    k.insert("pr_number".into(), json!(num));
    k.insert("comment_id".into(), json!(303));
    write_event(&api, ENTITY_PR_REVIEW_COMMENT, k, rc_raw.clone());

    let report = GithubSynth::new(&api).synthesize(&playback).unwrap();
    // 1 user + 3 scope searches + 3 resumed ones + 1 PR detail + 3 list
    // endpoints = 11
    assert_eq!(report.fixtures_written, 11);

    // The test owns the store: one connection for the download and the
    // assertions both, because the file takes one writer at a time.
    let db = RawDb::open(&db_path_for(&out_db)).await.unwrap();
    let download = fetch(FetchOptions {
        full_sync: true,
        refresh_window_days: 0,
        sleep_between: Duration::ZERO,
        ..FetchOptions::new(db.clone(), crate::tng_now())
    });
    let summary = playback::scope(&playback, download).await;
    db.commit_all("test").await.unwrap();
    db.close().await;
    let summary = summary.unwrap();
    assert_eq!(summary.new_prs, 1);
    assert_eq!(summary.new_issue_comments, 1);
    assert_eq!(summary.new_reviews, 1);
    assert_eq!(summary.new_review_comments, 1);

    let held = |table| payloads(&out_db, table);
    let me = held("account").await;
    assert_eq!(
        (&me[0]["id"], &me[0]["login"]),
        (&json!(42), &json!("octocat"))
    );
    assert_eq!(held("pull_requests").await, [pr_raw]);
    assert_eq!(held("issue_comments").await, [ic_raw]);
    assert_eq!(held("pr_reviews").await, [rev_raw]);
    assert_eq!(held("pr_review_comments").await, [rc_raw]);
}
