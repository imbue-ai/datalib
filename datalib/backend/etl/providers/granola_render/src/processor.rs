//! The render step for the granola source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_granola_config::GranolaRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Granola;

pub fn plan_render(ctx: PlanContext, config: GranolaRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Granola {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
