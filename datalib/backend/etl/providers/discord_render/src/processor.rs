//! The render step for the discord source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::processor::PlanContext;
use datalib_etl_discord::ingest::schema_raw::{
    split_message_key, DiscordAttachmentRow, ATTACHMENTS, MESSAGES,
};
use datalib_etl_discord_config::DiscordRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;

use crate::ids;
use crate::render::{
    containers, directory, people_profile, render_store, CONTAINERS_READ, CONTAINERS_RENDER_UNIT,
    PEOPLE_READ, RENDER_VERSION, SOURCE_LABEL,
};
use crate::store;
use datalib_etl_contact_common::{emit_directory, PEOPLE_RENDER_UNIT};

/// One render processor, always: it renders whatever is in the raw store.
pub fn plan_render(
    ctx: PlanContext,
    config: DiscordRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        DiscordRender,
    ))
}

struct DiscordRender;

#[async_trait]
impl SourceRender for DiscordRender {
    const PROVIDER: &'static str = "discord";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        let key = match table {
            MESSAGES => Some(id),
            ATTACHMENTS => DiscordAttachmentRow::owner_id_of(id),
            _ => None,
        };
        let Some((channel, message)) = key.and_then(split_message_key) else {
            return Vec::new();
        };
        vec![
            ids::message(source_id, &message).into(),
            ids::conversation(source_id, channel).into(),
            ids::channel(source_id, channel).into(),
        ]
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        // No store: this source has never been downloaded, which is the
        // normal state of every source in a fresh config.
        let Some(store) = store::open(raw_path, ctx.raw_range())
            .with_context(|| format!("discord open {}", raw_path.display()))?
        else {
            return Ok("rendered".into());
        };
        ctx.emit_containers(
            &Containers {
                render_unit_key: CONTAINERS_RENDER_UNIT,
                reads: CONTAINERS_READ,
                provider: Provider::Discord,
                source_label: SOURCE_LABEL,
                render_version: RENDER_VERSION,
            },
            || Ok(containers(ctx.name, &store.shared, &store.held)),
        )?;
        emit_directory(
            ctx,
            &Containers {
                render_unit_key: PEOPLE_RENDER_UNIT,
                reads: PEOPLE_READ,
                provider: Provider::Discord,
                source_label: SOURCE_LABEL,
                render_version: RENDER_VERSION,
            },
            &people_profile(),
            || Ok(directory(ctx.name, &store.shared)),
        )?;
        let mut unparsed = store.unparsed.clone();
        let rendered = render_store(
            &store,
            ctx.name,
            ctx.page_size,
            ctx.progress,
            &mut |md| ctx.emit_doc(md),
            &mut |page| page.declare(ctx, &mut unparsed),
        );
        let narrowed = store.render.is_some();
        let head = store.new_head.clone();
        store.close();
        rendered?;
        // Everything but the messages is read whole every run.
        let mut whole = vec!["account", "users", "channels", "guilds", "roles"];
        if !narrowed {
            whole.push(MESSAGES);
        }
        ctx.report_unparsed(
            &ReadScope::Whole(whole),
            &unparsed,
            Some(self.render_version()),
        )?;
        if let Some(head) = head {
            ctx.consumed(&head);
        }
        Ok("rendered".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_discord::ingest::schema_raw::message_key;

    /// A download's problem about a file reaches the grid row of its
    /// message.
    #[test]
    fn a_file_is_its_messages_row() {
        let key = message_key("71", 175_928_847_299_117_063);
        let message = NodeName::from(ids::message("src", "175928847299117063"));
        let item = |table, id: &str| {
            DiscordRender
                .nodes_of_record("src", table, id)
                .into_iter()
                .next()
        };
        assert_eq!(item(MESSAGES, &key), Some(message.clone()));
        let edge = DiscordAttachmentRow::pk_recipe(&key, "5");
        assert_eq!(item(ATTACHMENTS, &edge), Some(message));
        assert_eq!(item("users", "1701"), None);
        assert_eq!(item(MESSAGES, "no-separator"), None);
    }
}
