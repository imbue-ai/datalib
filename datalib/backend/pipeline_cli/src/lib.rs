//! `datalib-pipeline`'s command line and the config its `init` writes: what
//! a person or another program types and reads, here rather than in the
//! runner, so `datalib-step`'s help can quote a `datalib-pipeline` command,
//! and its append be checked against `init`'s config, without linking the
//! runner.

pub mod cli;
pub mod starter;
