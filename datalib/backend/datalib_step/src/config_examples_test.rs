//! The checked-in example configs — `docs/user/config_examples/*.toml`,
//! `configs/dag_example.toml`, and the TOML the
//! agent config guide shows — have to load as the runner would and plan
//! as this binary would, so the documentation cannot drift from the real
//! schemas, and be in the shape `datalib-http` leaves as written. Every
//! `ingest` and `render_markdown` step's params go through
//! `dispatch::plan`, the same parse a sync performs.

use std::path::PathBuf;

fn example_config(repo_rel: &str) -> PathBuf {
    let r = runfiles::Runfiles::create().expect("runfiles tree");
    let rel = format!("_main/{repo_rel}");
    let path = r
        .rlocation(&rel)
        .unwrap_or_else(|| panic!("rlocation for {rel}"));
    assert!(path.exists(), "example config missing in runfiles: {rel}");
    path
}

/// A config the repo ships or documents whole is in the current shape:
/// one `datalib-http` would rewrite on sight is rewritten on every start
/// of a copy of it, with a `config.toml.bak` left beside it each time.
/// Not for a one-source stanza, which the app's upgrade would rightly
/// complete (a time-series source's index) once it sits in a config.
pub(crate) fn assert_current_shape(name: &str, path: &std::path::Path) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: read: {e}"));
    let upgrade = datalib_migrate_config::upgrade_unattended(&text);
    assert!(
        upgrade.done.is_empty() && upgrade.refused.is_empty(),
        "{name}: datalib-http would rewrite this config on load: {:?}{:?}",
        upgrade.done,
        upgrade
            .refused
            .iter()
            .map(|(why, e)| format!("{why}: {e:#}"))
            .collect::<Vec<_>>()
    );
    let (_, held) = datalib_migrate_config::held_network::rewrite(&text)
        .unwrap_or_else(|e| panic!("{name}: {e:#}"));
    assert!(
        held.is_empty(),
        "{name}: these reach the network though they fetch nothing: {held:?}"
    );
}

/// The one-time rewrite holds a library's steps to what this build
/// writes for them.
#[test]
fn the_one_time_rewrite_holds_a_step_as_its_entry_is_written() {
    use strum::VariantArray;
    let types = crate::source_type::SourceType::VARIANTS
        .iter()
        .map(|t| Some(t.as_str()))
        .chain([None]);
    for group_type in types {
        for &function in crate::function::Function::VARIANTS {
            assert_eq!(
                datalib_migrate_config::held_network::step_network(function.as_str(), group_type),
                crate::step_entry::network(function, group_type),
                "{function} under {group_type:?}"
            );
        }
    }
}

/// `name` is only used for panic messages.
pub(crate) fn validate_config(name: &str, path: &std::path::Path) {
    let (cfg, _data_root) = datalib_config::load(path)
        .unwrap_or_else(|e| panic!("{name}: failed to load as a DAG config: {e:#}"));
    let specs = datalib_step_graph::config_check::to_specs(&cfg)
        .unwrap_or_else(|e| panic!("{name}: to_specs: {e:#}"));
    datalib_step_graph::Graph::build(specs)
        .unwrap_or_else(|e| panic!("{name}: graph build: {e:#}"));

    let data_root = tempfile::tempdir().expect("tempdir");
    let found = crate::check::problems(&cfg, data_root.path());
    assert!(
        found.is_empty(),
        "{name}: a sync would refuse these steps' params:\n{}",
        found
            .iter()
            .map(|p| format!("{}: {}", p.step, p.message))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn example_configs_load_and_plan() {
    for name in [
        "docs/user/config_examples/sample_config.toml",
        "docs/user/config_examples/claude_only.toml",
        "docs/user/config_examples/all_sources.toml",
        // The walkthrough config AGENTS.md sends people to.
        "configs/dag_example.toml",
    ] {
        let path = example_config(name);
        validate_config(name, &path);
        assert_current_shape(name, &path);
    }
}

/// The config guide the app serves to agents (`/agent/config.md`) shows
/// one example config. An agent copies it, so a shape the loader has
/// retired there (it once said `sync = {}`) teaches every agent to write
/// a config that does not load.
#[test]
fn the_agent_config_guides_example_loads_and_plans() {
    let guide = std::fs::read_to_string(example_config(
        "datalib/backend/http/src/agent_config_guide.md",
    ))
    .expect("read the guide");
    let toml = guide
        .split("```toml\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("the guide has a ```toml block");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, toml).expect("write the example");
    validate_config("agent_config_guide.md", &path);
    assert_current_shape("agent_config_guide.md", &path);
    let check = datalib_step_graph::config_check::check_text(toml);
    assert!(
        !check
            .diagnostics
            .iter()
            .any(|d| d.severity.drops_the_entry()),
        "{:?}",
        check.diagnostics
    );
}

/// Same validation, applied to the manual-e2e live-golden config — which lives
/// OUTSIDE this repo (it names real accounts), in the private dir given by
/// `DATALIB_MANUAL_E2E_DIR`. See `docs/dev/testing.md`.
#[test]
#[ignore]
fn manual_e2e_config_loads_and_plans() {
    let dir = std::env::var("DATALIB_MANUAL_E2E_DIR").expect(
        "set DATALIB_MANUAL_E2E_DIR to the private manual-e2e data dir \
         (the one holding dag.toml + sources/ + snapshots/)",
    );
    let path = std::path::PathBuf::from(dir).join("dag.toml");
    assert!(
        path.exists(),
        "missing {} — expected the DAG-format config in the manual-e2e data dir",
        path.display()
    );
    // As the bake does: the config as `datalib-http` would leave it.
    let up = datalib_migrate_config::upgrade_unattended(
        &std::fs::read_to_string(&path).expect("read dag.toml"),
    );
    assert!(
        up.refused.is_empty(),
        "dag.toml: a rewrite refused: {:?}",
        up.refused
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let upgraded = dir.path().join("dag.toml");
    std::fs::write(&upgraded, &up.text).expect("write the upgraded config");
    validate_config("dag.toml", &upgraded);
}
