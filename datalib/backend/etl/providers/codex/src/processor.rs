//! The download step for the `codex` source: its planner and the
//! [`DataProcessor`] it plans.

use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_codex_config::{CodexConfig, DEFAULT_CODEX_HOME};

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    // The keys of what an older build stored, so a document naming one
    // finds its bytes.
    let synced = datalib_etl::blob_cas::sync_refs(
        db.pool(),
        db.cas().pool(),
        datalib_etl_agent_sessions::blobs::EDGES,
        datalib_etl::blob_cas::Since::Everything,
    )
    .await;
    db.close().await;
    synced?;
    Ok(())
}

pub fn plan_ingest(ctx: PlanContext, config: CodexConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let input_path = config
        .sessions
        .ok_or_else(|| anyhow!("codex source {name} missing its `sessions` table"))?
        .path_or(DEFAULT_CODEX_HOME);
    Ok(vec![Box::new(CodexIngest {
        id: format!("codex/{name}/ingest"),
        raw_path,
        input_path,
    })])
}

struct CodexIngest {
    id: String,
    raw_path: PathBuf,
    input_path: PathBuf,
}

#[async_trait]
impl DataProcessor for CodexIngest {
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
                edges: datalib_etl_agent_sessions::blobs::EDGES,
            }),
            |_| async {
                let s = ingest::fetch(ingest::FetchOptions {
                    cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?)
                        .await?,
                    db,
                    input_path: self.input_path.clone(),
                    progress: ctx.progress.clone(),
                    control: ctx.control.clone(),
                })
                .await?;
                Ok(s.line())
            },
        )
        .await
    }
}
