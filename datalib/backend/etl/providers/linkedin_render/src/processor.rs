//! The render step for the linkedin source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_linkedin_config::LinkedinRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Linkedin;

pub fn plan_render(ctx: PlanContext, _: LinkedinRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Linkedin {
        source_id: ctx.name,
    }))
}
