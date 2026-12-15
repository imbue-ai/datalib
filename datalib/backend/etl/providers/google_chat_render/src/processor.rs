//! The render step for the google_chat source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::processor::PlanContext;
use datalib_etl_contact_common::{emit_directory, PEOPLE_RENDER_UNIT};
use datalib_etl_google_chat::ingest::schema_raw::{
    split_message_key, GoogleChatAttachmentRow, ACCOUNT, ATTACHMENTS, MEMBERS, MESSAGES, SPACES,
    USERS,
};
use datalib_etl_google_chat_config::GoogleChatRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;

use crate::ids;
use crate::render::{
    directory, people_profile, render_store, PEOPLE_READ, RENDER_VERSION, SOURCE_LABEL,
};
use crate::store;

/// One render processor, always: it renders whatever is in the raw store.
pub fn plan_render(
    ctx: PlanContext,
    config: GoogleChatRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        GoogleChatRender,
    ))
}

struct GoogleChatRender;

#[async_trait]
impl SourceRender for GoogleChatRender {
    const PROVIDER: &'static str = "google_chat";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        let key = match table {
            MESSAGES => Some(id),
            ATTACHMENTS => GoogleChatAttachmentRow::owner_id_of(id),
            _ => None,
        };
        let Some((space, created, message)) = key.and_then(split_message_key) else {
            return Vec::new();
        };
        let name = format!("{space}/messages/{message}");
        let ms = i64::try_from(created / 1000).ok();
        vec![
            ids::message(source_id, &name, ms).into(),
            ids::space(source_id, space).into(),
        ]
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        // No store: this source has never been downloaded, which is the
        // normal state of every source in a fresh config.
        let Some(store) = store::open(raw_path, ctx.raw_range())
            .with_context(|| format!("google_chat open {}", raw_path.display()))?
        else {
            return Ok("rendered".into());
        };
        emit_directory(
            ctx,
            &Containers {
                render_unit_key: PEOPLE_RENDER_UNIT,
                reads: PEOPLE_READ,
                provider: Provider::GoogleChat,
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
        let mut whole = vec![ACCOUNT, SPACES, MEMBERS, USERS];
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
    use datalib_etl_google_chat::ingest::schema_raw::message_key;

    /// A download's problem about a file reaches the grid row of its
    /// message.
    #[test]
    fn a_file_is_its_messages_row() {
        let key = message_key("spaces/AAAA", 1_000_000, "m1.m1");
        let message = NodeName::from(ids::message(
            "src",
            "spaces/AAAA/messages/m1.m1",
            Some(1_000),
        ));
        let item = |table, id: &str| {
            GoogleChatRender
                .nodes_of_record("src", table, id)
                .into_iter()
                .next()
        };
        assert_eq!(item(MESSAGES, &key), Some(message.clone()));
        let edge = GoogleChatAttachmentRow::pk_recipe(&key, "AAAA/log-txt");
        assert_eq!(item(ATTACHMENTS, &edge), Some(message));
        assert_eq!(item(USERS, "users/1701"), None);
        assert_eq!(item(MESSAGES, "no-separator"), None);
    }
}
