//! The render step for the claude source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_claude_config::ClaudeRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Claude;

pub fn plan_render(ctx: PlanContext, config: ClaudeRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Claude {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
        max_project_doc_bytes: config.max_project_doc_bytes,
    }))
}
