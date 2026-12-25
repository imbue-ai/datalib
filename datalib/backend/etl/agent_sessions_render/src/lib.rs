//! What the agent-session render crates (claude_code, codex) share: a
//! transcript as a whole (`organize`), the item a transcript line becomes,
//! the folded block a run of tool traffic becomes, and the text helpers
//! both read their JSON with.

pub mod kinds;
pub mod organize;

use datalib_etl::blob_cas::extension_for_content_type;
use datalib_etl_agent_sessions::blobs::RecordBlobRow;
use datalib_etl_chat_common::normalize::json_pretty_sorted;
use datalib_etl_chat_common::types::{
    AuthorKind, FileKey, ItemKind, NormalizedAttachment, NormalizedChatItem,
};
use datalib_etl_render::blocks::{self, Block};
use datalib_id::Identity;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;
use serde_json::Value;

/// `it`, with `images` attached: each a `(ref, media type)` the download
/// filed an image's bytes under in the blob store, linked by its key.
pub fn with_images<'a>(
    mut it: NormalizedChatItem,
    images: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> NormalizedChatItem {
    it.attachments = images
        .into_iter()
        .map(|(ref_id, mime_type)| {
            let stem = ref_id.rsplit('/').next().unwrap_or(ref_id);
            let file_name = match extension_for_content_type(mime_type) {
                Some(ext) => format!("{stem}.{ext}"),
                None => stem.to_string(),
            };
            NormalizedAttachment {
                href: None,
                file_name: Some(file_name),
                mime_type: mime_type.map(str::to_string),
                byte_len: None,
                source_url: None,
                ref_id: Some(ref_id.to_string()),
                key: Some(FileKey::of::<RecordBlobRow>(ref_id)),
            }
        })
        .collect();
    if !it.attachments.is_empty() {
        it.kind = ItemKind::Attachment;
    }
    it
}

/// One item of a transcript, as chat-common renders it.
pub fn item(
    id: Identity,
    author_display: String,
    date_ms: Option<i64>,
    text: Vec<Block>,
    kind_label: Kind,
    is_aside: bool,
) -> NormalizedChatItem {
    NormalizedChatItem {
        author_kind: AuthorKind::Named,
        author_display,
        text,
        kind_label: Some(kind_label),
        is_aside,
        ..NormalizedChatItem::new(id, date_ms)
    }
}

/// Blocks folded under `summary`.
pub fn details(summary: &str, body: Vec<Block>) -> Vec<Block> {
    vec![blocks::fold(vec![blocks::text(summary)], body)]
}

/// A model's reasoning, folded.
pub fn thinking(thought: &str) -> Vec<Block> {
    details("Thinking", vec![Block::Quote(blocks::markdown(thought))])
}

/// Text the harness put into a session in the person's place (a
/// skill's instructions, a hook's note, a reminder), folded like a tool
/// step so its own headings stay shut until someone opens it.
pub fn harness_details(text: &str) -> Vec<Block> {
    details(&harness_summary(text), blocks::markdown(text))
}

/// What a harness message's fold says: the tag it opens with, the skill
/// it loaded, or its first line.
fn harness_summary(text: &str) -> String {
    const SKILL: &str = "Base directory for this skill:";
    const MAX_CHARS: usize = 80;
    let text = text.trim_start();
    if let Some(tag) = text
        .strip_prefix('<')
        .and_then(|rest| rest.split_once('>'))
        .map(|(tag, _)| tag)
        .filter(|tag| {
            !tag.is_empty()
                && tag.len() <= 40
                && tag
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' '))
        })
    {
        return tag.to_string();
    }
    let first = text.lines().next().unwrap_or_default();
    if let Some(dir) = first.strip_prefix(SKILL) {
        let name = dir.trim().trim_end_matches('/').rsplit('/').next();
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            return format!("Skill: {name}");
        }
    }
    let line = first.trim_start_matches('#').trim();
    if line.is_empty() {
        return "(no text)".to_string();
    }
    match line.char_indices().nth(MAX_CHARS) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_string(),
    }
}

/// At most `max_bytes` of `s`, cut on a char boundary, with a line
/// saying how much was left out and how to see it.
pub fn clamp(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n… [{} more bytes not shown; raise max_tool_result_bytes and re-render to see them]",
        &s[..end],
        s.len() - end
    )
}

