//! A step that leaves out `network` reaches whatever the machine does
//! (`"any"`), and every step this build writes says so. A file is in the
//! old shape when any step leaves the line out, whether it was written
//! before steps said what they reach or by hand since; each such step
//! gets `network = "any"`, which is what it does already. A step that
//! names its `network` is left as it is.
//!
//! A text edit: the line goes after the step's `command`, and every
//! comment survives. A step whose `command` is not one line is refused,
//! naming it; it reaches the same either way.

use anyhow::{bail, Context as _, Result};
use datalib_config::Network;

/// The ids of the entries of `table` (`steps`, `applets`) that do not
/// name their `network`.
fn unnamed(text: &str, table: &str) -> Result<Vec<String>> {
    let doc: toml::Value = toml::from_str(text).context("parse the config")?;
    let tables = doc
        .get(table)
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(tables
        .iter()
        .filter(|s| s.get("network").is_none())
        .filter_map(|s| Some(s.get("id")?.as_str()?.to_string()))
        .collect())
}

pub(crate) fn lacks_network(text: &str, table: &str) -> Result<bool> {
    Ok(!unnamed(text, table)?.is_empty())
}

/// Add `network = "any"` after the one-line `command` of every entry of
/// `table` that does not name its `network`.
pub(crate) fn add_network(text: &str, table: &str) -> Result<String> {
    let any = quote(Network::Any.as_str());
    let mut out = text.to_string();
    let mut by_hand = Vec::new();
    for id in unnamed(text, table)? {
        match command_line_end(&out, table, &id) {
            Some(at) => out.insert_str(at, &format!("\nnetwork = {any}")),
            None => by_hand.push(format!("{id} (add `network = {any}`)")),
        }
    }
    if !by_hand.is_empty() {
        bail!(
            "these {table}' `command` is not one line this rewrite can add to: {}",
            by_hand.join(", ")
        );
    }
    Ok(out)
}

pub fn is_retired(text: &str) -> Result<bool> {
    lacks_network(text, "steps")
}

pub fn rewrite(text: &str) -> Result<String> {
    add_network(text, "steps")
}

fn quote(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

pub(crate) fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

pub(crate) fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// Where the last header line before `at` starts, and that line trimmed:
/// the table a key at `at` belongs to. A group and an applet may share an
/// id, so an `id` line alone does not say whose it is.
pub(crate) fn last_header(text: &str, at: usize) -> Option<(usize, &str)> {
    let mut found = None;
    let mut start = 0;
    while start < at {
        let end = line_end(text, start);
        let line = text[start..end].trim();
        if line.starts_with('[') {
            found = Some((start, line.split('#').next().unwrap_or_default().trim()));
        }
        start = end;
    }
    found
}

/// The end of the one-line `command = "…"` of the entry of `table` with
/// `id`, before its newline. The entry runs from its `[[<table>]]` header
/// to the next header of any kind.
pub(crate) fn command_line_end(text: &str, table: &str, id: &str) -> Option<usize> {
    let id_line = format!("id = {}", quote(id));
    let wanted = format!("[[{table}]]");
    let header = text
        .match_indices(&id_line)
        .map(|(i, _)| i)
        .filter(|&i| text[line_start(text, i)..i].trim().is_empty())
        .filter_map(|i| last_header(text, i))
        .find(|&(_, name)| name == wanted)?
        .0;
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

    /// Every step that does not name its `network` gets `"any"`, which is
    /// what it reaches without the line; the comments stay.
    #[test]
    fn each_unnamed_step_gets_any() {
        assert!(is_retired(BEFORE).unwrap());
        let out = rewrite(BEFORE).unwrap();
        for id in [
            "mail/ingest",
            "mail/render_markdown",
            "poems/render_markdown",
            "unified_grid_and_search_index/unified_grid_and_search_index",
            "mail/embed",
            "mine/thing",
        ] {
            assert_eq!(network_of(&out, id).as_deref(), Some("any"), "{id}:\n{out}");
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

    /// A step that names its `network` keeps it, `"none"` included, and
    /// one beside it that does not gets `"any"`.
    #[test]
    fn a_named_network_is_kept_and_an_unnamed_one_written() {
        let text = r#"[[steps]]
id = "mail/render_markdown"
command = "datalib-step run render_markdown email"
network = "none"

[[steps]]
id = "mine/thing"
command = "./bin/thing"
"#;
        assert!(is_retired(text).unwrap());
        let out = rewrite(text).unwrap();
        assert_eq!(
            network_of(&out, "mail/render_markdown").as_deref(),
            Some("none")
        );
        assert_eq!(network_of(&out, "mine/thing").as_deref(), Some("any"));
        assert_eq!(out.matches("network = ").count(), 2, "{out}");
        assert!(!is_retired(&out).unwrap(), "{out}");
    }

    /// A file where every step names its `network` is in this build's
    /// shape.
    #[test]
    fn a_file_where_every_step_names_its_network_is_left_alone() {
        let text = r#"[[steps]]
id = "mail/ingest"
command = "datalib-step run ingest email"
network = "any"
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
