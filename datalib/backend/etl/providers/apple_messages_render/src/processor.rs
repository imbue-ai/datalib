//! The render step's processor for the apple_messages source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_apple_messages_config::AppleMessagesRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::problems::{Outcome, ProblemRow, Scope, Stage};

pub fn plan_render(
    ctx: PlanContext,
    config: AppleMessagesRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        AppleMessagesRender,
    ))
}

struct AppleMessagesRender;

#[async_trait]
impl SourceRender for AppleMessagesRender {
    const PROVIDER: &'static str = "apple_messages";

    fn render_version(&self) -> u32 {
        crate::render::RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let rendered = crate::render::render(
            raw_path,
            ctx.name,
            ctx.progress,
            ctx.raw_range(),
            ctx.page_size,
            &mut |md| ctx.emit_doc(md),
            &mut |units| ctx.declare_render_units(units),
        )
        .context("apple_messages render")?;
        let rows: Vec<ProblemRow> = rendered
            .dropped
            .iter()
            .map(|d| {
                ProblemRow::new(
                    ctx.name,
                    Stage::Parse,
                    Scope::Entity(&d.entity_id()),
                    None,
                    Outcome::Dropped,
                    d.problem(),
                    Some(self.render_version()),
                )
            })
            .collect();
        ctx.report_entity_problems(&ReadScope::Whole(vec![crate::render::DROPPED_FROM]), &rows)?;
        if let Some(head) = &rendered.new_head {
            ctx.consumed(head);
        }
        Ok(format!(
            "rendered={} skipped={}",
            rendered.rendered, rendered.skipped
        ))
    }
}
