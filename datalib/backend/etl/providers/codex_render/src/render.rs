//! One document per thread, through the shared chat renderer. A thread
//! reads as what was said, with each run of tool calls and outputs
//! folded into one collapsed block; a sub-agent's thread is its own
//! document. Only the `response_item` lines carry content the page
//! shows — the `event_msg` lines repeat them for the UI — but the
//! `user_message` events are the one record of what the person
//! actually typed, as against what Codex injected under the user role.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::render::{RenderProfile, TextFormat};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NormalizedChat, NormalizedChatItem, NormalizedDoc,
};
use datalib_etl_chat_common::RenderTarget;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Inputs, RawRange, RenderUnit};
use datalib_etl_render::pages::PageSize;
use datalib_handle::Handle;
use serde_json::Value;
use sqlx::SqlitePool;

use datalib_etl_codex::ingest::parse::is_typed_message;
use datalib_etl_codex::ingest::{db_path_for, RECORD_BLOBS_PROJECTION, REF_KEY};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

use datalib_etl_agent_sessions_render::{
    clamp, details, fenced, harness_details, item, json_block, parent_session_node, project_node,
    project_of, render_paged, str_of, with_images, PagedOutcome, ReadClock, SessionRender,
    TRANSCRIPT_AND_BLOB_RENDER_UNITS_SQL,
};

use datalib_etl_codex::ids;
use datalib_sql::sql;

/// v3: the account's own messages are "Me", as every chat source writes
///     them.
/// v4: an answer's author is its model's chip (`ai_model:` handle).
/// v5: a tool's result is the harness's, not authored by the tool's name.
/// v6: an HTML tag in a prompt, a reply or a harness message shows as typed.
/// v7: a prompt, a reply or a harness message is markdown as written
///     again, HTML included.
/// v8: a thread sits in its project, and a sub-agent's in its parent thread.
/// v9: the project is emitted once, not copied into every thread.
/// v10: an image in a prompt or a tool's output is drawn from the blob
///     store.
/// v11: an image is linked by its key, held or not.
/// v12: so is an image on another host a message loads.
/// v15: each chat's render unit is its raw key, not its document uuid.
pub const RENDER_VERSION: u32 = 15;

/// Who the harness's own rows are by: its notes, a tool's result. A tool's
/// name is not a person, and `from:` must not find it as one.
const HARNESS: &str = "Codex";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Codex,
        source_label: "Codex".to_string(),
        chat_kind: crate::kinds::CODEX_THREAD,
        // Per-item kind is always set via `kind_label`; nominal fallback.
        message_kind: datalib_etl_chat_common::kinds::LLM_RESPONSE,
        reaction_kind: crate::kinds::CODEX_REACTION,
        chat_entity_kind: ids::KIND_THREAD,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Markdown,
        layout: datalib_etl_chat_common::Layout::Transcript,
        remote_media: Some(datalib_etl_codex::ingest::REMOTE_MEDIA),
    }
}

/// Renders the threads this run has to, a page at a time; `on_render_units`
/// hears each page's render units before the next is read.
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
        &Codex {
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

struct Codex<'a> {
    source_id: &'a str,
    max_tool_result_bytes: usize,
}

