//! The render step's processor for the slack source: its planner and
//! the [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_render::processor::{
    plan_source_render, Containers, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;
use std::collections::BTreeSet;

use crate::render::render::{
    containers, directory, people_profile, CONTAINERS_READ, CONTAINERS_RENDER_UNIT, PEOPLE_READ,
    RENDER_VERSION, SOURCE_LABEL,
};
use crate::render::Shared;
use datalib_etl_contact_common::{emit_directory, PEOPLE_RENDER_UNIT};
use datalib_etl_slack_config::SlackRenderConfig;
use std::path::Path;

/// The render step's processor: always present (renders whatever is in
/// the raw store).
pub fn plan_render(
    ctx: PlanContext,
    config: SlackRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        SlackRender,
    ))
}

struct SlackRender;

#[async_trait]
impl SourceRender for SlackRender {
    const PROVIDER: &'static str = "slack";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    /// A message is its own row; an attachment is its message's; a
    /// thread's replies are its root's, whose key the thread's own row
    /// shares.
    fn item_of_entity(&self, source_id: &str, table: &str, id: &str) -> Option<String> {
        use datalib_etl::blob_cas::CasEdgeRow;
        use datalib_etl::bulk::BulkUpsertable;
        use datalib_etl_slack::ingest::schema_raw::{
            split_key, MessageRow, SlackAttachmentRow, THREADS,
        };
        let message_key = if table == MessageRow::TABLE || table == THREADS {
            id
        } else if table == SlackAttachmentRow::TABLE {
            SlackAttachmentRow::owning_id_of(id)?
        } else {
            return None;
        };
        let (team, channel, ts) = split_key(message_key)?;
        Some(crate::render::ids::message(source_id, team, channel, ts).uuid)
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::render::{render_all, render_store};
        use crate::render::{open, parse_raw_json_dir};
        use datalib_etl::bulk::BulkUpsertable;
        use datalib_etl_slack::ingest::schema_raw::MessageRow;

        let first_read = ctx.first_row_each_stale_unit_read(MessageRow::TABLE)?;
        let Some(store) = open(raw_path, ctx.name, ctx.raw_range(), &first_read)
            .with_context(|| format!("slack open {}", raw_path.display()))?
        else {
            // No store and no legacy tree: this source has never been
            // downloaded. That is the normal state of every source in a
            // freshly scaffolded config, not an error — render nothing
            // and succeed. See docs/dev/step_protocol.md, "Rendering a
            // source with no data".
            if datalib_etl_slack::ingest::db::db_path_for(raw_path).exists() || !raw_path.is_dir() {
                return Ok("rendered".into());
            }
            let parsed = parse_raw_json_dir(raw_path)?;
            emit_people(ctx, &parsed.shared)?;
            emit_containers(ctx, &parsed.shared, || {
                Ok(parsed
                    .threads
                    .iter()
                    .filter_map(|t| t.messages.first())
                    .map(|m| (m.team_id.clone(), m.channel_id.clone()))
                    .collect())
            })?;
            let mut on_doc = |md| ctx.emit_doc(md);
            let summary = render_all(
                &parsed,
                ctx.name,
                &datalib_etl::blob_cas::step_of_tree(raw_path),
                ctx.progress,
                &mut on_doc,
            )
            .context("slack render_all")?;
            ctx.declare_render_units(&summary.render_units)?;
            return Ok("rendered".into());
        };
        emit_containers(ctx, &store.shared, || store.conversations())?;
        emit_people(ctx, &store.shared)?;
        let mut unparsed = store.unparsed.clone();
        let rendered = render_store(
            &store,
            ctx.name,
            ctx.page_size,
            ctx.progress,
            &mut |md| ctx.emit_doc(md),
            &mut |page| page.declare(ctx, &mut unparsed),
        )
        .context("slack render");
        let narrowed = store.scan.render.is_some();
        let head = store.scan.new_head.clone();
        store.close();
        rendered?;
        // Users are read whole every run; messages only for the changed
        // threads on a narrowed run.
        let scope = if narrowed {
            ReadScope::Whole(vec!["users"])
        } else {
            ReadScope::Whole(vec!["users", "messages"])
        };
        ctx.report_unparsed(&scope, &unparsed, Some(self.render_version()))?;
        if let Some(head) = head {
            ctx.consumed(&head);
        }
        Ok("rendered".into())
    }
}

/// The workspaces and channels, emitted once their render unit is stale;
/// `conversations` lists each `(team, channel)` a thread is in.
fn emit_containers(
    ctx: &RenderCtx<'_>,
    shared: &Shared,
    conversations: impl FnOnce() -> Result<BTreeSet<(String, String)>>,
) -> Result<()> {
    ctx.emit_containers(
        &Containers {
            render_unit_key: CONTAINERS_RENDER_UNIT,
            reads: CONTAINERS_READ,
            provider: Provider::Slack,
            source_label: SOURCE_LABEL,
            render_version: RENDER_VERSION,
        },
        || Ok(containers(ctx.name, shared, &conversations()?)),
    )?;
    Ok(())
}

/// Each workspace's `People` and everyone's card in it.
fn emit_people(ctx: &RenderCtx<'_>, shared: &Shared) -> Result<()> {
    emit_directory(
        ctx,
        &Containers {
            render_unit_key: PEOPLE_RENDER_UNIT,
            reads: PEOPLE_READ,
            provider: Provider::Slack,
            source_label: SOURCE_LABEL,
            render_version: RENDER_VERSION,
        },
        &people_profile(),
        || Ok(directory(ctx.name, shared)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::blob_cas::CasEdgeRow;
    use datalib_etl_slack::ingest::schema_raw::{slack_message_key, SlackAttachmentRow};

    /// A download's problem about an attachment reaches the grid row of
    /// its message: the key the download wrote, taken apart, mints the id
    /// the render gives that message.
    #[test]
    fn an_attachment_is_its_messages_row() {
        let ts = "1700000000.000100";
        let message_key = slack_message_key("T1", "C1", ts);
        let attachment = SlackAttachmentRow::pk_recipe(&message_key, "F1");
        let message = crate::render::ids::message("src", "T1", "C1", ts).uuid;
        let item = |table, id| SlackRender.item_of_entity("src", table, id);
        assert_eq!(
            item("slack_attachments", &attachment),
            Some(message.clone())
        );
        assert_eq!(item("messages", &message_key), Some(message.clone()));
        // A thread whose replies could not be read is its root's row.
        assert_eq!(item("threads", &message_key), Some(message));
        assert_eq!(item("users", "U1"), None);
        assert_eq!(item("slack_attachments", "no-separator"), None);
    }
}