/// The last path component of the working directory: what a person
/// would call the project.
pub fn project_of(cwd: &str) -> String {
    cwd.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_string()
}

/// The project a session ran in: its working directory, a place. Upstream
/// keeps no record of a project, so the directory is its key, and a
/// project moved or renamed on disk is a new node.
fn project_node(source_id: &str, kind: Kind, id: Identity) -> DataNodeRow {
    let name = project_of(&id.natural_key);
    DataNodeRow::new(id.uuid, source_id, kind)
        .named(Some(name))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// The session a sub-agent's transcript ran in, as that session's own
/// document describes itself, under the same project.
fn parent_session_node(source_id: &str, kind: Kind, id: Identity) -> DataNodeRow {
    DataNodeRow::new(id.uuid, source_id, kind).upstream(id.entity_kind, id.natural_key, None)
}

pub fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// A tool's JSON input or arguments as a code block, keys sorted;
/// empty when there is nothing in it to show.
pub fn json_block(v: &Value, max_bytes: usize) -> Vec<Block> {
    if json_is_empty(v) {
        return Vec::new();
    }
    blocks::code("json", &clamp(&json_pretty_sorted(v), max_bytes))
}

fn json_is_empty(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::String(s) => s.is_empty(),
        Value::Null => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool is named by whoever wrote it; its name cannot open a tag
    /// inside the summary.
    #[test]
    fn a_tool_named_in_markup_renders_escaped() {
        assert_eq!(
            blocks::draw(&details("Tool use: <script>x</script> & co", Vec::new())).trim_end(),
            "<details>\n\n<summary>Tool use: &lt;script&gt;x&lt;/script&gt; &amp; co</summary>\n\n</details>"
        );
    }

    #[test]
    fn long_tool_results_are_cut_and_say_so() {
        let s = "x".repeat(100);
        let out = clamp(&s, 10);
        assert!(out.starts_with("xxxxxxxxxx\n"));
        assert!(out.contains("90 more bytes"));
        assert_eq!(clamp("short", 10), "short");
        // Cut lands on a char boundary.
        let e = "é".repeat(10);
        assert!(clamp(&e, 3).starts_with("é\n"));
    }

    /// A loaded skill's instructions showed in full, headings and all,
    /// in an opened tool group, where every tool step shows one line.
    #[test]
    fn a_harness_message_folds_under_what_it_is() {
        let summary = |t: &str| {
            let out = blocks::draw(&harness_details(t));
            assert!(out.starts_with("<details>\n\n<summary>"), "{out}");
            assert!(out.contains(t.trim()), "the whole text opens: {out}");
            out.split("</summary>").next().unwrap()["<details>\n\n<summary>".len()..].to_string()
        };
        assert_eq!(
            summary(
                "Base directory for this skill: /a/skills/built-in-browser\n\n# Built-in browser"
            ),
            "Skill: built-in-browser"
        );
        assert_eq!(
            summary("<task-notification>\n<task-id>b1</task-id>"),
            "task-notification"
        );
        assert_eq!(
            summary("<permissions instructions>\nSandbox"),
            "permissions instructions"
        );
        assert_eq!(
            summary("<collaboration_mode># Collaboration Mode"),
            "collaboration_mode"
        );
        assert_eq!(
            summary("# AGENTS.md instructions for /src\n\nRules"),
            "AGENTS.md instructions for /src"
        );
        assert_eq!(
            summary("You are operating in a git worktree.\nPath: /x"),
            "You are operating in a git worktree."
        );
        let long = "x".repeat(100);
        assert_eq!(summary(&long), format!("{}…", "x".repeat(80)));
        assert_eq!(summary("<b>bold</b> text"), "b");
        assert_eq!(
            summary("<a href=\"x\">link</a>"),
            "&lt;a href=\"x\"&gt;link&lt;/a&gt;"
        );
    }

    #[test]
    fn project_is_the_last_path_component() {
        assert_eq!(project_of("/Users/picard/src/enterprise"), "enterprise");
        assert_eq!(project_of("/Users/picard/src/enterprise/"), "enterprise");
        assert_eq!(project_of("/"), "/");
    }
}
