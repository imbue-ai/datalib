//! Where a running loop re-reads its graph, so a source added to the
//! config, or a step edited in it, is used by the run already going
//! rather than the next one. How the loop carries its state from
//! one graph to the next is in `round.rs`.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::step::StepRun;
use crate::Graph;
use datalib_step_graph::config_check;

/// Called when the loop starts, whenever the config is announced as
/// changed, and whenever the loop finds a request or a job it has not
/// seen; the loop compares what it gets with the graph it has.
pub trait GraphSource: Send + Sync {
    fn load(&self) -> Result<Graph>;
}

pub struct ConfigFile {
    path: PathBuf,
}

impl ConfigFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl GraphSource for ConfigFile {
    fn load(&self) -> Result<Graph> {
        let text = std::fs::read_to_string(&self.path)
            .with_context(|| format!("read {}", self.path.display()))?;
        let checked = config_check::check_text(&text);
        anyhow::ensure!(
            !checked.is_fatal(),
            "{} is not a config: nothing in it could be read",
            self.path.display()
        );
        Ok(checked.graph.map_run(StepRun::Subprocess))
    }
}
