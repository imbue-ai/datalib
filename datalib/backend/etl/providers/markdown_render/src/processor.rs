//! The render step for the markdown source: its planner.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_markdown_config::MarkdownRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Markdown;

pub fn plan_render(ctx: PlanContext, config: MarkdownRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Markdown {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
