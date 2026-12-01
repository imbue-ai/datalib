//! The render step for the granola source: its planner and the
//! [`RenderProcessor`] it plans.

use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::processor::PlanContext;
use datalib_etl_granola::ingest::schema_raw::{ACCOUNT, MEETINGS, TRANSCRIPTS};
use datalib_etl_granola_config::GranolaRenderConfig;
use datalib_etl_render::processor::{
    plan_source_render, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};

use crate::ids;
use crate::render::{render_store, RENDER_VERSION};
use crate::store;

pub fn plan_render(
    ctx: PlanContext,
    config: GranolaRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        GranolaRender,
    ))
}

struct GranolaRender;

#[async_trait]
impl SourceRender for GranolaRender {
    const PROVIDER: &'static str = "granola";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    /// A fetch problem names a meeting by its id; it belongs on that
    /// meeting's document.
    fn item_of_entity(&self, source_id: &str, table: &str, id: &str) -> Option<String> {
        (table == MEETINGS.table || table == TRANSCRIPTS.table)
            .then(|| ids::meeting(source_id, id).uuid)
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        // No store: this source has never been downloaded.
        let Some(store) = store::open(raw_path, ctx.name, ctx.raw_range())
            .with_context(|| format!("granola open {}", raw_path.display()))?
        else {
            return Ok("rendered".into());
        };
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
        // The account is read whole every run; the meetings and their
        // transcripts only when every one renders.
        let mut whole = vec![ACCOUNT.table];
        if !narrowed {
            whole.extend([MEETINGS.table, TRANSCRIPTS.table]);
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
