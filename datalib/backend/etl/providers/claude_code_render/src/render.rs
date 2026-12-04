//! One document per transcript, through the shared chat renderer. A
//! session reads as what was said, with each run of tool calls and
//! results folded into one collapsed block; a subagent's transcript is
//! its own document.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::render::{RenderProfile, TextFormat};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NormalizedChat, NormalizedChatItem, NormalizedDoc, UpstreamRef,
};
use datalib_etl_chat_common::RenderTarget;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::indexed_markdown::join_key;
use datalib_etl_render::inputs::{Inputs, RawRange, RenderUnit};
use datalib_etl_render::pages::PageSize;
use datalib_etl_render::title::first_line_name_before;
use datalib_handle::Handle;
use serde_json::Value;
use sqlx::SqlitePool;

use datalib_etl_claude_code::ingest::parse::{human_text, transcript_id};
use datalib_etl_claude_code::ingest::{db_path_for, RECORD_BLOBS_PROJECTION, REF_KEY};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

use datalib_etl_agent_sessions_render::{
    clamp, details, fenced, harness_details, item, json_block, parent_session_node, project_node,
    render_paged, str_of, with_images as attach, PagedOutcome, ReadClock, SessionRender,
    TRANSCRIPT_AND_BLOB_RENDER_UNITS_SQL,
};

use datalib_etl_claude_code::ids;
use datalib_sql::{sql, Sql};

/// v2: every id carries its row's `created_at` in its leading bits
///     (`datalib_id`'s v8 layout).
/// v4: the account's own messages are "Me", as every chat source writes
///     them.
/// v5: an answer's author is its model's chip (`ai_model:` handle).
/// v6: what the harness writes in the person's place (notices,
///     reminders) is a Harness Message, and a subagent's brief an Agent
///     Prompt, not "Me".
/// v7: a tool's result is the harness's, not authored by the tool's name.
/// v8: an HTML tag in a prompt, a reply or a harness message shows as typed.
/// v9: a prompt, a reply or a harness message is markdown as written
///     again, HTML included.
/// v10: a session sits in its project, and a subagent's transcript in its
///     session.
/// v11: the project is emitted once, not copied into every session.
/// v12: an image in a prompt or a tool's result is drawn from the blob
///     store.
/// v13: an image is linked by its key, held or not.
/// v14: so is an image on another host a message loads.
/// v17: each chat's render unit is its raw key, not its document uuid.
pub const RENDER_VERSION: u32 = 17;

/// Who the harness's own rows are by: what it writes in the person's place,
/// a tool's result, its system notes. A tool's name is not a person, and
/// `from:bas` must not find every Bash result.
const HARNESS: &str = "Claude Code";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::ClaudeCode,
        source_label: "Claude Code".to_string(),
        chat_kind: crate::kinds::CLAUDE_CODE_SESSION,
        // Per-item kind is always set via `kind_label`; nominal fallback.
        message_kind: datalib_etl_chat_common::kinds::LLM_RESPONSE,
        reaction_kind: crate::kinds::CLAUDE_CODE_REACTION,
        chat_entity_kind: ids::KIND_SESSION,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Markdown,
        layout: datalib_etl_chat_common::Layout::Transcript,
        remote_media: Some(datalib_etl_claude_code::ingest::REMOTE_MEDIA),
    }
}

/// Renders the transcripts this run has to, a page at a time;
/// `on_render_units` hears each page's render units before the next is read.
#[allow(clippy::too_many_arguments)]
pub fn render(
    raw_dir: &Path,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
    range: RawRange<'_>,
    size: PageSize,
    max_tool_result_bytes: usize,
) -> Result<PagedOutcome> {
    render_paged(
        &ClaudeCode {
            source_id,
            max_tool_result_bytes,
        },
        &db_path_for(raw_dir),
        range,
        size,
        RenderTarget {
            source_id,
            blob_step: &datalib_etl::blob_cas::step_of_tree(raw_dir),
            progress,
            on_doc_complete,
        },
        on_render_units,
    )
}

struct ClaudeCode<'a> {
    source_id: &'a str,
    max_tool_result_bytes: usize,
}

impl SessionRender for ClaudeCode<'_> {
    type Record = (String, Value);

    fn profile(&self) -> RenderProfile {
        profile()
    }

    fn chat_uuid(&self, transcript_id: &str) -> String {
        chat_uuid_of(self.source_id, transcript_id)
    }

    fn blob_projection(&self) -> Option<&'static str> {
        Some(RECORD_BLOBS_PROJECTION)
    }

    fn render_unit_query(&self) -> &'static str {
        TRANSCRIPT_AND_BLOB_RENDER_UNITS_SQL
    }

    async fn load_records(
        &self,
        pool: &SqlitePool,
        ids: &str,
        clock: &ReadClock,
    ) -> Result<Vec<(String, Value)>> {
        let rows: Vec<(String, String)> = clock
            .load(LOAD_RECORDS_SQL.query_as().bind(ids).fetch_all(pool))
            .await
            .context("select a page of records")?;
        clock.parse(|| {
            rows.into_iter()
                .map(|(id, payload)| Ok((id, serde_json::from_str(&payload)?)))
                .collect::<Result<_>>()
                .context("read a page of records")
        })
    }

    fn containers_of(
        &self,
        id: &str,
        meta: &Value,
        titles: &HashMap<String, String>,
    ) -> Vec<DataNodeRow> {
        containers_of(self.source_id, id, meta, parent_title(meta, titles))
    }

    fn build_chats(
        &self,
        page: &[(String, Value)],
        records: &[(String, Value)],
        titles: &HashMap<String, String>,
    ) -> Vec<NormalizedChat> {
        build_chats(
            self.source_id,
            page,
            records,
            titles,
            self.max_tool_result_bytes,
        )
    }
}

