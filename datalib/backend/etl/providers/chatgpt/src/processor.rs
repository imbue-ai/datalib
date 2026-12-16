//! The `DataProcessor`s of the `chatgpt` source: the live API
//! walk and the export ingest, writing one raw store.

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_chatgpt_config::{ChatgptApiSync, ChatgptConfig, WhenDeletedUpstream};
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use datalib_etl_web::http::LatchkeySettings;

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

/// The ingest step's processors, in order: the export, then the API
/// walk. Alone, the export is the account, pruned to; beside `api` it
/// fills in only what the store has never held, and the API run decides
/// the rest.
pub fn plan_ingest(ctx: PlanContext, config: ChatgptConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let export = config.export.map(|e| e.path());
    let when_deleted_upstream = config.when_deleted_upstream;
    let mut procs: Vec<Box<dyn DataProcessor>> = Vec::new();
    if let Some(input_path) = &export {
        procs.push(Box::new(ChatgptExportIngest {
            id: format!("chatgpt/{name}/export"),
            raw_path: raw_path.clone(),
            input_path: input_path.clone(),
            reading: if config.api.is_some() {
                ingest::export::Reading::FillGaps
            } else {
                ingest::export::Reading::Snapshot
            },
            when_deleted_upstream,
        }));
    }
    if let Some(sync) = config.api {
        procs.push(Box::new(ChatgptIngest {
            id: format!("chatgpt/{name}/download"),
            raw_path,
            sync,
            latchkey: config.latchkey_settings,
            export,
            when_deleted_upstream,
        }));
    }
    Ok(procs)
}

struct ChatgptIngest {
    id: String,
    raw_path: PathBuf,
    sync: ChatgptApiSync,
    /// Which latchkey identity to authenticate as, forwarded whole from
    /// the source's `latchkey_settings:` block.
    latchkey: LatchkeySettings,
    export: Option<PathBuf>,
    when_deleted_upstream: WhenDeletedUpstream,
}

#[async_trait]
impl DataProcessor for ChatgptIngest {
    fn id(&self) -> &str {
        &self.id
    }

    /// Upserts conversations a flush at a time and prunes to the
    /// enumeration it just walked. Between checkpoints the store is therefore the previous
    /// snapshot plus whatever this run has fetched — a superset, never a
    /// gap — so a consumer reading one sees stale rows at worst, and the
    /// prune's deletions reach it through the same diff on its next run.
    /// The one shape that would break that, a truncate before the refill,
    /// never happens inside a run: a reset is its own committed step.
    fn streams_output(&self) -> bool {
        true
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        let since = match &self.sync.since {
            Some(s) => Some(datalib_time::TimeBound::absolute(
                s,
                &datalib_time::parse_strict(ctx.now)?,
            )?),
            None => None,
        };
        ctx.run_store(pool, Some(cas_pool), |sealer| async move {
            let s = ingest::fetch(ingest::FetchOptions {
                db: db.clone(),
                latchkey: self.latchkey.clone(),
                max_listing_pages: self.sync.max_listing_pages.map(|v| v as usize),
                max_conversations_per_run: self.sync.max_conversations_per_run.map(|v| v as usize),
                refetch_newest_conversations: self
                    .sync
                    .refetch_newest_conversations
                    .map(|v| v as usize),
                wait_between_requests: self.sync.wait_between_requests(),
                since,
                conv_uuids: self.sync.conv_uuids.clone(),
                now: Some(ctx.now.to_string()),
                export: self.export.clone(),
                when_deleted_upstream: self.when_deleted_upstream,
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
                sealer: Some(sealer.clone()),
            })
            .await?;
            let line = format!(
                "fetched={} skipped={} out_of_scope={} errors={} listing={} pruned={} \
                 kept_deleted_upstream={} blobs_from_export={} requests={}",
                s.fetched,
                s.skipped,
                s.out_of_scope,
                s.errors,
                s.listing,
                s.pruned,
                s.kept_deleted_upstream,
                s.blobs_from_export,
                s.requests,
            );
            let media = datalib_etl_web::remote_media::fetch_allowed::<
                ingest::schema_raw::ChatgptRemoteMediaRow,
            >(
                datalib_etl_web::remote_media::Options::of_run(
                    db.pool(),
                    db.cas(),
                    ctx,
                    &ctx.allows(),
                    Some(&sealer),
                )?,
                |id| Some(crate::ids::conversation(ctx.name, id).uuid),
            )
            .await?;
            Ok(format!("{line} {}", media.line()))
        })
        .await
    }
}

/// The export ingest: a data export on disk becomes rows in the same
/// raw store the API download writes.
struct ChatgptExportIngest {
    id: String,
    raw_path: PathBuf,
    input_path: PathBuf,
    reading: ingest::export::Reading,
    when_deleted_upstream: WhenDeletedUpstream,
}

#[async_trait]
impl DataProcessor for ChatgptExportIngest {
    fn id(&self) -> &str {
        &self.id
    }

    /// Filling gaps only adds rows, so the store is never less than the
    /// last seal; a snapshot prunes, and says it does not stream. The
    /// step streams only if every processor in it does.
    fn streams_output(&self) -> bool {
        self.reading == ingest::export::Reading::FillGaps
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        ctx.run_store(pool, Some(cas_pool), |_| async {
            let s = ingest::export::ingest(ingest::export::IngestOptions {
                db: db.clone(),
                input_path: self.input_path.clone(),
                reading: self.reading,
                when_deleted_upstream: self.when_deleted_upstream,
                cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?).await?,
                now: ctx.now.to_string(),
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
            })
            .await?;
            if s.export_unchanged {
                return Ok("export unchanged since it was last read".to_string());
            }
            let line = format!(
                "conversations={} unchanged={} pruned={} kept_deleted_upstream={} new_blobs={} \
                 skipped_blobs={} not_in_export={}",
                s.conversations,
                s.unchanged,
                s.pruned,
                s.kept_deleted_upstream,
                s.new_blobs,
                s.skipped_blobs,
                s.not_in_export,
            );
            let media = datalib_etl_web::remote_media::fetch_allowed::<
                ingest::schema_raw::ChatgptRemoteMediaRow,
            >(
                datalib_etl_web::remote_media::Options::of_run(
                    db.pool(),
                    db.cas(),
                    ctx,
                    &ctx.allows(),
                    None,
                )?,
                |id| Some(crate::ids::conversation(ctx.name, id).uuid),
            )
            .await?;
            Ok(format!("{line} {}", media.line()))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(toml: &str) -> Vec<(String, bool)> {
        let mut config: ChatgptConfig = toml::from_str(toml).unwrap();
        config.common.resolve_paths("/tng/ingest".into());
        let ctx = PlanContext { name: "tng".into() };
        plan_ingest(ctx, config)
            .unwrap()
            .iter()
            .map(|p| (p.id().to_string(), p.streams_output()))
            .collect()
    }

    /// Beside `api` the export runs first and only fills gaps, which
    /// streams; a snapshot after the API, or in place of gap-filling,
    /// would prune what the API had just fetched.
    #[test]
    fn beside_api_the_export_fills_gaps_first() {
        let export = "[export]\npath = \"~/chatgpt-export.zip\"\n";
        assert_eq!(
            planned(&format!("api = {{}}\n{export}")),
            [
                ("chatgpt/tng/export".to_string(), true),
                ("chatgpt/tng/download".to_string(), true),
            ]
        );
        assert_eq!(
            planned(export),
            [("chatgpt/tng/export".to_string(), false)],
            "alone, a snapshot that prunes"
        );
    }
}
