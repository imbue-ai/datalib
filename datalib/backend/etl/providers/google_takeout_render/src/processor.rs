//! The render step for the google_takeout source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_google_takeout_config::GoogleTakeoutRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Takeout;

pub fn plan_render(ctx: PlanContext, config: GoogleTakeoutRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Takeout {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
