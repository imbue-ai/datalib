//! The render step for the google_drive source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas::step_of_tree;
use datalib_etl::processor::PlanContext;
use datalib_etl_google_drive_config::GoogleDriveRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::GoogleDrive;

pub fn plan_render(ctx: PlanContext, config: GoogleDriveRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(GoogleDrive {
        source_id: ctx.name,
        files_in: step_of_tree(config.common.raw_path()),
    }))
}
