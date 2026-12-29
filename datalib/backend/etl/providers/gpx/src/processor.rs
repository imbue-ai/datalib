//! The download `DataProcessor`s for the `gpx` source.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl::raw_layout;
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use datalib_etl_files::in_place::Folder;
use datalib_etl_gpx_config::{GpxConfig, WhenDeletedUpstream};

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

pub fn plan_ingest(ctx: PlanContext, config: GpxConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    config.validate()?;
    let name = ctx.name;
    let root = config
        .fswalk
        .as_ref()
        .ok_or_else(|| anyhow!("gpx source {name} missing `fswalk.path`"))?
        .path();
    Ok(vec![Box::new(GpxIngest {
        id: format!("gpx/{name}/download"),
        raw_path: config.common.raw_path().to_path_buf(),
        root,
        ignore: config.ignore,
        max_bytes: config.max_bytes,
        when_deleted: config.when_deleted_upstream,
    })])
}

struct GpxIngest {
    id: String,
    raw_path: PathBuf,
    root: PathBuf,
    ignore: Vec<String>,
    max_bytes: Option<u64>,
    when_deleted: WhenDeletedUpstream,
}

#[async_trait]
impl DataProcessor for GpxIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = raw_layout::entities_db(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        ctx.run_store(pool, Some(cas_pool), |sealer| async move {
            let folder = Folder {
                source_id: ctx.name.to_string(),
                root: self.root.clone(),
                ignore: self.ignore.clone(),
                max_bytes: self.max_bytes,
                when_deleted: self.when_deleted,
                cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?).await?,
                progress: ctx.progress.clone(),
            };
            let s = ingest::fetch(&db, &folder, ctx.now).await?;
            let said = s.to_string();
            sealer.forget_once_sealed(s.unneeded);
            Ok(said)
        })
        .await
    }
}