/// A page of transcripts' records. `transcript_id` leads the table's key,
/// so each transcript's records are one range of the store.
const LOAD_RECORDS_SQL: Sql = sql!(
    "claude_code_render.load_records_of_transcripts",
    "SELECT id, json(payload) FROM records \
     WHERE transcript_id IN (SELECT value FROM json_each(?1)) \
     AND payload IS NOT NULL"
);

/// The document id for a raw transcript id, with no row in hand.
fn chat_uuid_of(source_id: &str, tid: &str) -> String {
    ids::transcript_document(source_id, tid)
}

fn build_chats(
    source_id: &str,
    transcripts: &[(String, Value)],
    records: &[(String, Value)],
    titles: &HashMap<String, String>,
    max_tool_result_bytes: usize,
) -> Vec<NormalizedChat> {
    let mut by_transcript: BTreeMap<String, Vec<(&str, &Value)>> = BTreeMap::new();
    for (row_id, v) in records {
        let session = str_of(v, "sessionId").unwrap_or("");
        let key = transcript_id(session, str_of(v, "agentId"));
        by_transcript.entry(key).or_default().push((row_id, v));
    }

    let mut chats = Vec::with_capacity(transcripts.len());
    for (tid, meta) in transcripts {
        let mut rows = by_transcript.remove(tid).unwrap_or_default();
        rows.sort_by(|a, b| {
            (str_of(a.1, "timestamp").unwrap_or(""), a.0)
                .cmp(&(str_of(b.1, "timestamp").unwrap_or(""), b.0))
        });
        let parent_title = parent_title(meta, titles);
        chats.push(build_chat(
            source_id,
            tid,
            meta,
            &rows,
            parent_title,
            max_tool_result_bytes,
        ));
    }
    chats
}

/// The project a transcript ran in, then for a subagent the session it
/// ran in, top first.
fn containers_of(
    source_id: &str,
    tid: &str,
    meta: &Value,
    parent_title: Option<&str>,
) -> Vec<DataNodeRow> {
    let session_id = str_of(meta, "session_id").unwrap_or(tid);
    let project = str_of(meta, "cwd").map(|cwd| {
        project_node(
            source_id,
            crate::kinds::CLAUDE_CODE_PROJECT,
            ids::project(source_id, cwd),
        )
    });
    let session = str_of(meta, "agent_id").map(|_| {
        parent_session_node(
            source_id,
            profile().chat_kind,
            ids::transcript(source_id, session_id, None),
            parent_title,
        )
    });
    project.into_iter().chain(session).collect()
}

/// The title of the session a subagent's transcript ran in.
fn parent_title<'t>(meta: &Value, titles: &'t HashMap<String, String>) -> Option<&'t str> {
    str_of(meta, "agent_id")
        .and_then(|_| str_of(meta, "session_id"))
        .and_then(|s| titles.get(s).map(String::as_str))
}

fn build_chat(
    source_id: &str,
    tid: &str,
    meta: &Value,
    rows: &[(&str, &Value)],
    parent_title: Option<&str>,
    max_tool_result_bytes: usize,
) -> NormalizedChat {
    let session_id = str_of(meta, "session_id").unwrap_or(tid);
    let agent_id = str_of(meta, "agent_id");
    let inputs = Inputs::default();
    inputs.read("transcripts", tid);

    // A tool result names only the tool-use id it answers; the tool's
    // name is on the call.
    let mut tool_names: HashMap<&str, &str> = HashMap::new();
    for (_, v) in rows {
        for b in blocks_of(v) {
            if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                if let (Some(id), Some(name)) = (str_of(b, "id"), str_of(b, "name")) {
                    tool_names.insert(id, name);
                }
            }
        }
    }

    let mut items: Vec<NormalizedChatItem> = Vec::new();
    let mut last_ms: Option<i64> = str_of(meta, "started_at").and_then(iso_to_ms);
    for (row_id, v) in rows {
        // A record's key is `(transcript_id, id)`, the way the diff names it.
        inputs.read("records", &join_key(&[tid.to_string(), row_id.to_string()]));
        let Some(uuid) = str_of(v, "uuid") else {
            continue;
        };
        let ms = str_of(v, "timestamp")
            .and_then(iso_to_ms)
            .or_else(|| last_ms.map(|p| p + 1));
        last_ms = ms.or(last_ms);
        match str_of(v, "type") {
            Some("user") => user_items(
                source_id,
                uuid,
                v,
                ms,
                &tool_names,
                max_tool_result_bytes,
                &mut items,
            ),
            Some("assistant") => {
                assistant_items(source_id, uuid, v, ms, max_tool_result_bytes, &mut items)
            }
            Some("system") => {
                if let Some(it) = system_item(source_id, uuid, v, ms) {
                    items.push(it);
                }
            }
            _ => {}
        }
    }
    items.sort_by_key(|i| i.date_ms);

    let own_title = str_of(meta, "title").unwrap_or("(untitled)").to_string();
    let display = match (agent_id, parent_title) {
        (Some(_), parent) => {
            let after = match parent {
                Some(parent) => format!(" — subagent of {parent}"),
                None => " — subagent".to_string(),
            };
            let own = first_line_name_before(&own_title, &after).unwrap_or(own_title.clone());
            format!("{own}{after}")
        }
        (None, _) => own_title.clone(),
    };
    let id = ids::transcript(source_id, session_id, agent_id);
    debug_assert_eq!(id.uuid, chat_uuid_of(source_id, tid));
    NormalizedChat {
        named_after: Vec::new(),
        id: tid.to_string(),
        containers: containers_of(source_id, tid, meta, parent_title),
        filed_under: Vec::new(),
        chat_uuid: id.uuid.clone(),
        display,
        title: Some(own_title),
        author: None,
        external_id: Some(id.natural_key.clone()),
        source_url: str_of(meta, "cloud_session_id").map(|c| format!("https://claude.ai/code/{c}")),
        upstream_account: None,
        render_units: vec![NormalizedDoc {
            orphan_reactions: Vec::new(),
            document_uuid: id.uuid,
            // A subagent's transcript is its own kind of document; the
            // profile's `chat_entity_kind` names the session's.
            source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
            items,
        }],
        account_handles: Vec::new(),
        inputs: inputs.declared(),
    }
}

