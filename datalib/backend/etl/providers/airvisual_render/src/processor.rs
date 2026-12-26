//! The render step for the airvisual source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_airvisual_config::AirvisualRenderConfig;
use datalib_etl_organize::Source;
use datalib_etl_timeseries_render::sensors::SensorSource;

use crate::sensors::SENSORS;

pub fn plan_render(ctx: PlanContext, _: AirvisualRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(SensorSource {
        source_id: ctx.name,
        sensors: &SENSORS,
    }))
}
