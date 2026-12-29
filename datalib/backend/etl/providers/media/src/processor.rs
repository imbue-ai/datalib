//! The download `DataProcessor` for the `media` source.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl::raw_layout;
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use datalib_etl_media_config::{MediaConfig, WhenDeletedUpstream};

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

pub fn plan_ingest(ctx: PlanContext, config: MediaConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    config.validate()?;
    let name = ctx.name;
    let root = config
        .fswalk
        .as_ref()
        .ok_or_else(|| anyhow!("media source {name} missing `fswalk.path`"))?
        .path();
    Ok(vec![Box::new(MediaIngest {
        id: format!("media/{name}/download"),
        raw_path: config.common.raw_path().to_path_buf(),
        root,
        ignore: config.ignore,
        max_bytes: config.max_bytes,
        payload_max_bytes: config.payload_max_bytes,
        playlists: config.playlists,
        skip_dataless: config.skip_dataless,
        when_deleted: config.when_deleted_upstream,
    })])
}

struct MediaIngest {
    id: String,
    raw_path: PathBuf,
    root: PathBuf,
    ignore: Vec<String>,
    max_bytes: Option<u64>,
    payload_max_bytes: Option<u64>,
    playlists: bool,
    skip_dataless: bool,
    when_deleted: WhenDeletedUpstream,
}

#[async_trait]
impl DataProcessor for MediaIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = raw_layout::entities_db(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        ctx.run_store(db.pool().clone(), None, |_| async {
            let s = ingest::fetch(ingest::FetchOptions {
                db,
                source_id: ctx.name.to_string(),
                root: self.root.clone(),
                cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?).await?,
                ignore: self.ignore.clone(),
                max_bytes: self.max_bytes,
                payload_max_bytes: self.payload_max_bytes,
                playlists: self.playlists,
                skip_dataless: self.skip_dataless,
                when_deleted: self.when_deleted,
                now: ctx.now.to_string(),
                progress: ctx.progress.clone(),
            })
            .await?;
            // `payload_skipped` and `dataless_skipped` are in the summary
            // deliberately: both are silent-by-nature behaviors, and a
            // number in the step's own output is what makes "why is every
            // payload_blake3 NULL?" answerable without a code read.
            Ok(format!(
                "files={} items={} audio={} images={} videos={} hashed={} reused={} \
                 payload_hashed={} payload_skipped={} playlists={} entries={} entries_in_tree={} \
                 hls_skipped={} dataless_skipped={} too_large={} removed={} items_removed={} \
                 kept_deleted_upstream={} errors={}",
                s.files_seen,
                s.items,
                s.audio,
                s.images,
                s.videos,
                s.hashed,
                s.reused,
                s.payload_hashed,
                s.payload_skipped,
                s.playlists,
                s.playlist_entries,
                s.playlist_entries_in_tree,
                s.hls_skipped,
                s.dataless_skipped,
                s.too_large,
                s.removed,
                s.items_removed,
                s.kept_deleted,
                s.errors,
            ))
        })
        .await
    }
}
