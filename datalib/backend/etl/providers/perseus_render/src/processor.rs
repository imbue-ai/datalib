//! The render step for the perseus source, as its planner gives it.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_perseus_config::PerseusRenderConfig;

use crate::organize::Perseus;

pub fn plan_render(ctx: PlanContext, config: PerseusRenderConfig) -> Result<Box<dyn Source>> {
    if let Some(folder) = &config.common.input_path {
        anyhow::bail!(
            "perseus `common.input_path` is not read any more: give the folder to an \
             ingest step, as its `fswalk.path`: {}",
            folder.display()
        );
    }
    Ok(Box::new(Perseus::new(ctx.name, &config.alignment_pairs)))
}
