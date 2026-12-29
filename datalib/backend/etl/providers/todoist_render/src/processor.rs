//! The render step for the todoist source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_todoist_config::TodoistRenderConfig;

use crate::organize::Todoist;

pub fn plan_render(ctx: PlanContext, _: TodoistRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Todoist {
        source_id: ctx.name,
    }))
}