fn user_items(
    source_id: &str,
    uuid: &str,
    v: &Value,
    ms: Option<i64>,
    tool_names: &HashMap<&str, &str>,
    max_bytes: usize,
    out: &mut Vec<NormalizedChatItem>,
) {
    let content = v.get("message").and_then(|m| m.get("content"));
    let mut n = 0usize;
    for b in content.map(blocks_of_content).unwrap_or_default() {
        if b.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let tool_use_id = str_of(b, "tool_use_id").unwrap_or("");
        let name = tool_names.get(tool_use_id).copied().unwrap_or("tool");
        let id = ids::tool_result(source_id, uuid, tool_use_id, ms.map(|m| m + n as i64));
        let is_err = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let summary = if is_err {
            format!("Tool result: {name} (error)")
        } else {
            format!("Tool result: {name}")
        };
        let body = fenced(&clamp(&tool_result_text(b.get("content")), max_bytes));
        out.push(with_images(
            item(
                id,
                HARNESS.to_string(),
                ms.map(|m| m + n as i64),
                details(&summary, &body),
                datalib_etl_chat_common::kinds::TOOL_RESULT,
                true,
            ),
            b.get("content"),
        ));
        n += 1;
    }
    let Some(content) = content else {
        return;
    };
    let (reminders, mut text) = split_reminders(&human_text(content).unwrap_or_default());
    if !reminders.is_empty() {
        out.push(NormalizedChatItem {
            author_kind: AuthorKind::Named,
            ..item(
                ids::reminder(source_id, uuid, ms.map(|m| m + n as i64)),
                HARNESS.to_string(),
                ms.map(|m| m + n as i64),
                reminders
                    .iter()
                    .map(|r| harness_details(r))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                datalib_etl_agent_sessions_render::kinds::HARNESS_MESSAGE,
                true,
            )
        });
    }
    let undecoded = undecoded_images(Some(content));
    if undecoded > 0 {
        text = format!("{text}\n\n*[{undecoded} image(s) not shown: their base64 did not decode]*")
            .trim()
            .to_string();
    }
    if text.trim().is_empty() && images_of(Some(content)).next().is_none() {
        return;
    }
    let sidechain = v
        .get("isSidechain")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // A subagent's brief is the parent agent's, and what its transcript
    // is about: shown, not folded away with the harness's notices.
    let (label, author, author_kind, aside) = if sidechain {
        (
            crate::kinds::AGENT_PROMPT,
            HARNESS,
            AuthorKind::Named,
            false,
        )
    } else if written_by_the_harness(v, &text) {
        (
            datalib_etl_agent_sessions_render::kinds::HARNESS_MESSAGE,
            HARNESS,
            AuthorKind::Named,
            true,
        )
    } else {
        (
            datalib_etl_chat_common::kinds::USER_INPUT,
            "Me",
            AuthorKind::Account,
            false,
        )
    };
    if label == datalib_etl_agent_sessions_render::kinds::HARNESS_MESSAGE {
        text = harness_details(&text);
    }
    out.push(with_images(
        NormalizedChatItem {
            author_kind,
            ..item(
                ids::record(source_id, uuid, ms.map(|m| m + n as i64)),
                author.to_string(),
                ms.map(|m| m + n as i64),
                text,
                label,
                aside,
            )
        },
        Some(content),
    ));
}

/// The `image` blocks of a content list.
fn images_of(content: Option<&Value>) -> impl Iterator<Item = &Value> {
    content
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("image"))
}

/// Images the download left as written, because their base64 did not
/// decode: everything else it moved to the blob store.
fn undecoded_images(content: Option<&Value>) -> usize {
    images_of(content)
        .filter(|b| image_ref(b).is_none())
        .count()
}

