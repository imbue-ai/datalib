//! The render step for the apple_messages source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_apple_messages_config::AppleMessagesRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::AppleMessages;

pub fn plan_render(ctx: PlanContext, _: AppleMessagesRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(AppleMessages {
        source_id: ctx.name,
    }))
}
