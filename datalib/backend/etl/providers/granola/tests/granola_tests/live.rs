// Integration test runs under cargo-test (no MultiProgress / no
// indicatif bars). Exempt from the workspace-wide ban on direct
// stderr/stdout writes defined in clippy.toml.
#![allow(clippy::disallowed_macros)]

//! Live Granola download, and the check that a second run owes nothing.
//!
//! Not run by `bazel test`: every test here is named `live::<fn>`, and
//! the target skips that prefix. `bazel run
//! //datalib/backend/etl/providers/granola:granola_live` runs exactly
//! these, against the account latchkey holds for `granola-mcp`
//! (`GRANOLA_TEST_ACCOUNT` names one when it holds several). The store
//! is left on disk, and its path printed, for inspection; nothing in it
//! is printed here but counts.

use datalib_etl_granola::ingest::{self, db_path_for, FetchSummary, RawDb};
use datalib_etl_granola_config::GranolaSync;
use datalib_etl_web::http::LatchkeySettings;

async fn run(store: &std::path::Path, sync: &GranolaSync) -> FetchSummary {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let r = ingest::fetch(ingest::FetchOptions {
        latchkey: LatchkeySettings {
            account: std::env::var("GRANOLA_TEST_ACCOUNT").ok(),
        },
        sync: sync.clone(),
        ..ingest::FetchOptions::new(db.clone())
    })
    .await;
    let sealed = datalib_etl::doltlite_raw::commit_run(db.pool(), "granola_live").await;
    db.close().await;
    sealed.expect("seal the raw store");
    r.expect("granola fetch")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_sync_then_a_second_run_that_fetches_nothing() {
    let sync = GranolaSync {
        since: std::env::var("GRANOLA_TEST_SINCE").ok(),
        workspace_notes: false,
    };
    let store = tempfile::TempDir::with_prefix("granola-live-")
        .unwrap()
        .keep();
    eprintln!("[test] store: {}", store.display());

    let first = run(&store, &sync).await;
    eprintln!("[test] first run: {}", first.line());
    assert!(first.pages > 0, "{first:?}");
    assert_eq!(first.failed, 0, "{first:?}");
    assert_eq!(first.fetched, first.owed, "{first:?}");

    let second = run(&store, &sync).await;
    eprintln!("[test] second run: {}", second.line());
    assert_eq!(second.owed, 0, "{second:?}");
    assert_eq!(second.fetched, 0, "{second:?}");
}
