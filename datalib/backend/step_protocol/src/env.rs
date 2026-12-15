//! The names of the environment variables the runner sets for a step
//! (`step_protocol.md` §"What your command receives"). [`Invocation`]
//! reads them; the runner sets them by these names.
//!
//! [`Invocation`]: crate::Invocation

macro_rules! names {
    ($($(#[$meta:meta])* $name:ident),* $(,)?) => {
        $($(#[$meta])* pub const $name: &str = stringify!($name);)*
        /// Every variable the runner sets for a step.
        pub const ALL: &[&str] = &[$($name),*];
    };
}

names! {
    /// The step's id, and the one tree under the data root it writes.
    DATALIB_DAG_STEP,
    /// This invocation: the id its rows in `system/runs/runs.sqlite`
    /// carry. Stamp it into anything you write that should be joinable
    /// back to the invocation's log.
    DATALIB_DAG_INVOCATION_ID,
    /// The old name of [`DATALIB_DAG_INVOCATION_ID`], set to the same id
    /// for a step that still reads it.
    DATALIB_DAG_RUN_ID,
    /// Which attempt this is, from `1`.
    DATALIB_DAG_ATTEMPT,
    /// The data root, absolute; also the step's working directory.
    DATALIB_DAG_DATA_ROOT,
    /// The step's `params`, as JSON; unset when it has none.
    DATALIB_DAG_PARAMS,
    /// The step's inputs, one per line, relative to the data root.
    DATALIB_DAG_INPUTS,
    /// The inputs whose version moved since the step last succeeded.
    DATALIB_DAG_CHANGED_INPUTS,
    /// The inputs whose producer's last run did not succeed.
    DATALIB_DAG_FAILED_INPUTS,
    /// A JSON object: input → the version the step was started against.
    DATALIB_READS,
    /// The config's groups and steps as JSON ([`crate::ConfigEntries`]),
    /// set only for a step whose entry says `config_entries = true`.
    DATALIB_DAG_CONFIG_ENTRIES,
    /// When the oldest open request this invocation serves was opened,
    /// or the job that started it (RFC 3339), so every output stamped for
    /// one sync agrees. Prefer it over the step's own clock.
    DATALIB_DAG_NOW,
}

/// The variables a step's params name under a key ending in `_env_var`
/// (`key_env_var = "WHATSAPP_KEY"`), at any depth: the step reads a
/// secret from each, so it is handed them.
pub fn env_vars_named_in(params_json: &str) -> Vec<String> {
    fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    match value {
                        serde_json::Value::String(name) if key.ends_with("_env_var") => {
                            out.push(name.clone())
                        }
                        _ => walk(value, out),
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|i| walk(i, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(params_json) {
        walk(&v, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variables_a_steps_params_name_are_found_at_any_depth() {
        let params = r#"{"key_env_var":"A","backup":{"aep_env_var":"B","path":"~/x"},
                         "list":[{"token_env_var":"C"}],"env_var_note":"not one"}"#;
        let mut named = env_vars_named_in(params);
        named.sort();
        assert_eq!(named, ["A", "B", "C"]);
        assert!(env_vars_named_in("not json").is_empty());
    }
}
