//! The render step for the beeper source: its planner and the
//! [`RenderProcessor`] it plans.

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_beeper_config::BeeperRenderConfig;
use datalib_etl_contact_common::{emit_directory, PEOPLE_RENDER_UNIT};
use datalib_etl_render::processor::{
    plan_source_render, Containers, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_schema::providers::Provider;
use std::path::Path;

pub fn plan_render(
    ctx: PlanContext,
    config: BeeperRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        BeeperRender {
            networks: config.networks,
        },
    ))
}

/// Beeper's render processor — reads the raw store and hands one rendered
/// markdown per room to `RenderCtx::emit_doc`.
struct BeeperRender {
    /// The networks whose rooms render; `None` is every network.
    networks: Option<Vec<String>>,
}

#[async_trait]
impl SourceRender for BeeperRender {
    const PROVIDER: &'static str = "beeper";

    fn render_version(&self) -> u32 {
        crate::render::render::RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params_with(serde_json::json!({
            "networks": self.networks,
        }))
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        use crate::render::{accounts, parse::parse, people, render::render_all};
        let parsed = parse(
            raw_path,
            self.networks.as_deref(),
            ctx.raw_range(),
            ctx.raw_range().is_stale(PEOPLE_RENDER_UNIT),
        )
        .with_context(|| format!("beeper parse {}", raw_path.display()))?;
        let raw_db_path = datalib_etl::doltlite_raw::db_path_for(raw_path);
        emit_directory(
            ctx,
            &Containers {
                render_unit_key: PEOPLE_RENDER_UNIT,
                reads: people::PEOPLE_READ,
                provider: Provider::Beeper,
                source_label: people::SOURCE_LABEL,
                render_version: self.render_version(),
            },
            &people::people_profile(),
            || people::directory(ctx.name, &parsed.directory, &raw_db_path),
        )?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: accounts::ACCOUNTS_RENDER_UNIT,
                reads: accounts::ACCOUNTS_READ,
                provider: Provider::Beeper,
                source_label: people::SOURCE_LABEL,
                render_version: self.render_version(),
            },
            || {
                let names = accounts::names(parsed.rooms.values());
                Ok(accounts::nodes(ctx.name, &names))
            },
        )?;
        let mut on_doc = |md| ctx.emit_doc(md);
        let summary = render_all(
            &parsed,
            ctx.name,
            ctx.progress,
            &mut on_doc,
            &raw_db_path,
            ctx.page_size.bytes,
        )
        .context("beeper render_all")?;
        ctx.report_entity_problems(
            &datalib_etl_render::processor::ReadScope::Whole(vec![
                crate::render::parse::UNLISTED_BRIDGES,
            ]),
            &crate::render::parse::unlisted_chat_rows(
                &parsed.unlisted_chats,
                ctx.name,
                self.render_version(),
            ),
        )?;
        for u in &summary.unrendered {
            ctx.report_document_failed(&u.document_uuid, &u.why, Some(self.render_version()))?;
        }
        // A room this run looked at that has no event left builds no
        // chat, so chat-common never sees it: it is declared with no
        // inputs, so its documents are deleted. `finish` declares the
        // rooms that did render again, with their inputs, and they stay.
        ctx.declare_empty(parsed.scan.render.iter().flatten().map(String::as_str))?;
        ctx.finish(&summary.render_units, parsed.scan.new_head.as_deref())?;
        Ok("rendered".into())
    }
}
