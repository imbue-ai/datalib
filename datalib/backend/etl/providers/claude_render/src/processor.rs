//! The render step for the claude source: its planner and the
//! [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_claude_config::ClaudeRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;
use std::path::Path;

/// The render step: always present (renders whatever is in the raw store).
pub fn plan_render(
    ctx: PlanContext,
    config: ClaudeRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        ClaudeRender {
            max_project_doc_bytes: config.max_project_doc_bytes,
        },
    ))
}

struct ClaudeRender {
    /// See [`ClaudeRenderConfig::max_project_doc_bytes`].
    max_project_doc_bytes: Option<usize>,
}

#[async_trait]
impl SourceRender for ClaudeRender {
    const PROVIDER: &'static str = "claude";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params_with(serde_json::json!({
            "max_project_doc_bytes": self.max_project_doc_bytes,
        }))
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        use datalib_etl::blob_cas::CasEdgeRow;
        use datalib_etl_claude::ids;
        use datalib_etl_claude::ingest::schema_raw::{
            ConversationAttachmentRow, ATTACHMENTS, CONVERSATIONS, COWORK_SESSIONS, PROJECTS,
            PROJECT_DOCS_LISTINGS, REMOTE_MEDIA,
        };
        let node = match table {
            CONVERSATIONS | COWORK_SESSIONS => Some(ids::conversation(source_id, id)),
            ATTACHMENTS | REMOTE_MEDIA => ConversationAttachmentRow::owner_id_of(id)
                .map(|owner| ids::conversation(source_id, owner)),
            PROJECTS | PROJECT_DOCS_LISTINGS => Some(ids::project(source_id, id)),
            _ => None,
        };
        node.map(NodeName::from).into_iter().collect()
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::{parse::parse, render::render_all};
        let parsed = parse(raw_path, ctx.raw_range())
            .with_context(|| format!("claude parse {}", raw_path.display()))?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: crate::render::render::CONTAINERS_RENDER_UNIT,
                reads: crate::render::render::CONTAINERS_READ,
                provider: Provider::Claude,
                source_label: crate::render::render::SOURCE_LABEL,
                render_version: self.render_version(),
            },
            || Ok(crate::render::render::containers(&parsed, ctx.name)),
        )?;
        let mut on_doc = |md| ctx.emit_doc(md);
        let render_units = render_all(
            &parsed,
            ctx.name,
            &datalib_etl::blob_cas::step_of_tree(raw_path),
            crate::render::render::RenderOptions {
                max_project_doc_bytes: self.max_project_doc_bytes,
            },
            ctx.progress,
            &mut on_doc,
            ctx.page_size.bytes,
        )
        .context("claude render_all")?;
        // A conversation that would not build keeps its page, and the
        // problem says why.
        for (id, why) in &parsed.failed {
            let uuid = datalib_etl_claude::ids::conversation(ctx.name, id).uuid;
            ctx.report_document_failed(&uuid, why, Some(self.render_version()))?;
            ctx.fail_render_unit(id, why)?;
        }
        // Each render unit this run looked at is declared with nothing, so
        // one whose row is gone loses its page. The rendered ones follow
        // and replace that.
        ctx.declare_empty(parsed.scan.render.iter().flatten().map(String::as_str))?;
        ctx.finish(&render_units, parsed.scan.new_head.as_deref())?;
        Ok("rendered".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::blob_cas::CasEdgeRow;
    use datalib_etl_claude::ingest::schema_raw::ConversationAttachmentRow;

    /// A download's problem about a conversation or one of its
    /// attachments reaches the conversation's grid row: the key the
    /// download wrote mints the id the render gives that conversation.
    #[test]
    fn an_attachment_is_its_conversations_row() {
        let attachment = ConversationAttachmentRow::pk_recipe("c1", "f1");
        let conversation = NodeName::from(datalib_etl_claude::ids::conversation("src", "c1"));
        let render = ClaudeRender {
            max_project_doc_bytes: None,
        };
        let item = |table, id| render.nodes_of_record("src", table, id).pop();
        assert_eq!(
            item("claude_attachments", &attachment),
            Some(conversation.clone())
        );
        assert_eq!(item("conversations", "c1"), Some(conversation));
        assert_eq!(
            item("cowork_sessions", "cse_1"),
            Some(datalib_etl_claude::ids::conversation("src", "cse_1").into())
        );
        assert_eq!(item("project_docs", "d1"), None);
        assert_eq!(item("claude_attachments", "no-separator"), None);
    }
}