impl SessionRender for Codex<'_> {
    type Record = RecordRow;

    fn profile(&self) -> RenderProfile {
        profile()
    }

    fn chat_uuid(&self, transcript_id: &str) -> String {
        ids::thread(self.source_id, transcript_id).uuid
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
    ) -> Result<Vec<RecordRow>> {
        let rows: Vec<(String, String, i64, String)> = clock
            .load(
                sql!(
                    "codex_render.list_records_of_transcripts",
                    "SELECT id, transcript_id, line_no, json(payload) FROM records \
                     WHERE transcript_id IN (SELECT value FROM json_each(?1)) \
                     ORDER BY transcript_id, line_no"
                )
                .query_as()
                .bind(ids)
                .fetch_all(pool),
            )
            .await
            .context("select a page of records")?;
        clock.parse(|| {
            rows.into_iter()
                .map(|(id, tid, n, p)| Ok((id, tid, n, serde_json::from_str(&p)?)))
                .collect::<Result<_>>()
                .context("read a page of records")
        })
    }

    fn containers_of(
        &self,
        _id: &str,
        meta: &Value,
        titles: &HashMap<String, String>,
    ) -> Vec<DataNodeRow> {
        containers_of(self.source_id, meta, parent_title(meta, titles))
    }

    fn build_chats(
        &self,
        page: &[(String, Value)],
        records: &[RecordRow],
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

/// One raw line: its row id, the thread, its number, the line.
pub type RecordRow = (String, String, i64, Value);

fn build_chats(
    source_id: &str,
    transcripts: &[(String, Value)],
    records: &[RecordRow],
    titles: &HashMap<String, String>,
    max_tool_result_bytes: usize,
) -> Vec<NormalizedChat> {
    let mut by_thread: BTreeMap<&str, Vec<&RecordRow>> = BTreeMap::new();
    for r in records {
        by_thread.entry(r.1.as_str()).or_default().push(r);
    }

    let mut chats = Vec::with_capacity(transcripts.len());
    for (tid, meta) in transcripts {
        let mut rows = by_thread.remove(tid.as_str()).unwrap_or_default();
        rows.sort_by_key(|r| r.2);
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

/// The project a thread ran in, then for a sub-agent's the thread it was
/// spawned from, top first.
fn containers_of(source_id: &str, meta: &Value, parent_title: Option<&str>) -> Vec<DataNodeRow> {
    let project = str_of(meta, "cwd").map(|cwd| {
        project_node(
            source_id,
            crate::kinds::CODEX_PROJECT,
            ids::project(source_id, cwd),
        )
    });
    let parent = str_of(meta, "parent_thread_id").map(|parent| {
        parent_session_node(
            source_id,
            profile().chat_kind,
            ids::thread(source_id, parent),
            parent_title,
        )
    });
    project.into_iter().chain(parent).collect()
}

/// The title of the thread a sub-agent's was spawned from.
fn parent_title<'t>(meta: &Value, titles: &'t HashMap<String, String>) -> Option<&'t str> {
    str_of(meta, "parent_thread_id").and_then(|p| titles.get(p).map(String::as_str))
}

fn build_chat(
    source_id: &str,
    tid: &str,
    meta: &Value,
    rows: &[&RecordRow],
    parent_title: Option<&str>,
    max_tool_result_bytes: usize,
) -> NormalizedChat {
    let inputs = Inputs::default();
    inputs.read("transcripts", tid);

    // A tool output names only the call it answers; the tool's name is
    // on the call. And what the person typed is only told apart from
    // what Codex injected under the user role by the UI's own events.
    let mut tool_names: HashMap<&str, &str> = HashMap::new();
    let mut typed: HashSet<&str> = HashSet::new();
    for r in rows {
        let p = &r.3["payload"];
        match str_of(&r.3, "type") {
            Some("response_item") => {
                let name = match str_of(p, "type") {
                    Some("function_call") | Some("custom_tool_call") => str_of(p, "name"),
                    Some("local_shell_call") => Some("shell"),
                    _ => None,
                };
                if let (Some(id), Some(name)) = (str_of(p, "call_id"), name) {
                    tool_names.insert(id, name);
                }
            }
            Some("event_msg") if str_of(p, "type") == Some("user_message") => {
                if let Some(m) = str_of(p, "message") {
                    typed.insert(m.trim());
                }
            }
            _ => {}
        }
    }

    let mut items: Vec<NormalizedChatItem> = Vec::new();
    let mut model: Option<String> = None;
    let mut last_ms: Option<i64> = None;
    for r in rows {
        let (row_id, _, line_no, v) = r;
        inputs.read("records", row_id);
        // Never earlier than the line before it: a rollout is written
        // in order, and several lines can share one millisecond.
        let ms = match (str_of(v, "timestamp").and_then(iso_to_ms), last_ms) {
            (Some(t), Some(p)) => Some(t.max(p + 1)),
            (Some(t), None) => Some(t),
            (None, Some(p)) => Some(p + 1),
            (None, None) => None,
        };
        last_ms = ms.or(last_ms);
        let p = &v["payload"];
        match str_of(v, "type") {
            Some("turn_context") => {
                if let Some(m) = str_of(p, "model") {
                    model = Some(m.to_string());
                }
            }
            Some("response_item") => {
                if let Some(it) = response_item(
                    source_id,
                    tid,
                    *line_no,
                    p,
                    ms,
                    model.as_deref(),
                    &tool_names,
                    &typed,
                    max_tool_result_bytes,
                ) {
                    items.push(it);
                }
            }
            Some("compacted") => {
                if let Some(it) =
                    compacted_item(source_id, tid, *line_no, p, ms, max_tool_result_bytes)
                {
                    items.push(it);
                }
            }
            _ => {}
        }
    }

    let own_title = str_of(meta, "title").unwrap_or("(untitled)").to_string();
    let is_subagent = str_of(meta, "parent_thread_id").is_some();
    let display = match (is_subagent, parent_title) {
        (true, Some(parent)) => format!("{own_title} — sub-agent of {parent}"),
        (true, None) => format!("{own_title} — sub-agent"),
        (false, _) => own_title.clone(),
    };
    let id = ids::thread(source_id, tid);
    NormalizedChat {
        named_after: Vec::new(),
        id: tid.to_string(),
        containers: containers_of(source_id, meta, parent_title),
        filed_under: Vec::new(),
        chat_uuid: id.uuid.clone(),
        display,
        title: Some(own_title),
        author: None,
        account: None,
        project: str_of(meta, "cwd").map(project_of),
        external_id: Some(id.natural_key.clone()),
        source_url: None,
        upstream_account: None,
        render_units: vec![NormalizedDoc {
            orphan_reactions: Vec::new(),
            document_uuid: id.uuid,
            // One document per thread, keyed on the thread's own id and
            // kind, so the row's backpointer is the chat's.
            source_ref: None,
            items,
        }],
        account_handles: Vec::new(),
        inputs: inputs.declared(),
    }
}

#[allow(clippy::too_many_arguments)]
fn response_item(
    source_id: &str,
    tid: &str,
    line_no: i64,
    p: &Value,
    ms: Option<i64>,
    model: Option<&str>,
    tool_names: &HashMap<&str, &str>,
    typed: &HashSet<&str>,
    max_bytes: usize,
) -> Option<NormalizedChatItem> {
    let model_handle = model.and_then(Handle::ai_model);
    let model = model.unwrap_or("Codex");
    match str_of(p, "type")? {
        "message" => {
            let (mut text, not_shown) = message_text(p.get("content"));
            if not_shown > 0 {
                text = format!("{text}\n\n*[{not_shown} image(s) not shown]*")
                    .trim()
                    .to_string();
            }
            let images = images_of(p.get("content"));
            if text.trim().is_empty() && images.is_empty() {
                return None;
            }
            // What the person typed, as against what Codex injected
            // under the same role: the record's own tags where it has
            // them, else the UI events an older Codex wrote, else the
            // shape of the text.
            let typed_here = || {
                is_typed_message(p)
                    .unwrap_or_else(|| typed.contains(text.trim()) || !looks_injected(&text))
            };
            let (author, author_kind, label, aside) = match str_of(p, "role") {
                Some("assistant") => (
                    model,
                    AuthorKind::Named,
                    datalib_etl_chat_common::kinds::LLM_RESPONSE,
                    false,
                ),
                Some("user") if typed_here() => (
                    "Me",
                    AuthorKind::Account,
                    datalib_etl_chat_common::kinds::USER_INPUT,
                    false,
                ),
                _ => (
                    HARNESS,
                    AuthorKind::Named,
                    datalib_etl_agent_sessions_render::kinds::HARNESS_MESSAGE,
                    true,
                ),
            };
            // An injected blob — a permissions primer, a whole AGENTS.md —
            // is cut like a tool output: the store keeps it, the page
            // keeps this much.
            if aside {
                text = harness_details(&clamp(&text, max_bytes));
            }
            Some(with_images(
                NormalizedChatItem {
                    author_kind,
                    author_handle: (label == datalib_etl_chat_common::kinds::LLM_RESPONSE)
                        .then_some(model_handle)
                        .flatten(),
                    ..item(
                        ids::record(source_id, tid, line_no, ms),
                        author.to_string(),
                        ms,
                        text,
                        label,
                        aside,
                    )
                },
                images,
            ))
        }
        "reasoning" => {
            let thought = reasoning_text(p);
            if thought.trim().is_empty() {
                return None;
            }
            let quoted = format!("> {}", thought.trim_end().replace('\n', "\n> "));
            Some(NormalizedChatItem {
                author_handle: model_handle,
                ..item(
                    ids::record(source_id, tid, line_no, ms),
                    model.to_string(),
                    ms,
                    details("Thinking", &quoted),
                    datalib_etl_chat_common::kinds::LLM_THINKING,
                    true,
                )
            })
        }
        "function_call" => {
            let name = str_of(p, "name").unwrap_or("tool");
            let body = str_of(p, "arguments")
                .map(|a| fenced_json_or_text(a, max_bytes))
                .unwrap_or_default();
            Some(tool_call(source_id, tid, line_no, p, ms, model, name, body))
        }
        "local_shell_call" => {
            let command = p
                .get("action")
                .and_then(|a| a.get("command"))
                .and_then(Value::as_array)
                .map(|c| {
                    c.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            Some(tool_call(
                source_id,
                tid,
                line_no,
                p,
                ms,
                model,
                "shell",
                fenced(&clamp(&command, max_bytes)),
            ))
        }
        "custom_tool_call" => {
            let name = str_of(p, "name").unwrap_or("tool");
            let body = str_of(p, "input")
                .map(|i| fenced(&clamp(i, max_bytes)))
                .unwrap_or_default();
            Some(tool_call(source_id, tid, line_no, p, ms, model, name, body))
        }
        "web_search_call" => {
            let body = p
                .get("action")
                .filter(|a| !a.is_null())
                .map(|a| fenced_json_or_text(&a.to_string(), max_bytes))
                .unwrap_or_default();
            Some(tool_call(
                source_id,
                tid,
                line_no,
                p,
                ms,
                model,
                "web_search",
                body,
            ))
        }
        "function_call_output" | "custom_tool_call_output" => {
            let call_id = str_of(p, "call_id").unwrap_or("");
            let name = tool_names
                .get(call_id)
                .copied()
                .or_else(|| str_of(p, "name"))
                .unwrap_or("tool");
            let (text, failed) = output_text(p.get("output"));
            let summary = if failed {
                format!("Tool result: {name} (error)")
            } else {
                format!("Tool result: {name}")
            };
            let id = if call_id.is_empty() {
                ids::record(source_id, tid, line_no, ms)
            } else {
                ids::tool_result(source_id, tid, call_id, ms)
            };
            Some(with_images(
                item(
                    id,
                    HARNESS.to_string(),
                    ms,
                    details(&summary, &fenced(&clamp(&text, max_bytes))),
                    datalib_etl_agent_sessions_render::kinds::TOOL_RESULT,
                    true,
                ),
                images_of(p.get("output")),
            ))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn tool_call(
    source_id: &str,
    tid: &str,
    line_no: i64,
    p: &Value,
    ms: Option<i64>,
    model: &str,
    name: &str,
    body: String,
) -> NormalizedChatItem {
    let id = match str_of(p, "call_id") {
        Some(c) => ids::tool_use(source_id, tid, c, ms),
        None => ids::record(source_id, tid, line_no, ms),
    };
    item(
        id,
        model.to_string(),
        ms,
        details(&format!("Tool call: {name}"), &body),
        datalib_etl_chat_common::kinds::TOOL_CALL,
        true,
    )
}

/// Codex folded the history into a summary; the summary is what the
/// model saw from then on.
fn compacted_item(
    source_id: &str,
    tid: &str,
    line_no: i64,
    p: &Value,
    ms: Option<i64>,
    max_bytes: usize,
) -> Option<NormalizedChatItem> {
    let message = str_of(p, "message").filter(|m| !m.trim().is_empty())?;
    let mut it = item(
        ids::record(source_id, tid, line_no, ms),
        HARNESS.to_string(),
        ms,
        String::new(),
        crate::kinds::SYSTEM,
        true,
    );
    it.kind = ItemKind::System;
    it.text = None;
    it.system_note = Some(format!(
        "context compacted\n\n{}",
        clamp(message.trim_end(), max_bytes)
    ));
    Some(it)
}

/// The text of a message's content items, and how many of its images
/// the blob store does not hold: one whose URL was not base64 data, or
/// whose base64 did not decode.
fn message_text(content: Option<&Value>) -> (String, usize) {
    let mut parts = Vec::new();
    let mut not_shown = 0;
    for b in content.and_then(Value::as_array).into_iter().flatten() {
        match str_of(b, "type") {
            Some("input_text") | Some("output_text") => {
                if let Some(t) = str_of(b, "text") {
                    parts.push(t.trim_end().to_string());
                }
            }
            Some("input_image") if image_ref(b).is_none() => not_shown += 1,
            _ => {}
        }
    }
    (parts.join("\n\n"), not_shown)
}

/// The `(ref, media type)` of each image of a list of content items the
/// download moved to the blob store.
fn images_of(items: Option<&Value>) -> Vec<(&str, Option<&str>)> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|b| str_of(b, "type") == Some("input_image"))
        .filter_map(|b| {
            let moved = b.get("image_url")?;
            Some((image_ref(b)?, str_of(moved, "media_type")))
        })
        .collect()
}

fn image_ref(item: &Value) -> Option<&str> {
    item.get("image_url").and_then(|u| str_of(u, REF_KEY))
}

/// What Codex puts under the user role that nobody typed: its
/// instructions files and environment notes, each wrapped in a tag or
/// headed by a name.
fn looks_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with('<') || t.starts_with("# AGENTS.md instructions")
}

fn reasoning_text(p: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in ["summary", "content"] {
        for b in p.get(key).and_then(Value::as_array).into_iter().flatten() {
            if let Some(t) = str_of(b, "text").filter(|t| !t.trim().is_empty()) {
                parts.push(t.trim_end().to_string());
            }
        }
    }
    parts.join("\n\n")
}

/// A tool's output and whether it reported failure. On the wire it is
/// a string or a list of content items; an older Codex wrapped a
/// shell's output in a JSON string with its exit code beside it.
fn output_text(output: Option<&Value>) -> (String, bool) {
    match output {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(m)) if m.get("output").is_some_and(Value::is_string) => {
                let exit_code = m
                    .get("metadata")
                    .and_then(|md| md.get("exit_code"))
                    .and_then(Value::as_i64);
                (
                    m["output"].as_str().unwrap_or("").to_string(),
                    exit_code.is_some_and(|c| c != 0),
                )
            }
            _ => (s.clone(), false),
        },
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for b in blocks {
                match str_of(b, "type") {
                    Some("input_text") | Some("text") | Some("output_text") => {
                        parts.push(str_of(b, "text").unwrap_or("").to_string())
                    }
                    // Drawn as the item's attachment.
                    Some("input_image") if image_ref(b).is_some() => {}
                    Some(other) => parts.push(format!("[{other} content not shown]")),
                    None => parts.push(b.to_string()),
                }
            }
            (parts.join("\n"), false)
        }
        Some(v) if !v.is_null() => (v.to_string(), false),
        _ => (String::new(), false),
    }
}

