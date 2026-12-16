//! An applet that leaves out `network` reaches whatever the machine does
//! (`"any"`), as a step does, and every applet this build writes says so.
//! A file is in the old shape when any applet leaves the line out; each
//! such applet gets `network = "any"`. The edit is `step_network.rs`'s, on
//! `[[applets]]`.

use anyhow::Result;

use crate::step_network::{add_network, lacks_network};

pub fn is_retired(text: &str) -> Result<bool> {
    lacks_network(text, "applets")
}

pub fn rewrite(text: &str) -> Result<String> {
    add_network(text, "applets")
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

[[applets]]
id = "kept"
command = "datalib-applet contacts"
network = "none"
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

    /// Every applet that does not name its `network` gets `"any"`, one
    /// that names `"none"` keeps it, and a step is left alone. The index
    /// applet's id is its group's too, so the line must go in the applet's
    /// table.
    #[test]
    fn each_unnamed_applet_gets_any() {
        assert!(is_retired(BEFORE).unwrap());
        let out = rewrite(BEFORE).unwrap();
        for (id, want) in [
            ("unified_grid_and_search_index", "any"),
            ("photos", "any"),
            ("mine", "any"),
            ("kept", "none"),
        ] {
            assert_eq!(network_of(&out, id).as_deref(), Some(want), "{id}:\n{out}");
        }
        assert!(
            out.contains("datalib-applet photos\"  # the photos card\nnetwork = \"any\"\n"),
            "{out}"
        );
        assert_eq!(out.matches("network = ").count(), 5, "{out}");
        assert!(!is_retired(&out).unwrap(), "{out}");
    }

    #[test]
    fn a_file_with_no_applets_is_left_alone() {
        let text = "[[steps]]\nid = \"a/b\"\ncommand = \"x\"\n";
        assert!(!is_retired(text).unwrap());
        assert_eq!(rewrite(text).unwrap(), text);
    }
}
