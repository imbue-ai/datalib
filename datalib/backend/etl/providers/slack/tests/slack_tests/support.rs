//! What the playback tests share: a scratch tree, serving it, one download
//! into a store, and reading the store back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::pages::PageSize;
use datalib_etl_slack::ingest::{
    block_on_load_all, db_path_for, fetch, FetchOptions, FetchSummary, RawDb,
};
use datalib_etl_slack::recorded::{record_auth, record_conversations, record_users, CHANNEL_TYPES};
use datalib_etl_slack::synthesize::SlackSynth;
use datalib_etl_slack_render::render::render::render_store;
use datalib_etl_slack_render::render::{open, Shared};
use datalib_etl_web::download_params::DownloadParams;
use datalib_etl_web::playback;
use datalib_etl_web::retry::{self, RetryGuard};
use datalib_etl_web::synthesize::Synthesizer;
use datalib_sql::test_sql;
use serde_json::{json, Value};
use tempfile::TempDir;

/// Recorded calls go under `api`, are synthesized into `playback`, and
/// the download writes its store under `out`.
pub struct Tree {
    _dir: TempDir,
    pub api: PathBuf,
    pub playback: PathBuf,
    pub out: PathBuf,
}

impl Tree {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            api: dir.path().join("input_raw"),
            playback: dir.path().join("playback"),
            out: dir.path().join("out_raw"),
            _dir: dir,
        }
    }

    /// Synthesizes what was recorded into the tape. Returns how many
    /// fixtures that made.
    pub fn serve(&self) -> usize {
        serve(&self.api, &self.playback)
    }
}

pub fn serve(api: &Path, playback: &Path) -> usize {
    let report = SlackSynth::new(api).synthesize(playback).unwrap();
    report.fixtures_written
}

/// One download into `out` against the tape at `playback`, every channel
/// from the default `since`, no refresh window and no media, with
/// `adjust` applied on top. The store
/// is opened here and closed before anything reads it back: the file takes
/// one writer at a time.
pub async fn fetch_into(
    playback: &Path,
    out: &Path,
    adjust: impl FnOnce(FetchOptions) -> FetchOptions,
) -> anyhow::Result<FetchSummary> {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let download = fetch(adjust(FetchOptions {
        refresh_window_days: 0,
        members_only: false,
        media: false,
        ..FetchOptions::new(db.clone())
    }));
    let summary = playback::scope(playback, download).await;
    db.commit_all("test").await.unwrap();
    db.close().await;
    summary
}

/// Runs `download` as a source whose `download_params` allow one request
/// at a time, `stop` being the flag the download reads.
pub async fn one_at_a_time<F: std::future::Future>(stop: StopFlag, download: F) -> F::Output {
    let params = DownloadParams {
        maximum_requests_at_once: Some(1),
        ..Default::default()
    };
    retry::scope(RetryGuard::from_params(&params, stop), download).await
}

/// Alice, alone in `#general` (`C1`): the listing calls of a one-channel
/// workspace, its history left to the test.
pub fn record_general(api: &Path) {
    record_auth(api).unwrap();
    record_conversations(
        api,
        CHANNEL_TYPES,
        json!([{"id": "C1", "name": "general", "is_member": true}]),
    )
    .unwrap();
    record_users(api, json!([{"id": "U1", "name": "alice"}])).unwrap();
}

/// `coverage_checked`, by conversation.
pub async fn checked_at(out: &Path) -> BTreeMap<String, jiff::Timestamp> {
    let reader = datalib_pin::open_reader_on_main(&db_path_for(out))
        .await
        .unwrap();
    let rows: Vec<(String, String)> =
        test_sql!("SELECT scope, checked_at_utc FROM coverage_checked")
            .query_as()
            .fetch_all(&reader)
            .await
            .unwrap();
    reader.close().await;
    rows.into_iter()
        .map(|(scope, at)| {
            let channel = scope.strip_prefix("history:").expect("a history scope");
            (channel.to_string(), at.parse().unwrap())
        })
        .collect()
}

pub fn msg(ts: &str, text: &str) -> Value {
    json!({"ts": ts, "user": "U1", "text": text})
}

pub fn stored_ts(out: &Path) -> Vec<String> {
    let raw = block_on_load_all(&db_path_for(out)).expect("load db");
    let mut ts: Vec<String> = raw.messages.iter().map(|m| m.ts.clone()).collect();
    ts.sort();
    ts
}

pub fn channels_with_messages(out: &Path) -> BTreeSet<String> {
    let raw = block_on_load_all(&db_path_for(out)).expect("load db");
    raw.messages.iter().map(|m| m.channel_id.clone()).collect()
}

/// The checked-in capture, or where `SLACK_FIXTURE_DIR` points.
pub fn first_capture() -> PathBuf {
    match std::env::var("SLACK_FIXTURE_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/slack_api"),
    }
}

/// [`first_capture`] downloaded into a store as the repo's fixture
/// pipeline downloads it, then rendered from that store in one page, as
/// source `slack_api`: every document, and what every thread looked up.
pub async fn render_first_capture() -> (Vec<RenderedDocument>, Shared) {
    let mut tree = Tree::new();
    // The render names a file by the step whose store holds it, which it
    // reads from the store's path: `<group>/<step>`.
    tree.out = tree.out.join("slack_api").join("ingest");
    serve(&first_capture(), &tree.playback);
    fetch_into(&tree.playback, &tree.out, |o| FetchOptions {
        members_only: true,
        dms: true,
        ..o
    })
    .await
    .unwrap();
    let store = open(&tree.out, RawRange::cold())
        .unwrap()
        .expect("a committed store");
    let mut docs = Vec::new();
    render_store(
        &store,
        "slack_api",
        PageSize::DEFAULT,
        &Progress::noop(),
        &mut |doc| {
            docs.push(doc);
            Ok(())
        },
        &mut |_| Ok(()),
    )
    .unwrap();
    let shared = store.shared.clone();
    store.close();
    (docs, shared)
}