fn image_ref(block: &Value) -> Option<&str> {
    block.get("source").and_then(|s| str_of(s, REF_KEY))
}

/// `it`, with the images of `content` attached by the refs the download
/// filed their bytes under.
fn with_images(it: NormalizedChatItem, content: Option<&Value>) -> NormalizedChatItem {
    attach(
        it,
        images_of(content).filter_map(|b| {
            let media_type = b.get("source").and_then(|s| str_of(s, "media_type"));
            Some((image_ref(b)?, media_type))
        }),
    )
}

/// The tags a record the harness writes in the person's place opens with,
/// in a transcript too old to say who wrote it in `origin`.
const HARNESS_TAGS: &[&str] = &[
    "<task-notification>",
    "<ci-monitor-event>",
    "<side-sessions-event>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
];

/// Whether a `user` record is the harness's rather than the person's: its
/// own messages (`isMeta`), a summary it wrote when it compacted the
/// session, anything whose `origin` is not a person typing, and, before
/// transcripts said so, a notice by the tag it opens with.
fn written_by_the_harness(v: &Value, text: &str) -> bool {
    let flag = |key: &str| v.get(key).and_then(Value::as_bool).unwrap_or(false);
    let origin = v
        .get("origin")
        .and_then(|o| o.get("kind"))
        .and_then(Value::as_str);
    flag("isMeta")
        || flag("isCompactSummary")
        || match origin {
            Some(kind) => kind != "human",
            None => HARNESS_TAGS.iter().any(|t| text.starts_with(t)),
        }
}

/// The `<system-reminder>` spans the harness puts into a person's turn
/// (the instructions it loaded, a hook's notes, sessions it is watching),
/// and what is left, which is what the person typed.
fn split_reminders(text: &str) -> (Vec<String>, String) {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut reminders = Vec::new();
    let mut said = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        let Some(len) = rest[at..].find(CLOSE) else {
            break;
        };
        said.push_str(&rest[..at]);
        reminders.push(rest[at + OPEN.len()..at + len].trim().to_string());
        rest = &rest[at + len + CLOSE.len()..];
    }
    said.push_str(rest);
    reminders.retain(|r| !r.is_empty());
    (reminders, said.trim().to_string())
}

fn assistant_items(
    source_id: &str,
    uuid: &str,
    v: &Value,
    ms: Option<i64>,
    max_bytes: usize,
    out: &mut Vec<NormalizedChatItem>,
) {
    let named = v
        .get("message")
        .and_then(|m| m.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let model_handle = named.and_then(Handle::ai_model);
    let model = named.unwrap_or("Assistant").to_string();
    let mut text_parts: Vec<String> = Vec::new();
    for (i, b) in blocks_of(v).into_iter().enumerate() {
        let block_ms = ms.map(|m| m + i as i64);
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = str_of(b, "text") {
                    text_parts.push(t.trim_end().to_string());
                }
            }
            Some("thinking") => {
                let Some(thought) = str_of(b, "thinking").filter(|t| !t.trim().is_empty()) else {
                    continue;
                };
                let quoted = format!("> {}", thought.trim_end().replace('\n', "\n> "));
                out.push(NormalizedChatItem {
                    author_handle: model_handle.clone(),
                    ..item(
                        ids::thinking_block(source_id, uuid, i, block_ms),
                        model.clone(),
                        block_ms,
                        details("Thinking", &quoted),
                        datalib_etl_chat_common::kinds::LLM_THINKING,
                        true,
                    )
                });
            }
            Some("tool_use") => {
                let name = str_of(b, "name").unwrap_or("tool");
                let id = match str_of(b, "id") {
                    Some(tu) => ids::tool_use(source_id, uuid, tu, block_ms),
                    None => ids::block_fallback(source_id, uuid, i, block_ms),
                };
                let body = b
                    .get("input")
                    .map(|input| json_block(input, max_bytes))
                    .unwrap_or_default();
                out.push(item(
                    id,
                    model.clone(),
                    block_ms,
                    details(&format!("Tool use: {name}"), &body),
                    datalib_etl_chat_common::kinds::TOOL_CALL,
                    true,
                ));
            }
            _ => {}
        }
    }
    let text = text_parts.join("\n\n");
    if text.trim().is_empty() {
        return;
    }
    let ms = ms.map(|m| m + blocks_of(v).len() as i64);
    out.push(NormalizedChatItem {
        author_handle: model_handle,
        ..item(
            ids::record(source_id, uuid, ms),
            model,
            ms,
            text,
            datalib_etl_chat_common::kinds::LLM_RESPONSE,
            false,
        )
    });
}

/// Hook output and stop reasons. Only the ones that say something:
/// most `system` records are a stop-hook summary with nothing in it.
fn system_item(
    source_id: &str,
    uuid: &str,
    v: &Value,
    ms: Option<i64>,
) -> Option<NormalizedChatItem> {
    let subtype = str_of(v, "subtype").unwrap_or("system");
    let content = str_of(v, "content").filter(|s| !s.trim().is_empty());
    let errors: Vec<String> = v
        .get("hookErrors")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(Value::to_string).collect())
        .unwrap_or_default();
    if content.is_none() && errors.is_empty() {
        return None;
    }
    let mut note = format!("system: {subtype}");
    if let Some(c) = content {
        note.push_str("\n\n");
        note.push_str(c.trim_end());
    }
    if !errors.is_empty() {
        note.push_str("\n\nhook errors: ");
        note.push_str(&errors.join(", "));
    }
    let mut it = item(
        ids::record(source_id, uuid, ms),
        HARNESS.to_string(),
        ms,
        String::new(),
        datalib_etl_chat_common::kinds::SYSTEM,
        true,
    );
    it.kind = ItemKind::System;
    it.text = None;
    it.system_note = Some(note);
    Some(it)
}

