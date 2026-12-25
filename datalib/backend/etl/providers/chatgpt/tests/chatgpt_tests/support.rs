//! What the render tests share: a recorded API tree downloaded into a
//! store, and a store rendered as the render step renders it.

use std::path::Path;
use std::time::Duration;

use datalib_etl::blob_cas::step_of_tree;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_chatgpt::ingest::{db_path_for, fetch, FetchOptions, RawDb};
use datalib_etl_chatgpt::synthesize::ChatgptSynth;
use datalib_etl_chatgpt_render::organize::Chatgpt;
use datalib_etl_organize_replay::{self as organize_replay, Rendered};
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;

/// `api` synthesized into tapes and downloaded into a fresh store in `raw`.
pub async fn download(api: &Path, raw: &Path) {
    let tapes = tempfile::tempdir().unwrap();
    ChatgptSynth::new(api).synthesize(tapes.path()).unwrap();
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let download = fetch(FetchOptions {
        max_listing_pages: None,
        max_conversations_per_run: None,
        refetch_newest_conversations: None,
        wait_between_requests: Duration::ZERO,
        ..FetchOptions::new(db.clone())
    });
    playback::scope(tapes.path(), download).await.unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
}

/// Render the raw store in `raw`, a step's directory.
pub async fn rendered(raw: &Path) -> Rendered {
    let source = Chatgpt {
        source_id: "chatgpt_api".to_string(),
        files_in: step_of_tree(raw),
    };
    let made = organize_replay::rendered(&source, raw).await;
    made.expect("render")
}
