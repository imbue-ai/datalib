//! The render step for the gitlab source: its planner and the
//! [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_gitlab_config::GitlabRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, NodeName, RenderCtx, RenderProcessor, SourceRender,
};
use std::path::Path;

/// One render processor, always (it renders whatever is in the raw store).
pub fn plan_render(
    ctx: PlanContext,
    config: GitlabRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        GitlabRender,
    ))
}

struct GitlabRender;

#[async_trait]
impl SourceRender for GitlabRender {
    const PROVIDER: &'static str = "gitlab";

    fn render_version(&self) -> u32 {
        crate::render::RENDER_VERSION
    }

    fn nodes_of_record(&self, _source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        use datalib_etl::bulk::BulkUpsertable;
        use datalib_etl_gitlab::ingest::schema_raw::{MergeRequestRow, ATTACHMENTS, REMOTE_MEDIA};
        datalib_etl_forge_render_common::nodes_of_record(
            table,
            id,
            MergeRequestRow::TABLE,
            &[ATTACHMENTS, REMOTE_MEDIA],
        )
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::{parse_api_dir, render_gitlab};
        let parsed = parse_api_dir(raw_path, ctx.name, ctx.raw_range())
            .with_context(|| format!("gitlab parse {}", raw_path.display()))?;
        // Every MR this run renders is declared first with nothing, so
        // one whose row is gone loses its document; the render below
        // re-declares the ones it produced.
        for key in parsed.render.iter().flatten() {
            ctx.declare_render_unit(key, &[])?;
        }
        datalib_etl_forge_render_common::emit_containers(
            ctx,
            &crate::render::PROFILE,
            &parsed,
            ctx.name,
        )?;
        datalib_etl_forge_render_common::emit_people(
            ctx,
            &crate::render::PROFILE,
            &parsed,
            ctx.name,
            |handle| datalib_etl_forge_render_common::AccountIds {
                people: datalib_etl_gitlab::ids::people(ctx.name).uuid,
                card: datalib_etl_gitlab::ids::user(ctx.name, handle.as_str()).uuid,
            },
        )?;
        let mut on_doc = |md| ctx.emit_doc(md);
        let blob_step = datalib_etl::blob_cas::step_of_tree(raw_path);
        let s = render_gitlab(&parsed, ctx.name, &blob_step, ctx.progress, &mut on_doc)
            .context("render_gitlab")?;
        ctx.finish(&s.render_units, parsed.head.as_deref())?;
        Ok(format!("rendered={}", s.rendered))
    }
}
