//! The render step for the contacts source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_contacts_config::ContactsRenderConfig;
use datalib_etl_organize::Source;

use crate::organize::Contacts;

pub fn plan_render(ctx: PlanContext, config: ContactsRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Contacts {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
