//! A config from before an applet said what it may reach over the
//! network. Left out, an applet's `network` is now `"none"`, as a step's
//! is, so each applet gets the line that keeps it doing what it did:
//!
//! - `"any"` for `datalib-applet unified_grid_and_search_index`, which
//!   fetches the search model the first time it searches by meaning, and
//!   for an applet of another program, whose needs this cannot know.
//! - `"none"` for every other `datalib-applet` applet.
//!
//! A file is in the old shape when it has an applet and no applet writes
//! `network`. The edit is `step_network.rs`'s, on `[[applets]]`.

use anyhow::Result;
use datalib_config::Network;

use crate::step_network::{add_network, lacks_network};

/// The `datalib-applet` applets that fetch something.
const REACHING: &[&str] = &["unified_grid_and_search_index"];

/// `program` as the command splits it, so a path may still carry the
/// quotes around it.
fn is_datalib_applet(program: &str) -> bool {
    let program = program.trim_matches(['\'', '"']);
    program == "datalib-applet" || program.ends_with("/datalib-applet")
}

/// What an applet running `command` needs.
pub fn network_for(command: &str) -> Network {
    let argv: Vec<&str> = command.split_whitespace().collect();
    match argv.as_slice() {
        [program, applet, ..] if is_datalib_applet(program) && !REACHING.contains(applet) => {
            Network::None
        }
        _ => Network::Any,
    }
}

pub fn is_retired(text: &str) -> Result<bool> {
    lacks_network(text, "applets", network_for)
}

pub fn rewrite(text: &str) -> Result<String> {
    add_network(text, "applets", network_for)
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

[[applets]]
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
group = "unified_grid_and_search_index"

[[applets]]
id = "photos"
command = "/opt/datalib/bin/datalib-applet photos"  # the photos card

[applets.params]
tree = "lightroom"

[[applets]]
id = "mine"
command = "./system/packages/abc/bin/serve"
"#;

    fn network_of(text: &str, id: &str) -> Option<String> {
        let doc: toml::Value = toml::from_str(text).unwrap();
        doc["applets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"].as_str() == Some(id))
            .and_then(|s| s.get("network"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    /// Each applet keeps the network it had where it needs it, loses it
    /// where it does not, and a step is left alone. The index applet's id
    /// is its group's too, so the line must go in the applet's table.
    #[test]
    fn each_applet_gets_the_network_it_needs() {
        assert!(is_retired(BEFORE).unwrap());
        let out = rewrite(BEFORE).unwrap();
        for (id, want) in [
            ("unified_grid_and_search_index", "any"),
            ("photos", "none"),
            ("mine", "any"),
        ] {
            assert_eq!(network_of(&out, id).as_deref(), Some(want), "{id}:\n{out}");
        }
        assert!(
            out.contains("datalib-applet photos\"  # the photos card\nnetwork = \"none\"\n"),
            "{out}"
        );
        assert_eq!(out.matches("network = ").count(), 4, "{out}");
        assert!(!is_retired(&out).unwrap(), "{out}");
    }

    #[test]
    fn a_file_with_no_applets_is_left_alone() {
        let text = "[[steps]]\nid = \"a/b\"\ncommand = \"x\"\n";
        assert!(!is_retired(text).unwrap());
        assert_eq!(rewrite(text).unwrap(), text);
    }
}
