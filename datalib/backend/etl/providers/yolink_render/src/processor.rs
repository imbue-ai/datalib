//! The render step for the yolink source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_timeseries_render::sensors::SensorSource;
use datalib_etl_yolink_config::YolinkRenderConfig;

use crate::sensors::SENSORS;

pub fn plan_render(ctx: PlanContext, _: YolinkRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(SensorSource {
        source_id: ctx.name,
        sensors: &SENSORS,
    }))
}
