//! The render step for the chatgpt source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_chatgpt_config::ChatgptRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Chatgpt;

pub fn plan_render(ctx: PlanContext, config: ChatgptRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Chatgpt {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
