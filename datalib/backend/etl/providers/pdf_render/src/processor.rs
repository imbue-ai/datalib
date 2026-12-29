//! The render step for the pdf source: its planner.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_pdf_config::PdfRenderConfig;

use crate::organize::Pdf;

pub fn plan_render(ctx: PlanContext, _config: PdfRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Pdf {
        source_id: ctx.name,
    }))
}
