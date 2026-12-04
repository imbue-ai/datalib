//! A config from before a step said what it may reach over the network.
//! Left out, `network` is now `"none"`, so each step gets the line that
//! keeps it doing what it did:
//!
//! - `"any"` for a `datalib-step` ingest, which reaches its service or
//!   fetches the remote media a person let load; for `embed`, which
//!   fetches its model the first time and may run on Modal; for a
//!   `render_markdown` of perseus, which fetches its model the first time;
//!   and for every step of another program, whose needs this cannot know.
//! - `"none"` for every other `datalib-step` step: render, the indexes,
//!   the embedding map.
//!
//! A file is in the old shape when it has a step and no step writes
//! `network`; a file this build wrote always has one. A text edit: the
//! line goes after the step's `command`, and every comment survives. A
//! step whose `command` is not one line is refused, naming it.

use anyhow::{bail, Context as _, Result};
use datalib_config::Network;

use crate::retired::is_datalib_step;

/// The functions of `datalib-step` that need the network whatever their
/// source type.
const REACHING: &[&str] = &["ingest", "embed"];

/// The source types whose `render_markdown` fetches a model.
const RENDERS_FETCHING: &[&str] = &["perseus"];

/// What a step running `command` needs.
pub fn network_for(command: &str) -> Network {
    let argv: Vec<&str> = command.split_whitespace().collect();
    match argv.as_slice() {
        [program, "run", function, rest @ ..] if is_datalib_step(program) => {
            let fetching_render =
                *function == "render_markdown" && rest.iter().any(|w| RENDERS_FETCHING.contains(w));
            if REACHING.contains(function) || fetching_render {
                Network::Any
            } else {
                Network::None
            }
        }
        _ => Network::Any,
    }
}

struct Step {
    id: String,
    network: Network,
}

fn steps(text: &str) -> Result<Option<Vec<Step>>> {
    let doc: toml::Value = toml::from_str(text).context("parse the config")?;
    let tables = doc
        .get("steps")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if tables.is_empty() || tables.iter().any(|s| s.get("network").is_some()) {
        return Ok(None);
    }
    Ok(Some(
        tables
            .iter()
            .filter_map(|s| {
                let id = s.get("id")?.as_str()?;
                let command = s.get("command")?.as_str()?;
                Some(Step {
                    id: id.to_string(),
                    network: network_for(command),
                })
            })
            .collect(),
    ))
}

pub fn is_retired(text: &str) -> Result<bool> {
    Ok(steps(text)?.is_some())
}

pub fn rewrite(text: &str) -> Result<String> {
    let Some(steps) = steps(text)? else {
        return Ok(text.to_string());
    };
    let mut out = text.to_string();
    let mut by_hand = Vec::new();
    for Step { id, network } in steps {
        match command_line_end(&out, &id) {
            Some(at) => out.insert_str(at, &format!("\nnetwork = {}", quote(network.as_str()))),
            None => by_hand.push(format!(
                "{id} (add `network = {}`)",
                quote(network.as_str())
            )),
        }
    }
    if !by_hand.is_empty() {
        bail!(
            "these steps' `command` is not one line this rewrite can add to: {}",
            by_hand.join(", ")
        );
    }
    Ok(out)
}

fn quote(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// The end of the one-line `command = "…"` of the step with `id`, before
/// its newline. The step's table runs from its `[[steps]]` header to the
/// next header of any kind.
fn command_line_end(text: &str, id: &str) -> Option<usize> {
    let id_line = format!("id = {}", quote(id));
    let at_id = text
        .match_indices(&id_line)
        .map(|(i, _)| i)
        .find(|&i| text[line_start(text, i)..i].trim().is_empty())?;
    let header = text[..at_id].rfind("[[steps]]")?;
    let mut at = line_end(text, header);
    while at < text.len() {
        let end = line_end(text, at);
        let line = text[at..end].trim();
        if line.starts_with('[') {
            return None;
        }
        if let Some(value) = line
            .strip_prefix("command")
            .and_then(|rest| rest.trim_start().strip_prefix('='))
        {
            let value = value.trim();
            let one_line = (value.starts_with('"') && !value.starts_with("\"\"\""))
                || (value.starts_with('\'') && !value.starts_with("'''"));
            return one_line.then(|| at + text[at..end].trim_end_matches(['\n', '\r']).len());
        }
        at = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = r#"[[groups]]
id = "mail"
type = "email"

[[groups]]
id = "poems"
type = "perseus"

# what the grid reads
[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "mail/ingest"
command = "datalib-step run ingest email"  # Gmail

[steps.params.gmail]
user_id = "me"

[[steps]]
command = "datalib-step run render_markdown email"
id = "mail/render_markdown"
inputs = ["mail/ingest"]
reads = "files"

[[steps]]
id = "poems/render_markdown"
command = "datalib-step run render_markdown perseus"
inputs = ["poems/ingest"]

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
inputs = ["*/render_markdown"]

[[steps]]
id = "mail/embed"
command = "datalib-step run embed"
inputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]

[[steps]]
id = "mine/thing"
command = "./system/packages/abc/bin/thing"
"#;

    fn network_of(text: &str, id: &str) -> Option<String> {
        let doc: toml::Value = toml::from_str(text).unwrap();
        doc["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"].as_str() == Some(id))
            .and_then(|s| s.get("network"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    /// Each step keeps the network it had before `network` existed, where
    /// it needs it, and loses it where it does not; the comments stay.
    #[test]
    fn each_step_gets_the_network_it_needs() {
        assert!(is_retired(BEFORE).unwrap());
        let out = rewrite(BEFORE).unwrap();
        for (id, want) in [
            ("mail/ingest", "any"),
            ("mail/render_markdown", "none"),
            ("poems/render_markdown", "any"),
            (
                "unified_grid_and_search_index/unified_grid_and_search_index",
                "none",
            ),
            ("mail/embed", "any"),
            ("mine/thing", "any"),
        ] {
            assert_eq!(network_of(&out, id).as_deref(), Some(want), "{id}:\n{out}");
        }
        assert!(
            out.contains(
                "command = \"datalib-step run ingest email\"  # Gmail\nnetwork = \"any\"\n"
            ),
            "{out}"
        );
        assert!(out.contains("# what the grid reads\n"), "{out}");
        assert!(!is_retired(&out).unwrap(), "{out}");
    }

    /// A file where any step says already is in this build's shape: a step
    /// that leaves it out there means `"none"`, as written.
    #[test]
    fn a_file_where_a_step_names_its_network_is_left_alone() {
        let text = r#"[[steps]]
id = "mail/ingest"
command = "datalib-step run ingest email"
network = "any"

[[steps]]
id = "mine/thing"
command = "./bin/thing"
"#;
        assert!(!is_retired(text).unwrap());
        assert_eq!(rewrite(text).unwrap(), text);
    }

    #[test]
    fn a_file_with_no_steps_is_left_alone() {
        assert!(!is_retired("[[groups]]\nid = \"a\"\n").unwrap());
    }

    #[test]
    fn a_command_over_several_lines_is_refused_by_name() {
        let text =
            "[[steps]]\nid = \"a/b\"\ncommand = \"\"\"\ndatalib-step run ingest email\"\"\"\n";
        let err = rewrite(text).unwrap_err().to_string();
        assert!(err.contains("a/b"), "{err}");
    }
}
