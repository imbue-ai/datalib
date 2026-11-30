//! The `DataProcessor`s for the `google_takeout` source. File-backed:
//! download walks the Takeout at `export.path`, unpacked or zipped, and lands the
//! opted-in feeds into a provider-owned doltlite raw store, which
//! `datalib_etl_google_takeout_render` renders. The source owns its raw
//! store (open/commit/checkpoint); the step's ingest driver
//! (`datalib_step/lib/src/ingest.rs`) only calls `run`.

use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_google_takeout_config::{GoogleTakeoutConfig, GoogleTakeoutSync};

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    // The keys of what an older build stored, so a document naming one
    // finds its bytes.
    let synced = datalib_etl::blob_cas::sync_refs(
        db.pool(),
        db.cas().pool(),
        ingest::schema_raw::EDGES,
        datalib_etl::blob_cas::Since::Everything,
    )
    .await;
    db.close().await;
    synced?;
    Ok(())
}

pub fn plan_ingest(
    ctx: PlanContext,
    config: GoogleTakeoutConfig,
) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let export = config
        .export
        .ok_or_else(|| anyhow!("google_takeout source {name} missing `export.path`"))?;
    Ok(vec![Box::new(GoogleTakeoutIngest {
        id: format!("google_takeout/{name}/download"),
        raw_path,
        input_path: export.path(),
        sync: sync_flags(export),
    })])
}

fn sync_flags(s: GoogleTakeoutSync) -> ingest::SyncFlags {
    ingest::SyncFlags {
        maps_reviews: s.maps_reviews,
        maps_saved_places: s.maps_saved_places,
        maps_photos: s.maps_photos,
        youtube_watch_history: s.youtube_watch_history,
        youtube_subscriptions: s.youtube_subscriptions,
        google_chat: s.google_chat,
        gemini_apps: s.gemini_apps,
        google_voice: s.google_voice,
        google_voice_include_spam: s.google_voice_include_spam,
        maps_saved_lists: s.maps_saved_lists,
        my_maps: s.my_maps,
        play_books: s.play_books,
    }
}

struct GoogleTakeoutIngest {
    id: String,
    raw_path: PathBuf,
    input_path: PathBuf,
    sync: ingest::SyncFlags,
}

#[async_trait]
impl DataProcessor for GoogleTakeoutIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        ctx.run_store(
            pool,
            Some(datalib_etl::blob_cas::CasPool {
                pool: cas_pool,
                edges: crate::ingest::schema_raw::EDGES,
            }),
            |_| async {
                let s = ingest::fetch(ingest::FetchOptions {
                    cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?)
                        .await?,
                    db,
                    input_path: self.input_path.clone(),
                    sync: self.sync.clone(),
                    progress: ctx.progress.clone(),
                    control: ctx.control.clone(),
                })
                .await?;
                Ok(format!(
                    "maps(reviews={} saved={} photos={}) youtube(watch={} subs={}) \
                     chat(groups={} users={} messages={}) gemini(activity={}) \
                     blobs={} removed={} files_removed={} feeds_failed={} \
                     archives={} unpacked={}",
                    s.maps_reviews,
                    s.maps_saved_places,
                    s.maps_photos,
                    s.youtube_watch_history,
                    s.youtube_subscriptions,
                    s.chat_groups,
                    s.chat_users,
                    s.chat_messages,
                    s.gemini_activity,
                    s.blobs_stored,
                    s.removed,
                    s.files_removed,
                    s.feeds_failed,
                    s.archives,
                    s.unpacked,
                ))
            },
        )
        .await
    }
}