/// The text of a tool result's `content`: a string, or the `text`
/// entries of a block list with a placeholder per non-text block.
fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => parts.push(str_of(b, "text").unwrap_or("").to_string()),
                    // Drawn as the item's attachment.
                    Some("image") if image_ref(b).is_some() => {}
                    Some("image") => {
                        parts.push("[image not shown: its base64 did not decode]".to_string())
                    }
                    Some(other) => parts.push(format!("[{other} content not shown]")),
                    None => parts.push(b.to_string()),
                }
            }
            parts.join("\n")
        }
        Some(v) if !v.is_null() => v.to_string(),
        _ => String::new(),
    }
}

fn blocks_of(record: &Value) -> Vec<&Value> {
    record
        .get("message")
        .and_then(|m| m.get("content"))
        .map(blocks_of_content)
        .unwrap_or_default()
}

fn blocks_of_content(content: &Value) -> Vec<&Value> {
    content
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_agent_sessions_render::titles;
    use serde_json::json;

    pub(super) fn meta(tid: &str, title: &str, agent: Option<&str>) -> (String, Value) {
        let session = tid.split('#').next().unwrap();
        (
            tid.to_string(),
            json!({
                "session_id": session, "agent_id": agent, "title": title,
                "cwd": "/Users/picard/src/enterprise", "started_at": "2364-04-11T10:00:00.000Z",
                "cloud_session_id": null,
            }),
        )
    }

    pub(super) fn rec(uuid: &str, ts: &str, body: Value) -> (String, Value) {
        let mut v = body;
        v["uuid"] = json!(uuid);
        v["timestamp"] = json!(ts);
        v["sessionId"] = json!("s1");
        (uuid.to_string(), v)
    }

    #[test]
    fn a_turn_reads_prompt_then_tool_traffic_then_answer() {
        let transcripts = vec![meta("s1", "Deflector realignment", None)];
        let records = vec![
            rec(
                "u1",
                "2364-04-11T10:00:00.000Z",
                json!({"type": "user", "message": {"content": "Realign the deflector dish"}}),
            ),
            rec(
                "a1",
                "2364-04-11T10:00:05.000Z",
                json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": [
                    {"type": "thinking", "thinking": "Check the emitter first."},
                    {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "diag emitter"}}
                ]}}),
            ),
            rec(
                "u2",
                "2364-04-11T10:00:07.000Z",
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "emitter nominal"}
                ]}, "toolUseResult": {"stdout": "emitter nominal"}}),
            ),
            rec(
                "a2",
                "2364-04-11T10:00:09.000Z",
                json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": [
                    {"type": "text", "text": "Dish realigned."}
                ]}}),
            ),
        ];
        let chats = build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024);
        assert_eq!(chats.len(), 1);
        let c = &chats[0];
        assert_eq!(c.display, "Deflector realignment");
        assert!(c
            .containers
            .iter()
            .any(|n| n.name.as_deref() == Some("enterprise")));
        assert_eq!(c.external_id.as_deref(), Some("s1"));
        let items = &c.render_units[0].items;
        let labels: Vec<&str> = items
            .iter()
            .map(|i| {
                i.kind_label
                    .map(datalib_schema::kinds::Kind::label)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            labels,
            [
                "User Input",
                "LLM Thinking",
                "Tool Call",
                "Tool Result",
                "LLM Response"
            ]
        );
        let asides: Vec<bool> = items.iter().map(|i| i.is_aside).collect();
        assert_eq!(asides, [false, true, true, true, false]);
        let result = &items[3];
        assert!(result
            .text
            .as_deref()
            .unwrap()
            .contains("Tool result: Bash"));
        assert!(result.text.as_deref().unwrap().contains("emitter nominal"));
        assert_eq!(
            (
                items[2].author_display.as_str(),
                result.author_display.as_str()
            ),
            ("claude-opus-5", "Claude Code"),
            "a call is the model's and its result the harness's, never the tool's name"
        );
        assert_eq!(items[4].author_display, "claude-opus-5");
        // Inputs name the transcript row and every record row.
        assert!(c
            .inputs
            .iter()
            .any(|i| i.table == "transcripts" && i.id == "s1"));
        assert_eq!(c.inputs.iter().filter(|i| i.table == "records").count(), 4);
    }

    /// A tool's name comes from whoever wrote the tool; in a summary it
    /// is text, and its output stays inside its fence.
    #[test]
    fn a_tool_named_in_markup_renders_escaped() {
        let transcripts = vec![meta("s1", "Deflector realignment", None)];
        let records = vec![
            rec(
                "a1",
                "2364-04-11T10:00:05.000Z",
                json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": [
                    {"type": "tool_use", "id": "t1", "name": "<script>x</script> & co", "input": {}}
                ]}}),
            ),
            rec(
                "u2",
                "2364-04-11T10:00:07.000Z",
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "```\n<script>x</script>"}
                ]}}),
            ),
        ];
        let chats = build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024);
        let texts: Vec<&str> = chats[0].render_units[0]
            .items
            .iter()
            .filter_map(|i| i.text.as_deref())
            .collect();
        assert!(
            texts[0].starts_with(
                "<details><summary>Tool use: &lt;script&gt;x&lt;/script&gt; &amp; co</summary>"
            ),
            "{texts:?}"
        );
        assert!(
            texts[1].contains("<summary>Tool result: &lt;script&gt;x&lt;/script&gt; &amp; co"),
            "{texts:?}"
        );
        assert!(
            texts[1].contains("````\n```\n<script>x</script>\n````"),
            "{texts:?}"
        );
    }

    #[test]
    fn a_subagent_is_its_own_document_named_after_its_parent() {
        let transcripts = vec![
            meta("s1", "Deflector realignment", None),
            meta("s1#a9", "Scan the emitter logs", Some("a9")),
        ];
        let records = vec![
            rec(
                "u1",
                "2364-04-11T10:00:00.000Z",
                json!({"type": "user", "message": {"content": "Realign"}}),
            ),
            {
                let (id, mut v) = rec(
                    "u2",
                    "2364-04-11T10:00:01.000Z",
                    json!({"type": "user", "isSidechain": true, "message": {"content": "Scan the logs"}}),
                );
                v["agentId"] = json!("a9");
                (id, v)
            },
        ];
        let chats = build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024);
        assert_eq!(chats.len(), 2);
        let agent = chats.iter().find(|c| c.id == "s1#a9").unwrap();
        assert_eq!(
            agent.display,
            "Scan the emitter logs — subagent of Deflector realignment"
        );
        assert_eq!(agent.render_units[0].items.len(), 1);
        assert_ne!(agent.chat_uuid, chats[0].chat_uuid);
        let parent = chats.iter().find(|c| c.id == "s1").unwrap();
        assert_eq!(
            parent.render_units[0].items.len(),
            1,
            "the subagent's records stay out of the parent"
        );
    }

    #[test]
    fn empty_stop_hook_summaries_and_bare_tool_only_turns_add_no_items() {
        let transcripts = vec![meta("s1", "t", None)];
        let records = vec![
            rec(
                "sys1",
                "2364-04-11T10:00:00.000Z",
                json!({"type": "system", "subtype": "stop_hook_summary", "hookErrors": []}),
            ),
            rec(
                "a1",
                "2364-04-11T10:00:01.000Z",
                json!({"type": "assistant", "message": {"model": "m", "content": [
                    {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "x"}}
                ]}}),
            ),
        ];
        let chats = build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024);
        let labels: Vec<&str> = chats[0].render_units[0]
            .items
            .iter()
            .map(|i| {
                i.kind_label
                    .map(datalib_schema::kinds::Kind::label)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            labels,
            ["Tool Call"],
            "no empty LLM Response, no empty System"
        );
    }

    #[test]
    fn a_harness_message_is_an_aside_not_a_prompt() {
        let transcripts = vec![meta("s1", "t", None)];
        let records = vec![rec(
            "m1",
            "2364-04-11T10:00:00.000Z",
            json!({"type": "user", "isMeta": true, "message": {"content": "Caveat: …"}}),
        )];
        let it = &build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024)[0]
            .render_units[0]
            .items[0];
        assert_eq!(
            it.kind_label.map(datalib_schema::kinds::Kind::label),
            Some("Harness Message")
        );
        assert!(it.is_aside);
    }

    /// The harness writes into the person's place too: notices it sends
    /// the agent, a subagent's brief, the reminders it prepends to a turn.
    /// None of it is "Me", or `from:me` finds the harness talking.
    #[test]
    fn what_the_harness_writes_is_not_the_persons_turn() {
        let transcripts = vec![meta("s1", "t", None)];
        let user = |uuid: &str, second: u32, extra: Value| {
            let mut v = json!({"type": "user"});
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            rec(uuid, &format!("2364-04-11T10:00:{second:02}.000Z"), v)
        };
        let records = vec![
            user(
                "typed",
                1,
                json!({"origin": {"kind": "human"}, "message": {"content": [
                    {"type": "text", "text": "<system-reminder>\nYou are in a worktree.\n</system-reminder>"},
                    {"type": "text", "text": "Raise the shields"}
                ]}}),
            ),
            user(
                "notice",
                2,
                json!({"origin": {"kind": "task-notification"},
                       "message": {"content": "<task-notification>scan done</task-notification>"}}),
            ),
            user(
                "event",
                3,
                json!({"message": {"content": "<ci-monitor-event>checks green</ci-monitor-event>"}}),
            ),
            user(
                "brief",
                4,
                json!({"isSidechain": true, "message": {"content": "Survey the nebula"}}),
            ),
            user("old", 5, json!({"message": {"content": "Engage"}})),
        ];
        let chats = build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024);
        let said: Vec<(&str, &str, &str)> = chats[0].render_units[0]
            .items
            .iter()
            .map(|i| {
                (
                    i.kind_label
                        .map(datalib_schema::kinds::Kind::label)
                        .unwrap(),
                    i.author_display.as_str(),
                    i.text.as_deref().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                (
                    "Harness Message",
                    "Claude Code",
                    "<details><summary>You are in a worktree.</summary>\n\n\
                     You are in a worktree.\n\n</details>"
                ),
                ("User Input", "Me", "Raise the shields"),
                (
                    "Harness Message",
                    "Claude Code",
                    "<details><summary>task-notification</summary>\n\n\
                     <task-notification>scan done</task-notification>\n\n</details>"
                ),
                (
                    "Harness Message",
                    "Claude Code",
                    "<details><summary>ci-monitor-event</summary>\n\n\
                     <ci-monitor-event>checks green</ci-monitor-event>\n\n</details>"
                ),
                ("Agent Prompt", "Claude Code", "Survey the nebula"),
                ("User Input", "Me", "Engage"),
            ]
        );
    }

    #[test]
    fn reminders_split_from_what_was_typed_wherever_they_sit() {
        let (reminders, said) = split_reminders(
            "<system-reminder>a</system-reminder>Make it so<system-reminder> b </system-reminder>",
        );
        assert_eq!(reminders, ["a", "b"]);
        assert_eq!(said, "Make it so");
        let (reminders, said) = split_reminders("Engage <system-reminder>unclosed");
        assert!(reminders.is_empty());
        assert_eq!(said, "Engage <system-reminder>unclosed");
    }

    /// A deleted transcript has no row to mint its document id from, so
    /// the id has to come from the raw id alone — and agree with the one
    /// the chat was rendered under.
    #[test]
    fn a_transcripts_document_id_needs_no_row() {
        let transcripts = vec![meta("s1", "t", None), meta("s1#a9", "u", Some("a9"))];
        let chats = build_chats("cc", &transcripts, &[], &titles(&transcripts), 1024);
        for c in &chats {
            assert_eq!(c.chat_uuid, chat_uuid_of("cc", &c.id), "{}", c.id);
        }
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;
    use sqlx::Row;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// A page's records are read as one range of the key per transcript:
    /// keyed by the record's uuid alone, each was a random read, and a full
    /// render of a 4.5 GB store spent half its time loading them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pages_records_are_read_as_a_range_of_the_key() {
        let d = tempfile::tempdir().unwrap();
        let path = db_path_for(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = datalib_etl_claude_code::ingest::RawDb::open(&path)
            .await
            .unwrap();
        // Audited: a constant statement of this crate.
        let explain = Sql::dynamic(
            test_sql_id!(),
            format!("EXPLAIN QUERY PLAN {LOAD_RECORDS_SQL}"),
        );
        let plan: Vec<String> = explain
            .query()
            .bind("[]")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>("detail"))
            .collect();
        assert!(
            plan.iter().any(|d| d.starts_with("SEARCH records USING")
                && d.contains("sqlite_autoindex_records_1 (transcript_id=?)")),
            "{plan:?}"
        );
        datalib_etl::store_handle::RawStoreHandle::close_all(&db).await;
    }

    /// A render names each record it read by the key the store's diff
    /// names it by, `transcript_id|id`; under any other spelling a record
    /// that changed is found in no render unit's inputs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_render_names_its_records_the_way_the_diff_does() {
        use datalib_etl::bulk::bulk_upsert_entity_in_tx;
        use datalib_etl::doltlite_raw::{self as dr, WirePayload};
        use datalib_etl_agent_sessions_render::titles;
        use datalib_etl_claude_code::ingest::schema_raw::RecordRow;
        use serde_json::json;

        let d = tempfile::tempdir().unwrap();
        let path = db_path_for(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = datalib_etl_claude_code::ingest::RawDb::open(&path)
            .await
            .unwrap();
        let pool = db.pool();
        test_sql!(
            "INSERT INTO transcripts (id, payload, session_id, rel_path) \
             VALUES ('s1', NULL, 's1', 's1.jsonl')"
        )
        .query()
        .execute(pool)
        .await
        .unwrap();
        let from = dr::commit_run(pool, "a transcript").await.unwrap().unwrap();
        let transcripts = vec![super::tests::meta("s1", "Away team", None)];
        let records = vec![
            super::tests::rec(
                "u1",
                "2364-04-11T10:00:00.000Z",
                json!({"type": "user", "message": {"content": "Assemble the away team"}}),
            ),
            super::tests::rec(
                "a1",
                "2364-04-11T10:00:05.000Z",
                json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": [
                    {"type": "text", "text": "Transporter room three."}
                ]}}),
            ),
        ];
        let rows: Vec<RecordRow> = records
            .iter()
            .map(|(id, v)| RecordRow {
                id_and_payload: WirePayload {
                    id: id.clone(),
                    payload: v.to_string(),
                },
                transcript_id: "s1".into(),
            })
            .collect();
        let mut tx = pool.begin().await.unwrap();
        bulk_upsert_entity_in_tx(&mut tx, &rows).await.unwrap();
        tx.commit().await.unwrap();
        let to = dr::commit_run(pool, "two records").await.unwrap().unwrap();
        let mut changed: Vec<String> = dr::changed_keys(pool, "records", &from, &to)
            .await
            .unwrap()
            .into_iter()
            .map(|k| k.key)
            .collect();
        changed.sort();

        let chats = build_chats("cc", &transcripts, &records, &titles(&transcripts), 1024);
        let mut read: Vec<String> = chats[0]
            .inputs
            .iter()
            .filter(|i| i.table == "records")
            .map(|i| i.id.clone())
            .collect();
        read.sort();
        assert_eq!(changed.len(), 2, "{changed:?}");
        assert_eq!(read, changed);
        datalib_etl::store_handle::RawStoreHandle::close_all(&db).await;
    }
}

