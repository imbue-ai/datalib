//! GitLab synth → playback → download round-trip.

use std::collections::HashMap;
use std::fs;
use std::time::Duration;

use datalib_etl::event_store::{diff_and_save, make_record};
use datalib_etl_gitlab::ingest::{
    db_path_for, fetch, FetchOptions, RawDb, ENTITY_DISCUSSION, ENTITY_MR, ENTITY_SELF,
};
use datalib_etl_gitlab::synthesize::GitlabSynth;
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
async fn gitlab_synth_playback_extract_roundtrip() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_events");
    let playback = d.path().join("playback");
    let out_db = d.path().join("out.doltlite_db");
    fs::create_dir_all(&api).unwrap();

    let mut k = Map::new();
    k.insert("user_id".into(), json!(7));
    write_event(
        &api,
        ENTITY_SELF,
        k,
        json!({"id": 7, "username": "tt", "web_url": "https://gitlab.com/tt"}),
    );

    let proj = "ns/proj";
    let iid: u64 = 12;
    let mr_raw = json!({
        "id": 1_701_000 + iid,
        "iid": iid,
        "web_url": format!("https://gitlab.com/{proj}/-/merge_requests/{iid}"),
        "state": "opened",
        "source_branch": "feat",
        "target_branch": "main",
    });
    let mut k = Map::new();
    k.insert("project_full_path".into(), json!(proj));
    k.insert("mr_iid".into(), json!(iid));
    write_event(&api, ENTITY_MR, k, mr_raw.clone());

    let disc_raw = json!({"id": "abc", "individual_note": false, "notes": [{"updated_at": "2025-01-01T00:00:00Z"}]});
    let mut k = Map::new();
    k.insert("project_full_path".into(), json!(proj));
    k.insert("mr_iid".into(), json!(iid));
    k.insert("discussion_id".into(), json!("abc"));
    write_event(&api, ENTITY_DISCUSSION, k, disc_raw.clone());

    let report = GitlabSynth::new(&api).synthesize(&playback).unwrap();
    // 1 user + 3 scopes + 3 resumed ones + 1 MR detail + 1 discussions
    assert_eq!(report.fixtures_written, 9);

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
    // Seal on the same handle, the way the download step's
    // `RawStoreSession::finish` does.
    datalib_etl::doltlite_raw::commit_run(db.pool(), "test: gitlab download")
        .await
        .expect("seal the raw store");
    db.close().await;
    let summary = summary.unwrap();
    assert_eq!(summary.new_mrs, 1);
    assert_eq!(summary.new_discussions, 1);

    let held = |table| payloads(&out_db, table);
    let me = held("account").await;
    assert_eq!(
        (&me[0]["id"], &me[0]["username"]),
        (&json!(7), &json!("tt"))
    );
    assert_eq!(held("merge_requests").await, [mr_raw]);
    assert_eq!(held("discussions").await, [disc_raw]);
}
