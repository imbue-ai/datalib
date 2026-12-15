//! The render step's processor for the slack source: its planner and
//! the [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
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

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        use crate::render::ids;
        use datalib_etl::blob_cas::CasEdgeRow;
        use datalib_etl::bulk::BulkUpsertable;
        use datalib_etl_slack::ingest::schema_raw::{
            split_key, MessageRow, SlackAttachmentRow, THREADS,
        };
        let key = match table {
            t if t == MessageRow::TABLE || t == THREADS => Some(id),
            t if t == SlackAttachmentRow::TABLE => SlackAttachmentRow::owner_id_of(id),
            _ => None,
        };
        let Some((team, channel, ts)) = key.and_then(split_key) else {
            return Vec::new();
        };
        vec![
            ids::message(source_id, team, channel, ts).into(),
            ids::thread(source_id, team, channel, ts).into(),
            ids::channel(source_id, team, channel).into(),
            ids::workspace(source_id, team).into(),
        ]
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::open;
        use crate::render::render::render_store;

        let Some(store) = open(raw_path, ctx.raw_range())
            .with_context(|| format!("slack open {}", raw_path.display()))?
        else {
            // This source has never been downloaded: the normal state of
            // every source in a freshly scaffolded config, not an error.
            // See docs/dev/step_protocol.md, "Rendering a source with no
            // data".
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
        let message = NodeName::from(crate::render::ids::message("src", "T1", "C1", ts));
        let item = |table, id| {
            SlackRender
                .nodes_of_record("src", table, id)
                .into_iter()
                .next()
        };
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