#[cfg(test)]
mod tree_tests {
    use super::*;
    use datalib_etl_agent_sessions_render::titles;
    use serde_json::json;

    const SRC: &str = "cc";

    /// What chat-common makes of `chats`: each document's data_nodes and rows.
    fn rendered(chats: &[NormalizedChat]) -> Vec<RenderedDocument> {
        let mut docs = Vec::new();
        datalib_etl_chat_common::render::render_all(
            &profile(),
            chats,
            SRC,
            "src/ingest",
            &HashMap::new(),
            &Progress::noop(),
            &mut |d| {
                docs.push(d);
                Ok(())
            },
        )
        .unwrap();
        docs
    }

    /// Each node's (uuid, parent, read together, place).
    fn tree(doc: &RenderedDocument) -> Vec<(String, Option<String>, bool, bool)> {
        doc.nodes()
            .into_iter()
            .map(|n| {
                (
                    n.uuid.clone(),
                    n.parent_uuid.clone(),
                    n.read_together,
                    n.is_place,
                )
            })
            .collect()
    }

    /// The project, a place keyed on the working directory; the session,
    /// read together inside it; a sub-agent's transcript, read on its own
    /// inside the session, its messages in it. The session's document and
    /// the sub-agent's agree on the session.
    fn assert_project_session_subagent(
        docs: &[RenderedDocument],
        project: &str,
        session: &str,
        subagent: &str,
    ) {
        let doc = |uuid: &str| docs.iter().find(|d| d.document_uuid == uuid).unwrap();
        let s = |x: &str| x.to_string();
        // Each document carries its own node alone; the project is emitted
        // once, and the session is its own document.
        assert_eq!(
            tree(doc(session)),
            [(s(session), Some(s(project)), true, false)]
        );
        assert_eq!(
            tree(doc(subagent)),
            [(s(subagent), Some(s(session)), true, false)]
        );
        let sub = doc(subagent);
        let messages: Vec<_> = sub.rows.iter().filter(|r| r.uuid != subagent).collect();
        assert!(!messages.is_empty());
        for row in messages {
            assert_eq!(row.parent_uuid.as_deref(), Some(subagent));
            assert_eq!(row.read_uuid.as_deref(), Some(subagent));
            assert_eq!(row.place_uuid.as_deref(), Some(project));
        }
    }

