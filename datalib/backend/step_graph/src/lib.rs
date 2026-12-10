//! The steps a config declares and the graph they make: the config as
//! `datalib-pipeline` runs it, checked, for every program that has to
//! agree with the runner about it without linking the runner. Like the
//! runner, it names no step program (lint check 23).

pub mod artifact;
pub mod config_check;
pub mod graph;
pub mod locks;
pub mod spec;

pub use artifact::ArtifactPath;
pub use graph::Graph;
pub use spec::{Command, Run, StepId, StepSpec};
