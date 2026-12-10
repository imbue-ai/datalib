//! Prototype DAG runner for the pipeline architecture described in
//! `dag-runner.md` (+ addendum). An in-process (optionally
//! local-subprocess) scheduler over disk artifacts — no cluster, no
//! scheduler service.

pub mod check;
pub mod cli;
pub mod events;
pub mod heavy_statements;
mod memory;
pub mod needed_files;
mod network_attempts;
mod problems_relay;
pub mod runs_sink;
pub mod scheduler;
pub mod slow_statements;
pub mod starter;
pub mod step;
pub mod subprocess;
pub mod supervisor;
pub mod version;

use datalib_step_graph::ArtifactPath;
pub use events::{Event, EventSink, NdjsonSink, StepProgress};
/// The graph of steps as the runner runs them.
pub type Graph = datalib_step_graph::Graph<StepRun>;
pub use scheduler::Runner;
pub use step::{ArtifactState, FailureKind, StepCtx, StepError, StepOutcome, StepRun, StepSpec};
