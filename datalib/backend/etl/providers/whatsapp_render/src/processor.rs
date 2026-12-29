//! The render step for the whatsapp source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_whatsapp_config::WhatsappRenderConfig;

use crate::organize::Whatsapp;

pub fn plan_render(ctx: PlanContext, config: WhatsappRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Whatsapp {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
