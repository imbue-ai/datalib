//! What the render tests share: a recorded API tree downloaded into a
//! store and read back as the render step reads it.

use std::path::Path;
use std::time::Duration;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_chatgpt::ingest::{db_path_for, fetch, FetchOptions, RawDb};
use datalib_etl_chatgpt::synthesize::ChatgptSynth;
use datalib_etl_chatgpt_render::render::parse::{parse, ParsedChatGPTApi};
use datalib_etl_render::inputs::RawRange;
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;

/// `api` synthesized into tapes, downloaded into a fresh store, and
/// parsed from that store. Render reads attachment bytes from the store
/// as it goes, so the store's directory must outlive the render.
pub async fn parse_through_store(api: &Path) -> (tempfile::TempDir, ParsedChatGPTApi) {
    let d = tempfile::tempdir().unwrap();
    let (tapes, out) = (d.path().join("playback"), d.path().join("out"));
    ChatgptSynth::new(api).synthesize(&tapes).unwrap();
    let db = RawDb::open(&db_path_for(&out)).await.unwrap();
    let download = fetch(FetchOptions {
        max_listing_pages: None,
        max_conversations_per_run: None,
        refetch_newest_conversations: None,
        wait_between_requests: Duration::ZERO,
        ..FetchOptions::new(db.clone())
    });
    playback::scope(&tapes, download).await.unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    let parsed = parse(&out, RawRange::cold()).unwrap();
    (d, parsed)
}
