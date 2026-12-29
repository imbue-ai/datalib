//! The render step for the notion source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_notion_config::NotionRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Notion;

pub fn plan_render(ctx: PlanContext, config: NotionRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Notion {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
