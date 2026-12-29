//! The render step for the beeper source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_beeper_config::BeeperRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Beeper;

pub fn plan_render(ctx: PlanContext, config: BeeperRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Beeper {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
        networks: config.networks,
    }))
}