/// A tool's arguments arrive as a string holding JSON; show it
/// pretty-printed with sorted keys when it is, verbatim when it is not.
fn fenced_json_or_text(s: &str, max_bytes: usize) -> String {
    match serde_json::from_str::<Value>(s) {
        Ok(v) => json_block(&v, max_bytes),
        Err(_) => fenced(&clamp(s, max_bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_agent_sessions_render::titles;
    use serde_json::json;

    fn meta(tid: &str, title: &str, parent: Option<&str>) -> (String, Value) {
        (
            tid.to_string(),
            json!({
                "thread_id": tid, "parent_thread_id": parent, "title": title,
                "cwd": "/Users/picard/src/enterprise", "started_at": "2364-04-11T10:00:00.000Z",
            }),
        )
    }

    fn rec(tid: &str, n: i64, ts: &str, kind: &str, payload: Value) -> RecordRow {
        (
            format!("{tid}#{n}"),
            tid.to_string(),
            n,
            json!({"timestamp": ts, "type": kind, "payload": payload}),
        )
    }

    fn user(text: &str) -> Value {
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})
    }

    #[test]
    fn a_turn_reads_prompt_then_tool_traffic_then_answer() {
        let transcripts = vec![meta("t1", "Realign the deflector dish", None)];
        let t = "2364-04-11T10:00:00.000Z";
        let records = vec![
            rec("t1", 1, t, "session_meta", json!({"id": "t1"})),
            rec("t1", 2, t, "response_item", json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "<permissions instructions>\nsandboxed"}]})),
            rec("t1", 3, t, "response_item", user("# AGENTS.md instructions for /Users/picard/src/enterprise\n\nRun the diagnostics first.")),
            rec("t1", 4, t, "turn_context", json!({"turn_id": "u1", "model": "gpt-5.3-codex"})),
            rec("t1", 5, t, "response_item", user("Realign the deflector dish")),
            rec("t1", 6, t, "event_msg", json!({"type": "user_message", "message": "Realign the deflector dish"})),
            rec("t1", 7, "2364-04-11T10:00:02.000Z", "response_item", json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "**Checking the emitter first**"}], "encrypted_content": "xxx"})),
            rec("t1", 8, "2364-04-11T10:00:03.000Z", "response_item", json!({"type": "function_call", "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"diag emitter\"]}", "call_id": "call_1"})),
            rec("t1", 9, "2364-04-11T10:00:04.000Z", "response_item", json!({"type": "function_call_output", "call_id": "call_1", "output": "{\"output\":\"emitter nominal\",\"metadata\":{\"exit_code\":0,\"duration_seconds\":0.2}}"})),
            rec("t1", 10, "2364-04-11T10:00:05.000Z", "response_item", json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "call_2", "input": "*** Begin Patch\n*** Update File: dish.conf\n@@\n-threshold=0.5\n+threshold=0.3\n*** End Patch"})),
            rec("t1", 11, "2364-04-11T10:00:06.000Z", "response_item", json!({"type": "custom_tool_call_output", "call_id": "call_2", "output": "Success. Updated the following files:\nM dish.conf"})),
            rec("t1", 12, "2364-04-11T10:00:07.000Z", "response_item", json!({"type": "message", "role": "assistant", "phase": "final_answer", "content": [{"type": "output_text", "text": "Dish realigned."}]})),
            rec("t1", 13, "2364-04-11T10:00:07.000Z", "event_msg", json!({"type": "agent_message", "message": "Dish realigned."})),
            rec("t1", 14, "2364-04-11T10:00:07.000Z", "event_msg", json!({"type": "task_complete", "turn_id": "u1"})),
        ];
        let chats = build_chats("codex", &transcripts, &records, &titles(&transcripts), 1024);
        assert_eq!(chats.len(), 1);
        let c = &chats[0];
        assert_eq!(c.display, "Realign the deflector dish");
        assert_eq!(c.project.as_deref(), Some("enterprise"));
        assert_eq!(c.external_id.as_deref(), Some("t1"));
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
                "Harness Message",
                "Harness Message",
                "User Input",
                "LLM Thinking",
                "Tool Call",
                "Tool Result",
                "Tool Call",
                "Tool Result",
                "LLM Response"
            ]
        );
        let asides: Vec<bool> = items.iter().map(|i| i.is_aside).collect();
        assert_eq!(
            asides,
            [true, true, false, true, true, true, true, true, false]
        );
        assert!(items[4]
            .text
            .as_deref()
            .unwrap()
            .contains("Tool call: shell"));
        assert!(items[4].text.as_deref().unwrap().contains("diag emitter"));
        assert_eq!(
            items[5].author_display, "Codex",
            "a tool's result is the harness's, never the tool's name"
        );
        let result = items[5].text.as_deref().unwrap();
        assert!(result.contains("Tool result: shell"), "{result}");
        assert!(result.contains("emitter nominal"));
        assert!(
            !result.contains("exit_code"),
            "the wrapped output is unwrapped: {result}"
        );
        assert!(items[7]
            .text
            .as_deref()
            .unwrap()
            .contains("Tool result: apply_patch"));
        assert_eq!(items[8].author_display, "gpt-5.3-codex");
        // Stamps never run backwards, though most lines share a second.
        let stamps: Vec<i64> = items.iter().map(|i| i.date_ms.unwrap()).collect();
        assert!(stamps.windows(2).all(|w| w[0] < w[1]), "{stamps:?}");
        // Inputs name the transcript row and every record row.
        assert!(c
            .inputs
            .iter()
            .any(|i| i.table == "transcripts" && i.id == "t1"));
        assert_eq!(c.inputs.iter().filter(|i| i.table == "records").count(), 14);
    }

    /// A prompt the person typed is a prompt even when it starts with
    /// a tag, because the UI's event says they typed it.
    #[test]
    fn what_the_person_typed_is_never_a_harness_message() {
        let transcripts = vec![meta("t1", "t", None)];
        let t = "2364-04-11T10:00:00.000Z";
        let records = vec![
            rec("t1", 1, t, "response_item", user("<html> is what I want")),
            rec(
                "t1",
                2,
                t,
                "event_msg",
                json!({"type": "user_message", "message": "<html> is what I want"}),
            ),
            rec(
                "t1",
                3,
                t,
                "response_item",
                user("<environment_context>\n<cwd>/x</cwd>\n</environment_context>"),
            ),
        ];
        let items = build_chats("codex", &transcripts, &records, &titles(&transcripts), 1024)
            .remove(0)
            .render_units
            .remove(0)
            .items;
        assert_eq!(
            items[0].kind_label.map(datalib_schema::kinds::Kind::label),
            Some("User Input")
        );
        assert_eq!(
            items[1].kind_label.map(datalib_schema::kinds::Kind::label),
            Some("Harness Message")
        );
    }

    #[test]
    fn a_subagent_is_its_own_document_named_after_its_parent() {
        let transcripts = vec![
            meta("t1", "Realign the deflector dish", None),
            meta("t2", "Data", Some("t1")),
        ];
        let t = "2364-04-11T10:00:00.000Z";
        let records = vec![
            rec("t1", 1, t, "response_item", user("Realign")),
            rec("t2", 1, t, "response_item", user("Scan the logs")),
        ];
        let chats = build_chats("codex", &transcripts, &records, &titles(&transcripts), 1024);
        assert_eq!(chats.len(), 2);
        let agent = chats.iter().find(|c| c.id == "t2").unwrap();
        assert_eq!(
            agent.display,
            "Data — sub-agent of Realign the deflector dish"
        );
        assert_eq!(agent.render_units[0].items.len(), 1);
        assert_ne!(agent.chat_uuid, chats[0].chat_uuid);
        assert_eq!(chats[0].render_units[0].items.len(), 1);
    }

    /// A tool's name comes from whoever wrote the tool; in a summary it
    /// is text.
    #[test]
    fn a_tool_named_in_markup_renders_escaped() {
        let transcripts = vec![meta("t1", "t", None)];
        let records = vec![rec(
            "t1",
            1,
            "2364-04-11T10:00:00.000Z",
            "response_item",
            json!({"type": "function_call", "call_id": "c1", "name": "<script>x</script> & co", "arguments": "{}"}),
        )];
        let items = build_chats("codex", &transcripts, &records, &titles(&transcripts), 1024)
            .remove(0)
            .render_units
            .remove(0)
            .items;
        let text = items[0].text.as_deref().unwrap();
        assert!(
            text.starts_with(
                "<details><summary>Tool call: &lt;script&gt;x&lt;/script&gt; &amp; co</summary>"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_failed_shell_call_and_a_compaction_say_so() {
        let transcripts = vec![meta("t1", "t", None)];
        let t = "2364-04-11T10:00:00.000Z";
        let records = vec![
            rec(
                "t1",
                1,
                t,
                "response_item",
                json!({"type": "local_shell_call", "call_id": "c1", "status": "completed", "action": {"type": "exec", "command": ["bash", "-lc", "false"]}}),
            ),
            rec(
                "t1",
                2,
                t,
                "response_item",
                json!({"type": "function_call_output", "call_id": "c1", "output": "{\"output\":\"\",\"metadata\":{\"exit_code\":1,\"duration_seconds\":0.1}}"}),
            ),
            rec(
                "t1",
                3,
                t,
                "compacted",
                json!({"message": "Earlier: the dish was realigned."}),
            ),
            rec(
                "t1",
                4,
                t,
                "response_item",
                json!({"type": "reasoning", "summary": [], "encrypted_content": "xxx"}),
            ),
        ];
        let items = build_chats("codex", &transcripts, &records, &titles(&transcripts), 1024)
            .remove(0)
            .render_units
            .remove(0)
            .items;
        assert_eq!(items.len(), 3, "redacted reasoning adds no item");
        assert!(items[0]
            .text
            .as_deref()
            .unwrap()
            .contains("Tool call: shell"));
        assert!(items[0].text.as_deref().unwrap().contains("bash -lc false"));
        assert!(items[1]
            .text
            .as_deref()
            .unwrap()
            .contains("Tool result: shell (error)"));
        assert_eq!(items[2].kind, ItemKind::System);
        assert!(items[2]
            .system_note
            .as_deref()
            .unwrap()
            .contains("context compacted"));
    }

    #[test]
    fn arguments_that_are_not_json_are_shown_verbatim() {
        assert!(fenced_json_or_text("{\"a\":1}", 1024).starts_with("```json"));
        assert!(fenced_json_or_text("not json", 1024).starts_with("```\nnot json"));
        assert_eq!(fenced_json_or_text("{}", 1024), "");
    }
}

#[cfg(test)]
mod tree_tests {
    use super::*;
    use datalib_etl_agent_sessions_render::titles;
    use serde_json::json;

    const SRC: &str = "codex";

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
        doc.data_nodes
            .iter()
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
    fn a_subagent_sits_in_its_thread_in_its_project() {
        let meta = |tid: &str, parent: Option<&str>| {
            (
                tid.to_string(),
                json!({
                    "thread_id": tid, "parent_thread_id": parent, "title": "Deflector",
                    "cwd": "/Users/picard/src/enterprise",
                    "started_at": "2364-04-11T10:00:00.000Z",
                }),
            )
        };
        let answer = |tid: &str| -> RecordRow {
            (
                format!("{tid}#1"),
                tid.to_string(),
                1,
                json!({
                    "timestamp": "2364-04-11T10:00:05.000Z", "type": "response_item",
                    "payload": {"type": "message", "role": "assistant",
                                "content": [{"type": "output_text", "text": "Done."}]},
                }),
            )
        };
        let transcripts = vec![meta("t1", None), meta("t2", Some("t1"))];
        let records = vec![answer("t1"), answer("t2")];
        let chats = build_chats(SRC, &transcripts, &records, &titles(&transcripts), 1024);
        assert_project_session_subagent(
            &rendered(&chats),
            &ids::project(SRC, "/Users/picard/src/enterprise").uuid,
            &ids::thread(SRC, "t1").uuid,
            &ids::thread(SRC, "t2").uuid,
        );
        // The project is emitted once; the session too, but only while it
        // has no transcript of its own to be its document.
        let titles = titles(&transcripts);
        let emitted = |documents: &[String]| -> Vec<(String, Option<String>, Option<String>)> {
            let documents = documents.iter().cloned().collect();
            let chains = transcripts
                .iter()
                .map(|(_, meta)| containers_of(SRC, meta, parent_title(meta, &titles)));
            datalib_etl_agent_sessions_render::containers(chains, &documents)
                .into_iter()
                .map(|n| (n.uuid, n.parent_uuid, n.name))
                .collect()
        };
        let project = ids::project(SRC, "/Users/picard/src/enterprise").uuid;
        let (session, sub) = (ids::thread(SRC, "t1").uuid, ids::thread(SRC, "t2").uuid);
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
