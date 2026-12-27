//! The render step for the `facebook` source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl::{blob_cas, doltlite_raw};
use datalib_etl_facebook_config::FacebookRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Facebook;

pub fn plan_render(ctx: PlanContext, config: FacebookRenderConfig) -> Result<Box<dyn Source>> {
    let raw = config.common.raw_path();
    let files_in = blob_cas::step_of_tree(raw);
    let raw_db = doltlite_raw::db_path_for(raw);
    Ok(Box::new(Facebook::of_store(ctx.name, files_in, &raw_db)?))
}
