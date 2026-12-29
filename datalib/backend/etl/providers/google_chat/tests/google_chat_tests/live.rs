// Integration test runs under cargo-test (no MultiProgress / no
// indicatif bars). Exempt from the workspace-wide ban on direct
// stderr/stdout writes defined in clippy.toml.
#![allow(clippy::disallowed_macros)]

//! Live Google Chat download, and the check that a second run reads no
//! message.
//!
//! Not run by `bazel test`: every test here is named `live::<fn>`, and
//! the target skips that prefix. `bazel run
//! //datalib/backend/etl/providers/google_chat:google_chat_live` runs
//! exactly these, against the account latchkey holds for `google-chat`
//! (`GOOGLE_CHAT_TEST_ACCOUNT` names one when it holds several). It
//! copies `GOOGLE_CHAT_TEST_SPACES` (names, `spaces/<id>`s or links,
//! comma-separated; every space unless set) since
//! `GOOGLE_CHAT_TEST_SINCE`, a week unless set. The store is left on
//! disk, and its path printed, for inspection; nothing in it is printed
//! here but counts.

use datalib_etl_google_chat::ingest::{self, db_path_for, FetchSummary, RawDb};
use datalib_etl_google_chat_config::GoogleChatSync;
use datalib_etl_web::http::LatchkeySettings;
use datalib_time::IsoOffsetTimestamp;

async fn run(store: &std::path::Path, sync: &GoogleChatSync) -> FetchSummary {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let r = ingest::fetch(ingest::FetchOptions {
        latchkey: LatchkeySettings {
            account: std::env::var("GOOGLE_CHAT_TEST_ACCOUNT").ok(),
        },
        sync: sync.clone(),
        ..ingest::FetchOptions::new(db.clone(), IsoOffsetTimestamp::now_local())
    })
    .await;
    let sealed = datalib_etl::doltlite_raw::commit_run(db.pool(), "google_chat_live").await;
    db.close().await;
    sealed.expect("seal the raw store");
    r.expect("google_chat fetch")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sync_then_a_second_run_that_reads_no_message() {
    let since = std::env::var("GOOGLE_CHAT_TEST_SINCE").unwrap_or_else(|_| "-7d".to_string());
    let spaces: Option<Vec<String>> = std::env::var("GOOGLE_CHAT_TEST_SPACES")
        .ok()
        .map(|s| s.split(',').map(str::to_string).collect());
    let sync = GoogleChatSync {
        since: Some(since),
        spaces,
        ..Default::default()
    };
    let store = tempfile::TempDir::with_prefix("google-chat-live-")
        .unwrap()
        .keep();
    eprintln!("[test] store: {}", store.display());

    let first = run(&store, &sync).await;
    eprintln!("[test] first run: {}", first.line());
    assert!(first.spaces > 0, "{first:?}");

    let second = run(&store, &sync).await;
    eprintln!("[test] second run: {}", second.line());
    // A message that came in between the two runs fails this; run it again.
    assert_eq!(second.walked, 0, "{second:?}");
    assert_eq!(second.messages, 0, "{second:?}");
}
