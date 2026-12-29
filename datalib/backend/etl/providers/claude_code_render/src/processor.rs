//! The render step for the claude_code source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_claude_code_config::ClaudeCodeRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::ClaudeCode;

pub fn plan_render(ctx: PlanContext, config: ClaudeCodeRenderConfig) -> Result<Box<dyn Source>> {
    let files_in = blob_cas::step_of_tree(config.common.raw_path());
    let source = ClaudeCode::new(ctx.name, files_in, config.max_tool_result_bytes);
    Ok(Box::new(source))
}
