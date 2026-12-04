//! The download `DataProcessor` for the `file_inventory` source.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl::raw_layout;
use datalib_etl_file_inventory_config::FileInventoryConfig;
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

pub fn plan_ingest(
    ctx: PlanContext,
    config: FileInventoryConfig,
) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let root = config
        .fswalk
        .as_ref()
        .ok_or_else(|| anyhow!("file_inventory source {name} missing `fswalk.path`"))?
        .path();
    Ok(vec![Box::new(FileInventoryIngest {
        id: format!("file_inventory/{name}/download"),
        raw_path,
        root,
        source_id: name,
        stamp: config.stamp,
    })])
}

/// file_inventory's download processor. Owns its raw doltlite store end to end (open,
/// scan the tree, then commit and close through `run_store`).
struct FileInventoryIngest {
    id: String,
    raw_path: PathBuf,
    root: PathBuf,
    source_id: String,
    stamp: bool,
}

#[async_trait]
impl DataProcessor for FileInventoryIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = raw_layout::entities_db(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        ctx.run_store(db.pool().clone(), None, |_| async {
            // The fingerprint cache is host state, so it lives in this
            // machine's cache directory — never in the data root, which may
            // be synced or copied between machines.
            let cache = FingerprintCache::open(&fingerprint_cache::default_cache_path()?).await?;
            tracing::info!(
                event = "file_inventory_cache_open",
                path = %cache.path().display(),
                "reading this host's fingerprint cache from {}",
                cache.path().display()
            );
            let s = ingest::fetch(ingest::FetchOptions {
                db,
                source_id: self.source_id.clone(),
                root: self.root.clone(),
                // Only the `file_inventory` CLI picks a branch (`--branch`);
                // the download step writes the branch the store opened on.
                target_doltlite_branch: None,
                cache,
                no_stamp: !self.stamp,
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
                now: ctx.run_now()?,
            })
            .await?;
            Ok(format!(
                "entries={} files_hashed={} files_reused={} dirs={} symlinks={} stamped={} \
                 errors={} cache_read={} cache_wrote={} cache_forgot={} cache_bytes={}",
                s.entries_scanned,
                s.files_hashed,
                s.files_reused,
                s.dirs,
                s.symlinks,
                s.stamped_directories,
                s.errors,
                s.cache_entries_loaded,
                s.cache_entries_written,
                s.cache_entries_deleted,
                ingest::human_growth(s.cache_bytes_before, s.cache_bytes_after),
            ))
        })
        .await
    }
}
