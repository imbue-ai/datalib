//! The render step for the garmin source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_garmin_config::GarminRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Garmin;

pub fn plan_render(ctx: PlanContext, _: GarminRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Garmin {
        source_id: ctx.name,
    }))
}
