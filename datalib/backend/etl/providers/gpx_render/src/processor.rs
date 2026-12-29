//! The render step for the gpx source: its planner.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_gpx_config::GpxRenderConfig;
use datalib_etl_organize::Source;
use datalib_h3::Resolution;
use datalib_schema::track_cells::LONGEST_BUCKET_MS;

use crate::organize::GpxTracks;
use crate::track::Grain;

pub fn plan_render(ctx: PlanContext, config: GpxRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(GpxTracks {
        source_id: ctx.name,
        grain: grain(&config)?,
    }))
}

pub fn grain(config: &GpxRenderConfig) -> Result<Grain> {
    config.validate()?;
    let bucket_ms = i64::from(config.time_bucket_minutes) * 60_000;
    anyhow::ensure!(
        bucket_ms <= LONGEST_BUCKET_MS,
        "time_bucket_minutes is {}, and a search counts on at most a day",
        config.time_bucket_minutes
    );
    Ok(Grain {
        resolution: Resolution::try_from(config.h3_resolution)?,
        bucket_ms,
    })
}
