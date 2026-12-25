//! The download processor of the perseus source.

use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl::raw_layout::entities_db;
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use datalib_etl_perseus_config::PerseusConfig;

use crate::ingest::{folder, github, RawDb};

/// The ladder, then the files an earlier build kept beside where the store
/// is now.
pub async fn migrate(raw_dir: &Path) -> Result<()> {
    open(raw_dir).await?.close().await;
    Ok(())
}

async fn open(raw_dir: &Path) -> Result<RawDb> {
    let db = RawDb::open(&entities_db(raw_dir)).await?;
    match db.adopt_files_in(raw_dir).await {
        Ok(0) => {}
        Ok(files) => tracing::info!(files, "took in the TEI files an earlier build kept"),
        Err(e) => {
            db.close().await;
            return Err(e);
        }
    }
    Ok(db)
}

enum Origin {
    Github(Vec<String>),
    Folder(PathBuf),
}

/// One download processor when `github` or `fswalk` is set, none otherwise.
pub fn plan_ingest(ctx: PlanContext, config: PerseusConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    config.validate()?;
    let from = match (config.github, config.fswalk) {
        (Some(sync), _) => Origin::Github(sync.files),
        (None, Some(folder)) => Origin::Folder(folder.path()),
        (None, None) => return Ok(Vec::new()),
    };
    Ok(vec![Box::new(PerseusIngest {
        id: format!("perseus/{}/download", ctx.name),
        raw_path: config.common.raw_path().to_path_buf(),
        from,
    })])
}

struct PerseusIngest {
    id: String,
    raw_path: PathBuf,
    from: Origin,
}

#[async_trait]
impl DataProcessor for PerseusIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let db = open(&self.raw_path).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        ctx.run_store(pool, Some(cas_pool), |_| async {
            let s = match &self.from {
                Origin::Github(files) => {
                    github::fetch(github::GithubOptions {
                        db,
                        files: files.clone(),
                        now: ctx.now.to_string(),
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                    })
                    .await?
                }
                Origin::Folder(root) => {
                    folder::fetch(folder::FolderOptions {
                        db,
                        root: root.clone(),
                        cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?)
                            .await?,
                        now: ctx.now.to_string(),
                        progress: ctx.progress.clone(),
                    })
                    .await?
                }
            };
            Ok(format!(
                "fetched={} skipped={} failed={} bytes={}",
                s.fetched, s.skipped, s.failed, s.bytes,
            ))
        })
        .await
    }
}
