//! The download `DataProcessor` for the yolink source; the render one is
//! in `datalib_etl_yolink_render`.
//! The source owns its raw store (open/commit/checkpoint); the step's
//! ingest driver (`datalib_step/lib/src/ingest.rs`) only calls `run`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_yolink_config::{YolinkConfig, YolinkSync};

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

/// One download processor when `api` is set, none otherwise.
pub fn plan_ingest(ctx: PlanContext, config: YolinkConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let mut procs: Vec<Box<dyn DataProcessor>> = Vec::new();
    if let Some(sync) = config.api {
        procs.push(Box::new(YolinkIngest {
            id: format!("yolink/{name}/download"),
            raw_path,
            sync,
        }));
    }
    Ok(procs)
}

struct YolinkIngest {
    id: String,
    raw_path: PathBuf,
    sync: YolinkSync,
}

#[async_trait]
impl DataProcessor for YolinkIngest {
    fn id(&self) -> &str {
        &self.id
    }

    /// Every write is an upsert of whole rows and a window's coverage
    /// lands with its readings, so between checkpoints the store is the
    /// previous snapshot plus whole windows this run fetched.
    fn streams_output(&self) -> bool {
        true
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let pool = db.pool().clone();
        ctx.run_store(pool, None, |sealer| async {
            let now_ms = datalib_time::parse_strict(ctx.now)
                .with_context(|| format!("yolink: run stamp {:?}", ctx.now))?
                .inner()
                .timestamp_millis();
            let s = ingest::fetch(ingest::FetchOptions {
                db,
                sync: self.sync.clone(),
                now_ms,
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
                now: ctx.run_now()?,
                sealer: Some(sealer),
            })
            .await?;
            Ok(format!(
                "devices={} windows={} windows_failed={} readings={} errors={} requests={}",
                s.devices, s.windows, s.windows_failed, s.readings, s.errors, s.requests,
            ))
        })
        .await
    }
}
