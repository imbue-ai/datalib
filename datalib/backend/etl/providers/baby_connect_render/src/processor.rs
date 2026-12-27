//! The render step for the baby_connect source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_baby_connect_config::BabyConnectRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::BabyConnect;

pub fn plan_render(ctx: PlanContext, config: BabyConnectRenderConfig) -> Result<Box<dyn Source>> {
    config.validate()?;
    Ok(Box::new(BabyConnect::new(ctx.name, config.time_zone)))
}
