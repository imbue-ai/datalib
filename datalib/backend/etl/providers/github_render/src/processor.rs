//! The render step for the github source.

use anyhow::Result;
use datalib_etl::processor::PlanContext;
use datalib_etl_forge_render_common::organize::Forge;
use datalib_etl_github_config::GithubRenderConfig;
use datalib_etl_organize::Source;

pub fn plan_render(ctx: PlanContext, config: GithubRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Forge {
        profile: &crate::raw::GITHUB,
        files_in: datalib_etl::blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}
