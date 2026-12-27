//! The render step for the signal source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_signal_config::SignalRenderConfig;

use crate::organize::Signal;

pub fn plan_render(ctx: PlanContext, config: SignalRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Signal {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