    #[test]
    fn a_subagent_sits_in_its_session_in_its_project() {
        let meta = |tid: &str, agent: Option<&str>| {
            (
                tid.to_string(),
                json!({
                    "session_id": "s1", "agent_id": agent, "title": "Deflector",
                    "cwd": "/Users/picard/src/enterprise",
                    "started_at": "2364-04-11T10:00:00.000Z",
                }),
            )
        };
        let rec = |uuid: &str, agent: Option<&str>| {
            (
                uuid.to_string(),
                json!({
                    "uuid": uuid, "sessionId": "s1", "agentId": agent,
                    "timestamp": "2364-04-11T10:00:05.000Z", "type": "assistant",
                    "message": {"content": [{"type": "text", "text": "Done."}]},
                }),
            )
        };
        let transcripts = vec![meta("s1", None), meta("s1#a1", Some("a1"))];
        let records = vec![rec("r1", None), rec("r2", Some("a1"))];
        let chats = build_chats(SRC, &transcripts, &records, &titles(&transcripts), 1024);
        assert_project_session_subagent(
            &rendered(&chats),
            &ids::project(SRC, "/Users/picard/src/enterprise").uuid,
            &ids::transcript(SRC, "s1", None).uuid,
            &ids::transcript(SRC, "s1", Some("a1")).uuid,
        );
        // The project is emitted once; the session too, but only while it
        // has no transcript of its own to be its document.
        let titles = titles(&transcripts);
        let emitted = |documents: &[String]| -> Vec<(String, Option<String>, Option<String>)> {
            let documents = documents.iter().cloned().collect();
            let chains = transcripts
                .iter()
                .map(|(id, meta)| containers_of(SRC, id, meta, parent_title(meta, &titles)));
            datalib_etl_agent_sessions_render::containers(chains, &documents)
                .into_iter()
                .map(|n| (n.uuid, n.parent_uuid, n.name))
                .collect()
        };
        let project = ids::project(SRC, "/Users/picard/src/enterprise").uuid;
        let (session, sub) = (
            ids::transcript(SRC, "s1", None).uuid,
            ids::transcript(SRC, "s1", Some("a1")).uuid,
        );
        assert_eq!(
            emitted(&[session.clone(), sub.clone()]),
            [(project.clone(), None, Some("enterprise".to_string()))]
        );
        let mut without_session = emitted(&[sub]);
        without_session.sort();
        let mut want = vec![
            (project.clone(), None, Some("enterprise".to_string())),
            (session, Some(project), Some("Deflector".to_string())),
        ];
        want.sort();
        assert_eq!(without_session, want);
    }
}
