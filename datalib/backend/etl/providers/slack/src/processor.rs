//! The `DataProcessor`s for the slack source (download + render).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_slack_config::{Scope, SlackApiSync, SlackConfig};
use datalib_etl_web::http::LatchkeySettings;
use datalib_etl_web::owed_files::SizeLimit;
use datalib_etl_web::remote_media::{self, Options};

use crate::ingest::schema_raw::CustomEmojiImageRow;

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

/// The ingest step's processor: present iff `api`.
pub fn plan_ingest(ctx: PlanContext, config: SlackConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let blob_size_limit_bytes = config.common.blob_size_limit_bytes;
    let event_tape_enabled = config.common.event_tape_enabled();
    let latchkey = config.latchkey_settings.clone();
    let mut procs: Vec<Box<dyn DataProcessor>> = Vec::new();
    if let Some(sync) = config.api {
        procs.push(Box::new(SlackIngest {
            id: format!("slack/{name}/download"),
            raw_path,
            sync,
            blob_size_limit_bytes,
            event_tape_enabled,
            latchkey,
        }));
    }
    Ok(procs)
}

struct SlackIngest {
    id: String,
    raw_path: PathBuf,
    sync: SlackApiSync,
    blob_size_limit_bytes: Option<u64>,
    event_tape_enabled: bool,
    /// Which latchkey identity to authenticate as, forwarded whole from
    /// the source's `latchkey_settings:` block.
    latchkey: LatchkeySettings,
}

#[async_trait]
impl DataProcessor for SlackIngest {
    fn id(&self) -> &str {
        &self.id
    }

    /// Seals at checkpoints while the walk writes, so render can start
    /// before the run ends (INGEST.md § "One transaction between two seals").
    fn streams_output(&self) -> bool {
        true
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let run_at = datalib_time::parse_strict(ctx.now)
            .with_context(|| format!("slack: run stamp {:?}", ctx.now))?;
        let now = run_at.inner().with_timezone(&chrono::Utc);
        let since = match &self.sync.since {
            Some(s) => datalib_time::TimeBound::absolute(s, &run_at)?,
            None => ingest::DEFAULT_SINCE.into(),
        };
        let entity_db = ingest::db_path_for(&self.raw_path);
        let mut db = ingest::RawDb::open(&entity_db).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        // Slack owns its wire-event tape: mirror every upsert to JSONL when the
        // resolved shared config leaves it enabled.
        if self.event_tape_enabled {
            let tape = Arc::new(datalib_etl::event_tape::EventTape::new(
                datalib_etl::raw_layout::events_dir(&self.raw_path),
            ));
            tracing::info!(
                source = %ctx.name,
                events_dir = %tape.dir().display(),
                "event tape enabled — mirroring upserts to JSONL",
            );
            db.attach_event_tape(tape);
        }
        let store = db.clone();
        ctx.run_store(pool, Some(cas_pool), |sealer| async move {
            let s = ingest::fetch(ingest::FetchOptions {
                sealer: Some(sealer.clone()),
                db,
                channels: self.sync.channels.clone(),
                since,
                refresh_window_days: self
                    .sync
                    .refresh_window_days
                    .unwrap_or(ingest::DEFAULT_REFRESH_WINDOW_DAYS),
                refresh_every_minutes: self
                    .sync
                    .refresh_every_minutes
                    .unwrap_or(ingest::DEFAULT_REFRESH_EVERY_MINUTES),
                list_every_hours: self
                    .sync
                    .list_every_hours
                    .unwrap_or(ingest::DEFAULT_LIST_EVERY_HOURS),
                members_only: !self.sync.all_channels && self.sync.channels.is_none(),
                archived: self.sync.archived,
                media: self.sync.media,
                custom_emoji: self.sync.custom_emoji,
                dms: self.sync.dms,
                dm_conversations: self.sync.dm_conversations.clone(),
                size_limit: SizeLimit {
                    bytes: self.blob_size_limit_bytes,
                    asked_for: ctx.files_asked_for(),
                },
                search_replies: true,
                involves_me: match self.sync.scope {
                    Scope::EveryConversation => None,
                    Scope::InvolvesMe => Some(ingest::InvolvesMeOptions {
                        kinds: self.sync.involves_me_kinds(),
                        before: self.sync.context_before()?,
                        after: self.sync.context_after()?,
                    }),
                },
                latchkey: self.latchkey.clone(),
                now,
                progress: ctx.progress.clone(),
                control: ctx.control.clone(),
            })
            .await?;
            // The images of the custom emoji the listing named. Not held
            // to `media`: an emoji is part of how a message reads, and
            // each image is fetched once.
            let emoji = if self.sync.custom_emoji {
                remote_media::fetch_own::<CustomEmojiImageRow>(
                    Options::of_run(store.pool(), store.cas(), ctx, &[], Some(&sealer))?,
                    &ingest::emoji::Images,
                )
                .await?
                .line_of("emoji")
            } else {
                "emoji(off)".to_string()
            };
            let media = s
                .media
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            Ok(format!(
                "msgs={} replies={} pruned={} media[{}] {}",
                s.messages, s.replies, s.pruned, media, emoji
            ))
        })
        .await
    }
}
