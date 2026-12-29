//! The grid index's step is handed the config's groups and steps, and
//! runs again when they change, only when its entry says
//! `config_entries = true`: it gives each a row, so a search can start
//! from a group, a step or a source's data. A file is in the old shape
//! when a step running `datalib-step run unified_grid_and_search_index`
//! leaves the line out; the line goes after its `command`, as
//! `step_network.rs` adds `network`.

use anyhow::{bail, Context as _, Result};

use crate::step_network::command_line_end;

/// The ids of the index steps that do not say `config_entries`.
fn unsaid(text: &str) -> Result<Vec<String>> {
    let doc: toml::Value = toml::from_str(text).context("parse the config")?;
    let steps = doc
        .get("steps")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(steps
        .iter()
        .filter(|s| s.get("config_entries").is_none())
        .filter(|s| {
            s.get("command")
                .and_then(|c| c.as_str())
                .is_some_and(runs_the_index)
        })
        .filter_map(|s| Some(s.get("id")?.as_str()?.to_string()))
        .collect())
}

fn runs_the_index(command: &str) -> bool {
    let argv = shlex::split(command).unwrap_or_default();
    let program = argv
        .first()
        .map_or("", |p| p.rsplit('/').next().unwrap_or(p));
    program == "datalib-step"
        && argv.get(1).map(String::as_str) == Some("run")
        && argv.get(2).map(String::as_str) == Some("unified_grid_and_search_index")
}

pub fn is_retired(text: &str) -> Result<bool> {
    Ok(!unsaid(text)?.is_empty())
}

pub fn rewrite(text: &str) -> Result<String> {
    let mut out = text.to_string();
    let mut by_hand = Vec::new();
    for id in unsaid(text)? {
        match command_line_end(&out, "steps", &id) {
            Some(at) => out.insert_str(at, "\nconfig_entries = true"),
            None => by_hand.push(id),
        }
    }
    if !by_hand.is_empty() {
        bail!(
            "these steps' `command` is not one line this rewrite can add \
             `config_entries = true` to: {}",
            by_hand.join(", ")
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = r#"[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "mail/ingest"
command = "datalib-step run ingest email"
network = "any"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
inputs = ["*/render_markdown"]
command = "/opt/datalib/bin/datalib-step run unified_grid_and_search_index"  # the index
network = "none"
"#;

    /// The index step gets the line after its command, its comment kept,
    /// and no other step does; a second run finds nothing to do.
    #[test]
    fn the_index_step_asks_for_the_config_entries() {
        assert!(is_retired(BEFORE).unwrap());
        let out = rewrite(BEFORE).unwrap();
        assert!(
            out.contains("unified_grid_and_search_index\"  # the index\nconfig_entries = true\n"),
            "{out}"
        );
        assert_eq!(out.matches("config_entries").count(), 1, "{out}");
        assert!(!is_retired(&out).unwrap(), "{out}");
    }

    #[test]
    fn a_file_with_no_index_step_is_left_alone() {
        let text = "[[steps]]\nid = \"a/b\"\ncommand = \"x\"\n";
        assert!(!is_retired(text).unwrap());
    }
}
