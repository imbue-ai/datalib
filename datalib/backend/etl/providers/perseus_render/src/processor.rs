//! The render step for the perseus source: its planner and what it plans,
//! which reads the TEI files and makes the whole work every run.

use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use datalib_etl::processor::PlanContext;
use datalib_etl::progress::Progress;
use datalib_etl_perseus_config::PerseusRenderConfig;
use datalib_etl_render::all_at_once::AllAtOnce;
use datalib_etl_render::node_parts::NodeParts;

use crate::render::{align, parse, render, RENDER_VERSION};

pub fn plan_render(ctx: PlanContext, config: PerseusRenderConfig) -> Result<Box<dyn AllAtOnce>> {
    let pairs = config.alignment_pairs.iter();
    Ok(Box::new(PerseusRender {
        source_id: ctx.name,
        input_path: config.common.input_or_raw_path().to_path_buf(),
        pairs: pairs.map(|[a, b]| (a.clone(), b.clone())).collect(),
    }))
}

struct PerseusRender {
    source_id: String,
    /// The TEI files: what the ingest step fetched, or a folder of them.
    input_path: PathBuf,
    pairs: Vec<(String, String)>,
}

impl AllAtOnce for PerseusRender {
    fn version(&self) -> u32 {
        RENDER_VERSION
    }

    fn params(&self) -> String {
        serde_json::json!({ "alignment_pairs": self.pairs }).to_string()
    }

    fn make(&self, progress: &Progress) -> Result<Vec<NodeParts>> {
        let parsed = parse::parse(&self.input_path)
            .with_context(|| format!("perseus parse {}", self.input_path.display()))?;
        // Aligning is opt-in, and async for the model it loads.
        let alignments = tokio::runtime::Handle::current()
            .block_on(align::align_all(&parsed, &self.pairs))
            .context("perseus align_all")?;
        let mut nodes = render::containers(&parsed, &self.source_id)?;
        render::render_all(
            &parsed,
            &alignments,
            &self.source_id,
            progress,
            &mut |doc| {
                ensure!(!doc.rows.is_empty(), "it has no rows: {:?}", doc.problems);
                nodes.extend(doc.into_parts()?);
                Ok(())
            },
        )?;
        Ok(nodes)
    }
}
