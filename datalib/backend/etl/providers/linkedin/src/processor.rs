//! The `DataProcessor`s for the `linkedin` source.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_linkedin_config::LinkedinConfig;

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

/// One download processor, always: it ingests the export CSVs.
pub fn plan_ingest(
    ctx: PlanContext,
    config: LinkedinConfig,
) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let export = config
        .export
        .as_ref()
        .ok_or_else(|| anyhow!("linkedin source {name} missing `export.path`"))?;
    Ok(vec![Box::new(LinkedinIngest {
        id: format!("linkedin/{name}/download"),
        raw_path,
        input_path: export.path(),
    })])
}

/// LinkedIn's download processor. Owns its raw doltlite store end to end.
struct LinkedinIngest {
    id: String,
    raw_path: PathBuf,
    input_path: PathBuf,
}

#[async_trait]
impl DataProcessor for LinkedinIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let pool = db.pool().clone();
        ctx.run_store(pool, None, |_| async {
            let s = ingest::fetch(ingest::FetchOptions {
                db,
                input_path: self.input_path.clone(),
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
                now: ctx.run_now()?,
            })
            .await?;
            Ok(format!(
                "files={} rows={} parse_errors={}",
                s.files, s.rows, s.parse_errors,
            ))
        })
        .await
    }
}
