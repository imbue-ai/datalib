//! The render step for the email source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas;
use datalib_etl::processor::PlanContext;
use datalib_etl_email_config::{EmailOutlink, EmailRenderConfig};
use datalib_etl_organize::Source;

use crate::organize::Email;
use crate::render::OutlinkFormat;

pub fn plan_render(ctx: PlanContext, config: EmailRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Email {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
        outlink: config.outlink_format.map(|to| match to {
            EmailOutlink::Gmail => OutlinkFormat::Gmail,
            EmailOutlink::Fastmail => OutlinkFormat::Fastmail,
        }),
        only_labels: config.only_render_labels.into_iter().collect(),
    }))
}
