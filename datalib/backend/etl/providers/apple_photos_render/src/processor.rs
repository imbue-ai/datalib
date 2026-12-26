//! The render step for the apple_photos source, as its planner gives it.

use std::path::Path;

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl::raw_layout;
use datalib_etl_apple_photos_config::{bundle_path, ApplePhotosRenderConfig};
use datalib_etl_organize::Source;

use crate::organize::ApplePhotos;

pub fn plan_render(ctx: PlanContext, config: ApplePhotosRenderConfig) -> Result<Box<dyn Source>> {
    let bundle = config.library_path.as_deref().map(Path::new);
    let library = bundle.map(|p| bundle_path(p).display().to_string());
    let raw_db = raw_layout::entities_db(config.common.raw_path());
    Ok(Box::new(ApplePhotos::of_store(ctx.name, library, &raw_db)?))
}
