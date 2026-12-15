//! The render wave for the notion source: its planner and the
//! [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_notion_config::NotionRenderConfig;
use datalib_etl_render::pages::block_on;
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, RenderCtx, RenderProcessor, SourceRender,
};

use crate::render::render::render_notion;
use crate::render::{tree, NotionPass};
use datalib_schema::providers::Provider;
use std::path::Path;

/// Render wave: always present (renders whatever is in the raw store).
pub fn plan_render(
    ctx: PlanContext,
    config: NotionRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        NotionRender,
    ))
}

struct NotionRender;

#[async_trait]
impl SourceRender for NotionRender {
    const PROVIDER: &'static str = "notion";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    fn nodes_of_record(&self, _source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        use datalib_etl::blob_cas::CasEdgeRow;
        use datalib_etl_notion::ingest::ids::{KIND_COMMENT, KIND_PAGE};
        use datalib_etl_notion::ingest::schema_raw::{
            NotionAttachmentRow, ATTACHMENTS, COMMENTS, PAGES, PAGE_COMMENTS, PAGE_MARKDOWN,
            REMOTE_MEDIA,
        };
        let named = match table {
            PAGES | PAGE_MARKDOWN | PAGE_COMMENTS => Some((KIND_PAGE, id)),
            ATTACHMENTS | REMOTE_MEDIA => {
                NotionAttachmentRow::owner_id_of(id).map(|page| (KIND_PAGE, page))
            }
            COMMENTS => Some((KIND_COMMENT, id)),
            _ => None,
        };
        named
            .map(|(kind, id)| NodeName::Upstream(kind, id.to_string()))
            .into_iter()
            .collect()
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        block_on(async {
            let mut pass = NotionPass::open(raw_path, ctx.raw_range(), ctx.page_size.render_units)
                .await
                .with_context(|| format!("notion parse {}", raw_path.display()))?;
            let rendered = self.render(&mut pass, raw_path, ctx).await;
            pass.close().await;
            rendered
        })
    }
}

impl NotionRender {
    /// The containers and the account's card, then the pages and threads
    /// a page of render units at a time, each page's render units declared
    /// before the next is read.
    async fn render(
        &self,
        pass: &mut NotionPass,
        raw_path: &Path,
        ctx: &RenderCtx<'_>,
    ) -> Result<String> {
        // Every render unit this run renders — page or thread — is declared
        // first with nothing, so one whose rows are gone loses its
        // documents; the pages below re-declare the ones they produce.
        for key in pass.narrowed.iter().flatten() {
            ctx.declare_render_unit(key, &[])?;
        }
        let tree = &pass.parsed.tree;
        ctx.emit_containers(
            &Containers {
                render_unit_key: tree::RENDER_UNIT,
                reads: tree::READ,
                provider: Provider::Notion,
                source_label: tree::SOURCE_LABEL,
                render_version: self.render_version(),
            },
            || {
                for doc in crate::render::render::unmirrored_pages(ctx.name, tree) {
                    ctx.emit_doc(doc)?;
                }
                Ok(tree::containers(ctx.name, tree))
            },
        )?;
        crate::render::people::emit_people(ctx, pass.parsed.me.as_ref())?;
        ctx.progress.set_length(Some(pass.unit_count() as u64));
        let blob_step = datalib_etl::blob_cas::step_of_tree(raw_path);
        let mut rendered = 0;
        while pass.next_page().await? {
            let mut on_doc = |md| ctx.emit_doc(md);
            let s = render_notion(
                &pass.parsed,
                ctx.name,
                &blob_step,
                ctx.progress,
                &mut on_doc,
            )
            .context("render_notion")?;
            ctx.declare_render_units(&s.render_units)?;
            rendered += s.rendered;
        }
        if let Some(head) = &pass.parsed.head {
            ctx.consumed(head);
        }
        Ok(format!("rendered {rendered} document(s)"))
    }
}
