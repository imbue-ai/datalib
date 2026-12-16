//! End-to-end synth → playback → download round-trip.

use std::collections::HashMap;
use std::fs;
use std::time::Duration;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_chatgpt::ingest::{
    db::block_on_load_all, db::db_path_for, fetch, FetchOptions, RawDb,
};
use datalib_etl_chatgpt::synthesize::ChatgptSynth;
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;
use serde_json::{json, Value};
use tempfile::tempdir;

fn write_json(path: &std::path::Path, v: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(v).unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chatgpt_synth_playback_extract_roundtrip() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_snapshot");
    let playback = d.path().join("playback");
    let out_db = d.path().join("out_snapshot.doltlite_db");

    write_json(
        &api.join("me.json"),
        &json!({"id": "u-1", "email": "x@y.test"}),
    );
    let listing = json!([
        {"id": "c-a", "update_time": 1.0, "title": "A"},
        {"id": "c-b", "update_time": 2.0, "title": "B"},
    ]);
    write_json(&api.join("conversations.json"), &listing);
    write_json(
        &api.join("conversations/c-a.json"),
        &json!({"id": "c-a", "mapping": {"n1": {"id": "n1"}}, "title": "A"}),
    );
    write_json(
        &api.join("conversations/c-b.json"),
        &json!({"id": "c-b", "mapping": {}, "title": "B"}),
    );

    let report = ChatgptSynth::new(&api).synthesize(&playback).unwrap();
    // me + 1 listing page + 1 terminator + the empty archived listing
    // + 2 conv = 6
    assert_eq!(report.fixtures_written, 6);

    // Open here and close before the store is read back: the file
    // takes one writer at a time.
    let db = RawDb::open(&db_path_for(&out_db)).await.unwrap();
    let download = fetch(FetchOptions {
        max_listing_pages: None,
        max_conversations_per_run: None,
        refetch_newest_conversations: None,
        wait_between_requests: Duration::ZERO,
        conv_uuids: Vec::new(),
        ..FetchOptions::new(db.clone())
    });
    let summary = playback::scope(&playback, download).await;
    db.commit_all("test").await.unwrap();
    db.close().await;
    let summary = summary.unwrap();
    assert_eq!(summary.fetched, 2);
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.listing, 2);

    // Verify what landed in the DB matches the input snapshot.
    let raw = block_on_load_all(&db_path_for(&out_db)).expect("load db");
    let me = raw.account.expect("the account");
    assert_eq!(me["id"], "u-1");
    assert_eq!(me["email"], "x@y.test");

    let by_id: HashMap<String, Value> = raw
        .conversations
        .into_iter()
        .map(|c| (c.id, c.payload))
        .collect();
    for id in ["c-a", "c-b"] {
        let want: Value = serde_json::from_slice(
            &fs::read(api.join(format!("conversations/{id}.json"))).unwrap(),
        )
        .unwrap();
        // Payload is the raw upstream response, with no `_fetched_at` or
        // `_listing_update_time` key added to the body.
        let got = by_id.get(id).expect("conv in db");
        assert_eq!(got, &want, "{id} body mismatch");
    }
}
