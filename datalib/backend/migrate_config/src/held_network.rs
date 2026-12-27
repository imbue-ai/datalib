//! Run once, at a library's first boot on the build whose mac sandbox is on
//! by default (`datalib_step_sandbox`): each of Datalib's own steps and
//! applets that fetches nothing goes from `network = "any"` to `"none"`,
//! the value the wizard and `datalib-step examples` write for it. Every
//! other entry is left as it is, and so is one that already says `"none"`.
//!
//! Not an unattended rewrite: a file in the new shape and one a person
//! later set back to `"any"` look the same, so `datalib-http` runs this
//! once per library and keeps a marker in `system/`.

use anyhow::{Context as _, Result};
use datalib_config::Network;
use serde::Deserialize;
use toml::Spanned;

use crate::retired::is_datalib_step;

/// The `datalib-step` functions that fetch, with the group type they
/// fetch under (`None`: any type). Mirrors `step_entry::network` in
/// `datalib-step`, which a test there holds this to.
const FETCHING_FUNCTIONS: &[(Option<&str>, &str)] = &[
    (None, "ingest"),
    (None, "embed"),
    (None, "embed_images"),
    (Some("perseus"), "render_markdown"),
];

/// The `datalib-applet` applets that fetch: the grid's fetches the search
/// model the first time it searches by meaning.
const FETCHING_APPLETS: &[&str] = &["unified_grid_and_search_index"];

/// What `datalib-step run <function> [<group_type>]` reaches.
pub fn step_network(function: &str, group_type: Option<&str>) -> Network {
    let fetches = FETCHING_FUNCTIONS
        .iter()
        .any(|&(t, f)| f == function && (t.is_none() || t == group_type));
    if fetches {
        Network::Any
    } else {
        Network::None
    }
}

#[derive(Deserialize)]
struct Doc {
    #[serde(default)]
    steps: Vec<Entry>,
    #[serde(default)]
    applets: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    command: Option<String>,
    network: Option<Spanned<String>>,
}

/// What `command` reaches, when it runs one of Datalib's own programs.
fn own_network(command: &str) -> Option<Network> {
    let argv = shlex::split(command)?;
    match argv.as_slice() {
        [program, run, function, rest @ ..] if is_datalib_step(program) && run == "run" => {
            let group_type = rest.first().filter(|t| !t.starts_with('-'));
            Some(step_network(function, group_type.map(String::as_str)))
        }
        [program, applet, ..]
            if program == "datalib-applet" || program.ends_with("/datalib-applet") =>
        {
            Some(if FETCHING_APPLETS.contains(&applet.as_str()) {
                Network::Any
            } else {
                Network::None
            })
        }
        _ => None,
    }
}

/// `text` with each of Datalib's own entries that fetches nothing held to
/// no network, and the ids it changed, steps then applets.
pub fn rewrite(text: &str) -> Result<(String, Vec<String>)> {
    let doc: Doc = toml::from_str(text).context("parse the config")?;
    let any = Network::Any.as_str();
    let mut spans: Vec<(std::ops::Range<usize>, String)> = doc
        .steps
        .iter()
        .chain(&doc.applets)
        .filter_map(|e| {
            let network = e.network.as_ref()?;
            let wanted = own_network(e.command.as_deref()?)?;
            (network.get_ref() == any && wanted == Network::None)
                .then(|| (network.span(), e.id.clone()))
        })
        .collect();
    spans.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
    let mut out = text.to_string();
    let none = toml::Value::String(Network::None.as_str().to_string()).to_string();
    for (span, _) in &spans {
        out.replace_range(span.clone(), &none);
    }
    spans.reverse();
    Ok((out, spans.into_iter().map(|(_, id)| id).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = r#"[[groups]]
id = "poems"
type = "perseus"

[[steps]]
id = "mail/ingest"
command = "datalib-step run ingest email"
network = "any"

[[steps]]
id = "mail/render_markdown"
command = "datalib-step run render_markdown email"
network = "any"  # what Dec 9 wrote

[[steps]]
id = "poems/render_markdown"
command = "datalib-step run render_markdown perseus"
network = "any"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "./system/bin/datalib-step run unified_grid_and_search_index"
network = 'any'

[[steps]]
id = "mine/fetch"
command = "python3 fetch.py"
network = "any"

[[steps]]
id = "mail/embed"
command = "datalib-step run embed email"
network = "none"

[[applets]]
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "any"

[[applets]]
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"
network = "any"
"#;

    #[test]
    fn only_datalib_s_own_entries_that_fetch_nothing_are_held() {
        let (after, ids) = rewrite(BEFORE).unwrap();
        assert_eq!(
            ids,
            [
                "mail/render_markdown",
                "unified_grid_and_search_index/unified_grid_and_search_index",
                "datalib_contacts",
            ]
        );
        let expected = BEFORE
            .replace(
                "network = \"any\"  # what Dec 9 wrote",
                "network = \"none\"  # what Dec 9 wrote",
            )
            .replace("network = 'any'", "network = \"none\"")
            .replace(
                "datalib-applet datalib_contacts\"\nnetwork = \"any\"",
                "datalib-applet datalib_contacts\"\nnetwork = \"none\"",
            );
        assert_eq!(after, expected);
        assert_eq!(rewrite(&after).unwrap(), (after.clone(), Vec::new()));
    }
}
