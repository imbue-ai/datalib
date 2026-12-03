//! What the agent-session render crates (claude_code, codex) share: the
//! paged read of the store (`paged`), the item a transcript line
//! becomes, the folded block a run of tool traffic becomes, and the text
//! helpers both read their JSON with.

pub mod kinds;
mod paged;

pub use paged::{render_paged, titles, PagedOutcome, ReadClock, SessionRender};

use datalib_etl::blob_cas::extension_for_content_type;
use datalib_etl_agent_sessions::blobs::RecordBlobRow;
use datalib_etl_chat_common::normalize::json_pretty_sorted;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    AuthorKind, FileKey, ItemKind, NormalizedAttachment, NormalizedChatItem, UpstreamRef,
};
use datalib_etl_render::html::{escape_text, md_code_block};
use datalib_etl_render::processor::{Containers, RenderCtx};
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::Kind;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// The `render_unit_query` of an agent-session render's diff scan: the
/// transcripts the diff since `?1` touched, by `transcripts.id`, over
/// the two tables every agent-session raw store keeps.
pub const TRANSCRIPT_RENDER_UNITS_SQL: &str = "
    SELECT DISTINCT render_unit FROM (
        SELECT coalesce(to_transcript_id, from_transcript_id) AS render_unit
          FROM dolt_diff_records
         WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
        UNION
        SELECT coalesce(to_id, from_id)
          FROM dolt_diff_transcripts
         WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
    )
    WHERE render_unit IS NOT NULL
";

/// [`TRANSCRIPT_RENDER_UNITS_SQL`] for a store that keeps its records'
/// images in the blob store: an edge in `record_blobs` that changed
/// re-renders its transcript too.
pub const TRANSCRIPT_AND_BLOB_RENDER_UNITS_SQL: &str = "
    SELECT DISTINCT render_unit FROM (
        SELECT coalesce(to_transcript_id, from_transcript_id) AS render_unit
          FROM dolt_diff_records
         WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
        UNION
        SELECT coalesce(to_id, from_id)
          FROM dolt_diff_transcripts
         WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
        UNION
        SELECT coalesce(to_transcript_id, from_transcript_id)
          FROM dolt_diff_record_blobs
         WHERE from_ref = ?1 AND to_ref = 'HEAD' AND diff_type != 'unchanged'
    )
    WHERE render_unit IS NOT NULL
";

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
    text: String,
    kind_label: Kind,
    is_aside: bool,
) -> NormalizedChatItem {
    NormalizedChatItem {
        reply_to: None,
        message_uuid: id.uuid,
        author_handle: None,
        author_kind: AuthorKind::Named,
        author_display,
        date_ms,
        date_offset_secs: None,
        text: (!text.trim().is_empty()).then_some(text),
        kind: ItemKind::Text,
        attachments: Vec::new(),
        reactions: Vec::new(),
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: Some(kind_label),
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
        is_aside,
        branch: Vec::new(),
        unread: false,
        replies: None,
        recipients: Vec::new(),
        mentions: Vec::new(),
        problems: Vec::new(),
    }
}

/// A collapsed block: `summary`, plain text, shows; `body`, markdown,
/// opens.
pub fn details(summary: &str, body: &str) -> String {
    let summary = escape_text(summary);
    if body.trim().is_empty() {
        format!("<details><summary>{summary}</summary>\n\n</details>")
    } else {
        format!("<details><summary>{summary}</summary>\n\n{body}\n\n</details>")
    }
}

/// Text the harness put into a session in the person's place (a
/// skill's instructions, a hook's note, a reminder), folded like a tool
/// step so its own headings stay shut until someone opens it.
pub fn harness_details(text: &str) -> String {
    details(&harness_summary(text), text)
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

pub fn fenced(s: &str) -> String {
    if s.trim().is_empty() {
        return String::new();
    }
    md_code_block("", s.trim_end())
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
pub fn project_node(source_id: &str, kind: Kind, id: Identity) -> DataNodeRow {
    let name = project_of(&id.natural_key);
    DataNodeRow::new("", id.uuid, source_id, kind)
        .named(Some(name))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
        .owning_itself()
}

/// The session a sub-agent's transcript ran in, as that session's own
/// document describes itself: read together, under the same project. It
/// owns itself: the session is its own document, or, with no transcript
/// of its own, emitted once ([`containers`]).
pub fn parent_session_node(
    source_id: &str,
    kind: Kind,
    id: Identity,
    name: Option<&str>,
) -> DataNodeRow {
    DataNodeRow::new("", id.uuid, source_id, kind)
        .named(name.map(str::to_string))
        .upstream(id.entity_kind, id.natural_key, None)
        .read_together()
        .owning_itself()
}

/// The render unit every project, and every parent session with no
/// transcript of its own, is emitted under.
pub const CONTAINERS_RENDER_UNIT: &str = "projects";
pub const CONTAINERS_READ: &[&str] = &["transcripts"];

/// `nodes`, emitted under [`CONTAINERS_RENDER_UNIT`] when it is stale.
pub fn emit_containers(
    ctx: &RenderCtx<'_>,
    profile: &RenderProfile,
    nodes: Vec<DataNodeRow>,
) -> anyhow::Result<()> {
    ctx.emit_containers(
        &Containers {
            render_unit_key: CONTAINERS_RENDER_UNIT,
            reads: CONTAINERS_READ,
            provider: profile.provider,
            source_label: &profile.source_label,
            render_version: profile.render_version,
        },
        || Ok(nodes),
    )?;
    Ok(())
}

/// Each container a transcript's chat names (`chains`, each top first: its
/// project, then for a sub-agent its session), once, under the one above
/// it; less a session that is a document of its own (`documents`, by
/// uuid), which owns its node there.
pub fn containers(
    chains: impl IntoIterator<Item = Vec<DataNodeRow>>,
    documents: &HashSet<String>,
) -> Vec<DataNodeRow> {
    let mut out: BTreeMap<String, DataNodeRow> = BTreeMap::new();
    for chain in chains {
        let mut at = Lineage::top();
        for node in chain {
            let node = node.under(&at);
            at = at.below(&node);
            if !documents.contains(&node.uuid) {
                out.entry(node.uuid.clone()).or_insert(node);
            }
        }
    }
    out.into_values().collect()
}

pub fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// A tool's JSON input or arguments as a fenced block, keys sorted;
/// empty when there is nothing in it to show.
pub fn json_block(v: &Value, max_bytes: usize) -> String {
    if json_is_empty(v) {
        return String::new();
    }
    md_code_block("json", &clamp(&json_pretty_sorted(v), max_bytes))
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
            details("Tool use: <script>x</script> & co", ""),
            "<details><summary>Tool use: &lt;script&gt;x&lt;/script&gt; &amp; co</summary>\n\n</details>"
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

    #[test]
    fn a_fence_outlasts_backticks_in_the_body() {
        let f = fenced("a\n```\nb");
        assert!(f.starts_with("````\n"), "{f}");
        assert!(f.ends_with("\n````"), "{f}");
    }

    /// A loaded skill's instructions showed in full, headings and all,
    /// in an opened tool group, where every tool step shows one line.
    #[test]
    fn a_harness_message_folds_under_what_it_is() {
        let summary = |t: &str| {
            let out = harness_details(t);
            assert!(out.starts_with("<details><summary>"), "{out}");
            assert!(out.contains(t.trim()), "the whole text opens: {out}");
            out.split("</summary>").next().unwrap()["<details><summary>".len()..].to_string()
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
