//! The render step for the lightroom source, as its planner gives it.

use anyhow::{ensure, Result};
use datalib_etl::processor::PlanContext;
use datalib_etl::raw_layout;
use datalib_etl_lightroom_config::LightroomRenderConfig;
use datalib_etl_organize::Source;
use datalib_time::NamedZone;

use crate::organize::Lightroom;

pub fn plan_render(ctx: PlanContext, config: LightroomRenderConfig) -> Result<Box<dyn Source>> {
    if let Some(name) = &config.capture_time_zone {
        ensure!(
            NamedZone::get(name).is_some(),
            "capture_time_zone {name:?} is not a time zone name"
        );
    }
    let raw_db = raw_layout::entities_db(config.common.raw_path());
    let (zone, catalog) = (config.capture_time_zone, config.catalog_path);
    Ok(Box::new(Lightroom::of_store(
        ctx.name, zone, catalog, &raw_db,
    )?))
}
