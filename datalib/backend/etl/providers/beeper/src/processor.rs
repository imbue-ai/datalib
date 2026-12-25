//! The download `DataProcessor` for the `beeper` source: present when
//! `texts` is configured. The render processor lives in `datalib_etl_beeper_render`.

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl::run_problems;
use datalib_etl_beeper_config::{BeeperConfig, BeeperSync};

use crate::history;
use crate::ingest::{self, RawDb};

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

pub fn plan_ingest(ctx: PlanContext, config: BeeperConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    Ok(config
        .texts
        .map(|sync| -> Box<dyn DataProcessor> {
            Box::new(BeeperIngest {
                id: format!("beeper/{}/download", ctx.name),
                raw_path: config.common.raw_path().to_path_buf(),
                sync,
            })
        })
        .into_iter()
        .collect())
}

/// Owns its raw doltlite store end to end: open, register the interrupt
/// hook, mirror, commit + close via `run_store`.
struct BeeperIngest {
    id: String,
    raw_path: PathBuf,
    sync: BeeperSync,
}

#[async_trait]
impl DataProcessor for BeeperIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let beeper_dir = self
            .sync
            .path()
            .unwrap_or_else(ingest::default_beeper_data_dir);
        // Checked before the store is opened: opening creates it, and the
        // render step and the `--prepare` run then read it as published.
        let index_db = beeper_dir.join("index.db");
        if !index_db.is_file() {
            anyhow::bail!(
                "no index.db at {}: is Beeper Texts installed, and has it run once? \
                 `texts.path` names another data directory",
                index_db.display()
            );
        }
        let db = RawDb::open(&datalib_etl::doltlite_raw::db_path_for(&self.raw_path)).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        let db = &db;
        let index_db = &index_db;
        ctx.run_store(pool.clone(), Some(cas_pool), |_| async move {
            run_problems::collecting(
                &pool,
                &ctx.control.stop,
                &ctx.run_now()?,
                |found| async move {
                    // Before the copy, so what it makes Beeper fetch is in the
                    // `index.db` the mirror reads. Its failure costs this pass
                    // alone: the copy still runs.
                    let history = if self.sync.fetch_history {
                        let pass = async {
                            let api = history::api_for(&self.sync, |var| std::env::var(var).ok())?;
                            history::fetch(
                                index_db,
                                db,
                                &api,
                                ctx.progress,
                                &found,
                                &ctx.control.stop,
                            )
                            .await
                        };
                        found.run_phase("history", pass).await
                    } else {
                        None
                    };
                    let summary =
                        ingest::fetch(&beeper_dir, db, self.sync.media, ctx.progress, &found)
                            .await?;
                    Ok(match history {
                        Some(h) => format!("{} {}", summary.summary(), h.summary()),
                        None => summary.summary(),
                    })
                },
            )
            .await
        })
        .await
    }
}
