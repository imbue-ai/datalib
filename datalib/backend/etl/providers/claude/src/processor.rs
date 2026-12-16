//! The `DataProcessor`s for the `claude` source: the live API
//! walk and the export ingest, writing one raw store.

use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_claude_config::{ClaudeApiSync, ClaudeConfig, WhenDeletedUpstream};
use datalib_etl_web::http::LatchkeySettings;

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

/// The ingest step: `api` walks claude.ai, `export` ingests an unpacked
/// bulk export from its `path`. `validate` has already refused both.
pub fn plan_ingest(ctx: PlanContext, config: ClaudeConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let when_deleted_upstream = config.when_deleted_upstream;
    let mut procs: Vec<Box<dyn DataProcessor>> = Vec::new();
    if let Some(sync) = config.api {
        procs.push(Box::new(ClaudeIngest {
            id: format!("claude/{name}/download"),
            raw_path,
            sync,
            latchkey: config.latchkey_settings.clone(),
            when_deleted_upstream,
        }));
    } else if let Some(export) = config.export {
        procs.push(Box::new(ClaudeExportIngest {
            id: format!("claude/{name}/download"),
            raw_path,
            input_path: export.path(),
            when_deleted_upstream,
        }));
    }
    Ok(procs)
}

struct ClaudeIngest {
    id: String,
    raw_path: PathBuf,
    sync: ClaudeApiSync,
    /// Which latchkey identity to authenticate as, forwarded whole from
    /// the source's `latchkey_settings:` block.
    latchkey: LatchkeySettings,
    when_deleted_upstream: WhenDeletedUpstream,
}

#[async_trait]
impl DataProcessor for ClaudeIngest {
    fn id(&self) -> &str {
        &self.id
    }

    /// Seals after each flush of conversations or files, and prunes only
    /// what the listing walk said is gone. So between checkpoints the
    /// store is the previous snapshot plus whatever this run has fetched --
    /// a superset, never a gap. A reset is its own committed step, not a
    /// truncate inside a run.
    fn streams_output(&self) -> bool {
        true
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        // The CAS goes in too. claude stores attachment bytes in a sibling
        // file, so a checkpoint that sealed only the entities store would
        // publish a message naming blobs no reader can resolve yet.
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
                // users.json is expected alongside the raw store (playback seeds it).
                export_dir: Some(self.raw_path.clone()),
                refetch_newest_conversations: self
                    .sync
                    .refetch_newest_conversations
                    .map(|v| v as usize),
                max_conversations_per_run: self.sync.max_conversations_per_run.map(|v| v as usize),
                wait_between_requests: self.sync.wait_between_requests(),
                since,
                conv_uuids: self.sync.conv_uuids.clone(),
                projects: self.sync.projects,
                project_uuids: self.sync.project_uuids.clone(),
                cowork: self.sync.cowork,
                cowork_session_ids: self.sync.cowork_session_ids.clone(),
                when_deleted_upstream: self.when_deleted_upstream,
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
                sealer: Some(sealer.clone()),
                now: Some(ctx.now.to_string()),
            })
            .await?;
            let line = format!(
                "fetched={} skipped={} out_of_scope={} errors={} non_chat_orgs={} forbidden_orgs={} \
             pruned={} kept_deleted_upstream={} total={} projects={} projects_skipped={} project_docs={} \
             project_docs_skipped={} cowork={} cowork_skipped={} cowork_as_chats={} \
             cowork_pruned={} \
             requests={} forbidden_retry_attempts={} forbidden_retry_recoveries={}",
                s.fetched,
                s.skipped,
                s.out_of_scope,
                s.errors,
                s.non_chat_orgs,
                s.forbidden_orgs,
                s.pruned,
                s.kept_deleted_upstream,
                s.total,
                s.projects_fetched,
                s.projects_skipped,
                s.project_docs_fetched,
                s.project_docs_skipped,
                s.cowork_fetched,
                s.cowork_skipped,
                s.cowork_as_chats,
                s.cowork_pruned,
                s.requests,
                s.forbidden_retry_attempts,
                s.forbidden_retry_recoveries,
            );
            let media = datalib_etl_web::remote_media::fetch_allowed::<ingest::schema_raw::ClaudeRemoteMediaRow>(
                datalib_etl_web::remote_media::Options::of_run(db.pool(), db.cas(), ctx, &ctx.allows(), Some(&sealer))?,
                |id| Some(crate::ids::conversation(ctx.name, id).uuid),
            )
            .await?;
            Ok(format!("{line} {}", media.line()))
        })
        .await
    }
}

/// The export ingest: an unpacked bulk export on disk becomes rows in
/// the same raw store the API downloader writes.
struct ClaudeExportIngest {
    id: String,
    raw_path: PathBuf,
    input_path: PathBuf,
    when_deleted_upstream: WhenDeletedUpstream,
}

#[async_trait]
impl DataProcessor for ClaudeExportIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let entity_db = ingest::db_path_for(&self.raw_path);
        let db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        ctx.run_store(pool, Some(cas_pool), |_| async {
            let s = ingest::export::ingest(ingest::export::IngestOptions {
                db: db.clone(),
                input_path: self.input_path.clone(),
                // The run-pinned `now`, so every bookkeeping stamp this
                // ingest writes agrees with the rest of the run.
                now: ctx.now.to_string(),
                when_deleted_upstream: self.when_deleted_upstream,
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
            })
            .await?;
            let line = format!(
                "users={} conversations={} projects={} project_docs={} pruned={} \
                 kept_deleted_upstream={}",
                s.users,
                s.conversations,
                s.projects,
                s.project_docs,
                s.pruned,
                s.kept_deleted_upstream,
            );
            let media = datalib_etl_web::remote_media::fetch_allowed::<
                ingest::schema_raw::ClaudeRemoteMediaRow,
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
