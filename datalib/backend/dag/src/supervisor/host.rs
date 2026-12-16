//! What a process running the loop builds around it: the steps'
//! environment, and what it puts right when it takes the lock.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use datalib_config::DagConfig;
use datalib_supervisor_store::run_state::RunState;
use datalib_supervisor_store::store::Store;

/// The environment every step gets on top of the host's own, and the log
/// filter it was built with. Each invocation's id and "now" go on top.
pub struct StepEnv {
    pub vars: BTreeMap<String, String>,
    pub log_filter: String,
}

/// `binary_dir` is the host's override of the config's `binary_dir`.
pub fn step_env(cfg: &DagConfig, binary_dir: Option<&Path>, data_root: &Path) -> Result<StepEnv> {
    let mut vars = BTreeMap::new();
    vars.insert(
        "PATH".into(),
        datalib_config::step_path(cfg, binary_dir, data_root)?,
    );
    // A step's stdout is a pipe, and Python block-buffers a pipe by
    // default: its progress lines would arrive in 4KB lumps, long after
    // the stderr they belong beside. Rust and sh need no help.
    vars.insert("PYTHONUNBUFFERED".into(), "1".into());
    // The config's `[env]`, below each step's own `env`.
    vars.extend(cfg.env.clone());
    // A `RUST_LOG` already in the environment is a person's choice and
    // wins; else the config's level.
    let log_filter = std::env::var("RUST_LOG").unwrap_or_else(|_| cfg.log_filter());
    vars.insert("RUST_LOG".into(), log_filter.clone());
    Ok(StepEnv { vars, log_filter })
}

/// What [`take_over`] found to put right.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TakenOver {
    /// How many of that loop's invocations it closed as stopped, in the
    /// record.
    pub closed_invocations: u64,
    /// How many the run store still read as running, which it closed too.
    pub closed_in_history: u64,
}

/// For the process that has just taken `runner-lock`, before its first
/// loop: close the invocations a loop that died holding the lock left
/// open, in the record and in the run store, so no row reads its steps as
/// live. Holding the lock is what makes anything open a thing a dead loop
/// left.
pub async fn take_over(store: &Store, data_root: &Path) -> Result<TakenOver> {
    let why = "the loop running this ended without closing it; the next to take the lock did";
    let closed_invocations = store.close_abandoned_invocations(why).await?;
    let closed_in_history =
        datalib_runs::close_abandoned_invocations(data_root, RunState::Stopped.as_str(), why)
            .await
            .context("close the run store's open invocations")?;
    Ok(TakenOver {
        closed_invocations,
        closed_in_history,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_supervisor_store::record::InvocationRow;

    #[tokio::test]
    async fn what_a_dead_loop_left_open_is_closed_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).await.unwrap();
        store
            .open_invocation(&InvocationRow {
                id: "i1".into(),
                step: "a/raw".into(),
                started_at_utc: "2026-09-23T10:00:01+00:00".into(),
            })
            .await
            .unwrap();

        let taken = take_over(&store, root.path()).await.unwrap();
        assert_eq!(taken.closed_invocations, 1);
        assert!(store.running_invocations().await.unwrap().is_empty());
        assert_eq!(
            take_over(&store, root.path()).await.unwrap(),
            TakenOver::default()
        );
    }

    /// A config's `[env]` reaches every step; a config without one adds
    /// nothing.
    #[test]
    fn the_configs_env_reaches_every_step() {
        let with = datalib_config::parse("[env]\nSOME_KNOB = \"8,256\"\n").unwrap();
        let env = step_env(&with, None, Path::new("/root")).unwrap();
        assert_eq!(env.vars["SOME_KNOB"], "8,256");

        let without = datalib_config::parse("").unwrap();
        let env = step_env(&without, None, Path::new("/root")).unwrap();
        assert!(!env.vars.contains_key("SOME_KNOB"));
    }
}
