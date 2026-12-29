//! The runner behind `datalib-pipeline`: it runs a config's steps as
//! subprocesses, in the order their `inputs` ask for, and reruns a step
//! when something it reads moved. It names no step program (README.md).

pub mod check;
pub mod events;
pub mod heavy_statements;
#[cfg(windows)]
mod job;
mod memory;
pub mod needed_files;
mod network_attempts;
mod problems_relay;
pub mod runs_sink;
pub mod scheduler;
pub mod slow_statements;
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
