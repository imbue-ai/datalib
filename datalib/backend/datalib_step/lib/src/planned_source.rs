//! What a planned source is: the step's processors and the facts about
//! the source the step drivers need. `datalib-step`'s `dispatch` makes
//! one from a source's type and params; the drivers here run it.

use std::path::PathBuf;

use datalib_etl::processor::DataProcessor;
use datalib_etl_organize::{Function, Output, Reader, Source, Table};
use datalib_etl_render::all_at_once::AllAtOnce;
use datalib_source_common::{DownloadParams, Reach};

use crate::source_type::SourceType;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Ingest,
    Render,
}

/// A normalized, planned source: the step's processors plus the
/// resolved envelope facts the step driver needs.
pub struct PlannedSource {
    pub name: String,
    pub source_type: SourceType,
    /// The raw store: the ingest step's own tree, or for a render the
    /// tree its input names.
    pub raw_path: PathBuf,
    /// Whether the method the ingest step's params hold reaches a live
    /// origin or reads files on disk. `None` for a render.
    pub reach: Option<Reach>,
    /// Resolved rate-limit give-up bounds for the ingest step.
    pub download_params: DownloadParams,
    /// The step's params, which each download's `sync_runs` row records.
    pub params: serde_json::Value,
    pub processors: Processors,
}

/// What a planned source's step runs, by phase.
pub enum Processors {
    Ingest(Vec<Box<dyn DataProcessor>>),
    /// A download whose params say `common.download = false`: nothing to
    /// run, and the raw store it has is what it publishes.
    Kept,
    Render(Box<dyn Source>),
    /// A render that makes everything there is on every run.
    RenderAll(Box<dyn AllAtOnce>),
}

impl From<Box<dyn Source>> for Processors {
    fn from(source: Box<dyn Source>) -> Self {
        Processors::Render(source)
    }
}

impl From<Box<dyn AllAtOnce>> for Processors {
    fn from(source: Box<dyn AllAtOnce>) -> Self {
        Processors::RenderAll(source)
    }
}

/// A source with no documents: its render step counts the rows its download
/// keeps ([`SourceType::item_table`]) and files its problems.
pub struct RendersNothing(pub String);

#[async_trait::async_trait]
impl Source for RendersNothing {
    fn id(&self) -> &str {
        &self.0
    }
    fn version(&self) -> u32 {
        1
    }
    fn raw(&self) -> Vec<&'static Table> {
        Vec::new()
    }
    fn functions(&self) -> &'static [Function] {
        &[]
    }
    async fn build(&self, name: &str, _: &str, _: &Reader) -> anyhow::Result<Output> {
        anyhow::bail!("no function {name}")
    }
}

impl Processors {
    pub fn len(&self) -> usize {
        match self {
            Processors::Ingest(p) => p.len(),
            Processors::Kept => 0,
            Processors::Render(source) => source.functions().len(),
            Processors::RenderAll(_) => 1,
        }
    }

    /// What every node a render makes depends on besides its input; `None`
    /// for a download.
    pub fn declared_params(&self) -> Option<serde_json::Value> {
        match self {
            Processors::Ingest(_) | Processors::Kept => None,
            Processors::Render(source) => Some(crate::organize::declared_params(&**source)),
            Processors::RenderAll(source) => Some(crate::all_at_once::declared_params(&**source)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl std::fmt::Debug for PlannedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlannedSource")
            .field("name", &self.name)
            .field("source_type", &self.source_type)
            .field("raw_path", &self.raw_path)
            .field("processors", &self.processors.len())
            .finish_non_exhaustive()
    }
}
