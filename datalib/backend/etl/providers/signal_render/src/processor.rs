//! The render step for the signal source: its planner and the
//! [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_contact_common::{emit_directory, PEOPLE_RENDER_UNIT};
use datalib_etl_render::processor::{
    plan_source_render, Containers, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_etl_signal_config::SignalRenderConfig;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use std::path::Path;

use crate::render::people::{directory, PEOPLE_READ};

pub fn plan_render(
    ctx: PlanContext,
    config: SignalRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        SignalRender,
    ))
}

/// Signal's render processor — reads the raw store (driven by the render
/// cursor's commit) and emits one rendered document per chat through
/// `RenderCtx::emit_doc`.
struct SignalRender;

#[async_trait]
impl SourceRender for SignalRender {
    const PROVIDER: &'static str = "signal";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::{parse, render_all};

        let parsed = parse(raw_path, ctx.name, ctx.raw_range())
            .with_context(|| format!("signal parse {}", raw_path.display()))?;
        // Every recipient is read every run, so the report is whole for
        // the table: one that reads cleanly now loses its row.
        let aci_rows: Vec<ProblemRow> = parsed
            .aci_unreadable
            .iter()
            .map(|(id, sample)| {
                ProblemRow::new(
                    ctx.name,
                    Stage::Parse,
                    Scope::Entity(&format!("recipients:{id}")),
                    None,
                    Outcome::Nulled,
                    Problem::field("aci", Reason::CoercionFailed, sample),
                    Some(self.render_version()),
                )
            })
            .collect();
        ctx.report_entity_problems(&ReadScope::Whole(vec!["recipients"]), &aci_rows)?;
        let orphan_rows: Vec<ProblemRow> = parsed
            .orphan_chats
            .iter()
            .map(|(chat_id, messages)| {
                ProblemRow::new(
                    ctx.name,
                    Stage::Parse,
                    Scope::Entity(&format!("chats:{chat_id}")),
                    None,
                    Outcome::Dropped,
                    Problem::explained(
                        Reason::NoIdentity,
                        None,
                        &format!(
                            "{messages} messages name this chat, which the backup does not hold"
                        ),
                    ),
                    Some(self.render_version()),
                )
            })
            .collect();
        ctx.report_entity_problems(&ReadScope::Whole(vec!["chats"]), &orphan_rows)?;
        let people = crate::render::people::people_profile();
        emit_directory(
            ctx,
            &Containers {
                render_unit_key: PEOPLE_RENDER_UNIT,
                reads: PEOPLE_READ,
                provider: crate::render::render::PROVIDER,
                source_label: crate::render::render::SOURCE_LABEL,
                render_version: self.render_version(),
            },
            &people,
            || Ok(directory(ctx.name, &parsed.recipients)),
        )?;
        let mut on_doc = |md| ctx.emit_doc(md);
        let summary = render_all(
            &parsed,
            ctx.name,
            &datalib_etl::blob_cas::step_of_tree(raw_path),
            ctx.progress,
            &mut on_doc,
            ctx.page_size.bytes,
        )
        .context("signal render_all")?;
        for u in &summary.unrendered {
            ctx.report_document_failed(&u.document_uuid, &u.why, Some(self.render_version()))?;
        }
        // A chat this run looked at that came back with no items builds
        // no chat at all, so chat-common never sees it: declared with
        // nothing, its documents go. The rendered ones follow and
        // replace that.
        for chat_id in parsed.scan.render.iter().flatten() {
            ctx.declare_render_unit(&crate::render::ids::chat(ctx.name, chat_id).uuid, &[])?;
        }
        ctx.declare_empty(parsed.scan.gone.iter().map(String::as_str))?;
        ctx.finish(&summary.render_units, parsed.scan.new_head.as_deref())?;
        Ok("rendered".into())
    }
}
