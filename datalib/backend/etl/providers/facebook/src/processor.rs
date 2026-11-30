//! The download step for the `facebook` source: its planner and the
//! `DataProcessor` it plans.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_facebook_config::FacebookConfig;

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    // The keys of what an older build stored, so a document naming one
    // finds its bytes.
    let synced = match db.cas() {
        Some(cas) => {
            datalib_etl::blob_cas::sync_refs(
                db.pool(),
                cas.pool(),
                ingest::schema_raw::EDGES,
                datalib_etl::blob_cas::Since::Everything,
            )
            .await
        }
        None => Ok(0),
    };
    db.close().await;
    synced?;
    Ok(())
}

pub fn plan_ingest(
    ctx: PlanContext,
    config: FacebookConfig,
) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let export = config
        .export
        .as_ref()
        .ok_or_else(|| anyhow!("facebook source {name} missing `export.path`"))?;
    Ok(vec![Box::new(FacebookIngest {
        id: format!("facebook/{name}/download"),
        raw_path,
        input_path: export.path(),
    })])
}

/// Facebook's ingest processor. Owns its raw doltlite store end to end.
struct FacebookIngest {
    id: String,
    raw_path: PathBuf,
    input_path: PathBuf,
}

#[async_trait]
impl DataProcessor for FacebookIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().map(|cas| cas.pool().clone()));
        ctx.run_store(
            pool,
            cas_pool.map(|pool| datalib_etl::blob_cas::CasPool {
                pool,
                edges: crate::ingest::schema_raw::EDGES,
            }),
            |_| async {
                let s = ingest::fetch(ingest::FetchOptions {
                    db,
                    input_path: self.input_path.clone(),
                    progress: ctx.progress.clone(),
                    control: ctx.control.clone(),
                })
                .await?;
                Ok(format!(
                    "files={} rows={} removed={} parse_errors={} media_stored={} media_known={} \
                 media_missing={} media_edges_removed={}",
                    s.files,
                    s.rows,
                    s.removed,
                    s.parse_errors,
                    s.media_stored,
                    s.media_known,
                    s.media_missing,
                    s.media_edges_removed,
                ))
            },
        )
        .await
    }
}
