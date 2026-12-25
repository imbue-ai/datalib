//! The shape from when a Perseus source had no raw store and its render
//! read the TEI files itself: `render_markdown` named a folder of them as
//! `common.input_path`. The rewrite gives the source an ingest step that
//! reads the folder (`fswalk.path`), and the render reads that step.
//!
//! A text edit: every comment and every other key survives. A source that
//! has an ingest step too, or whose `input_path` is not on a line of its
//! own, is refused, with what to write.

use std::collections::HashSet;
use std::ops::Range;

use anyhow::{bail, Context as _, Result};
use serde::Deserialize;
use toml::Spanned;

use crate::step_network::{command_line_end, last_header, line_end, line_start};

#[derive(Deserialize)]
struct View {
    #[serde(default)]
    groups: Vec<GroupView>,
    #[serde(default)]
    steps: Vec<StepView>,
}

#[derive(Deserialize)]
struct GroupView {
    id: String,
    #[serde(default)]
    r#type: Option<String>,
}

#[derive(Deserialize)]
struct StepView {
    #[serde(default)]
    id: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    inputs: Option<toml::Value>,
    #[serde(default)]
    params: ParamsView,
}

#[derive(Default, Deserialize)]
struct ParamsView {
    #[serde(default)]
    common: CommonView,
}

#[derive(Default, Deserialize)]
struct CommonView {
    #[serde(default)]
    input_path: Option<Spanned<toml::Value>>,
}

/// A Perseus render that reads a folder itself.
struct Folder {
    group: String,
    command: String,
    names_inputs: bool,
    has_ingest: bool,
    /// Where the folder is written, quotes included.
    path: Range<usize>,
}

fn folders(text: &str) -> Result<Vec<Folder>> {
    let view: View = toml::from_str(text).context("parse the config")?;
    let perseus = view
        .groups
        .iter()
        .filter(|g| g.r#type.as_deref() == Some("perseus"));
    let perseus: HashSet<&str> = perseus.map(|g| g.id.as_str()).collect();
    let ids: HashSet<&str> = view.steps.iter().map(|s| s.id.as_str()).collect();
    Ok(view
        .steps
        .iter()
        .filter_map(|step| {
            let group = step.id.strip_suffix("/render_markdown")?;
            let path = step.params.common.input_path.as_ref()?;
            perseus.contains(group).then(|| Folder {
                group: group.to_string(),
                command: step.command.clone(),
                names_inputs: step.inputs.is_some(),
                has_ingest: ids.contains(format!("{group}/ingest").as_str()),
                path: path.span(),
            })
        })
        .collect())
}

pub fn is_retired(text: &str) -> Result<bool> {
    Ok(!folders(text)?.is_empty())
}

pub fn rewrite(text: &str) -> Result<String> {
    let mut out = text.to_string();
    // Each edit moves what comes after it, so the file is read again.
    while let Some(folder) = folders(&out)?.into_iter().next() {
        out = give_an_ingest(&out, &folder)?;
    }
    Ok(out)
}

fn give_an_ingest(text: &str, folder: &Folder) -> Result<String> {
    let Folder { group, path, .. } = folder;
    let ingest = format!("{group}/ingest");
    let written = &text[path.clone()];
    let key = line_start(text, path.start)..line_end(text, path.end);
    let alone = text[key.start..path.start]
        .trim()
        .strip_suffix('=')
        .is_some_and(|k| matches!(k.trim(), "input_path" | "common.input_path"));
    let render = format!("{group}/render_markdown");
    let command = command_line_end(text, "steps", &render);
    let (Some(command), true, false, false) =
        (command, alone, folder.has_ingest, folder.names_inputs)
    else {
        bail!(
            "{render} reads the folder {written} itself, and Perseus's files are read by an \
             ingest step now: give the step {ingest} `fswalk.path = {written}`, in place of \
             any `github`, name it in the render's `inputs`, and delete the render's \
             `common.input_path`"
        );
    };
    let (header, _) = last_header(text, command).context("the render step has no header")?;
    let step = format!(
        "[[steps]]\nid = {}\ncommand = {}\nnetwork = \"any\"\n\n[steps.params.fswalk]\npath = {written}\n\n",
        quote(&ingest),
        quote(&folder.command.replace("run render_markdown", "run ingest")),
    );
    let gone = without_an_empty_table(text, key);
    Ok([
        &text[..header],
        &step,
        &text[header..command],
        &format!("\ninputs = [{}]", quote(&ingest)),
        &text[command..gone.start],
        &text[gone.end..],
    ]
    .concat())
}

/// `key`'s line, with the `[…]` line right above it where the key was all
/// its table held.
fn without_an_empty_table(text: &str, key: Range<usize>) -> Range<usize> {
    let above = line_start(text, key.start.saturating_sub(1));
    let is_header = text[above..key.start].trim().starts_with("[steps.params");
    let next = text[key.end..]
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty());
    let empty = next.is_none_or(|l| l.starts_with('['));
    if is_header && empty {
        above..key.end
    } else {
        key
    }
}

fn quote(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = r#"[[groups]]
id = "poems"
type = "perseus"

[[groups]]
id = "notes"
type = "markdown"

# the Greek ones
[[steps]]
id = "poems/render_markdown"
command = "datalib-step run render_markdown perseus"
network = "any"
reads = "files"

[steps.params]
alignment_pairs = [["perseus-grc2", "perseus-eng4"]]

[steps.params.common]
input_path = "~/tei"  # staged by hand

[[steps]]
id = "poems/embed"
command = "datalib-step run embed perseus"
inputs = ["poems/render_markdown"]
"#;

    const AFTER: &str = r#"[[groups]]
id = "poems"
type = "perseus"

[[groups]]
id = "notes"
type = "markdown"

# the Greek ones
[[steps]]
id = "poems/ingest"
command = "datalib-step run ingest perseus"
network = "any"

[steps.params.fswalk]
path = "~/tei"

[[steps]]
id = "poems/render_markdown"
command = "datalib-step run render_markdown perseus"
inputs = ["poems/ingest"]
network = "any"
reads = "files"

[steps.params]
alignment_pairs = [["perseus-grc2", "perseus-eng4"]]


[[steps]]
id = "poems/embed"
command = "datalib-step run embed perseus"
inputs = ["poems/render_markdown"]
"#;

    #[test]
    fn a_folder_the_render_read_is_an_ingest_steps() {
        assert_eq!(rewrite(BEFORE).unwrap(), AFTER);
        assert!(!is_retired(AFTER).unwrap());
    }

    #[test]
    fn a_source_with_a_download_as_well_is_refused_with_what_to_write() {
        let both = format!(
            "{BEFORE}\n[[steps]]\nid = \"poems/ingest\"\n\
             command = \"datalib-step run ingest perseus\"\nnetwork = \"any\"\n\
             [steps.params.github]\n"
        );
        let said = rewrite(&both).unwrap_err().to_string();
        assert!(said.contains("fswalk.path = \"~/tei\""), "{said}");
    }

    #[test]
    fn a_folder_written_inline_is_refused() {
        let inline = BEFORE.replace(
            "[steps.params.common]\ninput_path = \"~/tei\"  # staged by hand\n",
            "",
        );
        let inline = inline.replace(
            "[steps.params]\n",
            "[steps.params]\ncommon = { input_path = \"~/tei\" }\n",
        );
        assert!(is_retired(&inline).unwrap());
        assert!(rewrite(&inline).is_err());
    }
}
