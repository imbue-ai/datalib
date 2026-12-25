//! What each record of a transcript says, as the page shows it: what was
//! said, and each tool call and result folded into a collapsed block.

use std::collections::HashMap;

use datalib_etl_agent_sessions_render::kinds::HARNESS_MESSAGE;
use datalib_etl_agent_sessions_render::{
    clamp, details, harness_details, item, json_block, str_of, thinking, with_images as attach,
};
use datalib_etl_chat_common::kinds;
use datalib_etl_chat_common::render::{Layout, RenderProfile};
use datalib_etl_chat_common::types::{AuthorKind, ItemKind, NormalizedChatItem};
use datalib_etl_claude_code::ids;
use datalib_etl_claude_code::ingest::parse::human_text;
use datalib_etl_claude_code::ingest::REF_KEY;
use datalib_etl_render::blocks::{self, Block};
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::providers::Provider;
use serde_json::Value;

/// Bump when what this crate writes for a record changes, so that
/// everything is built again.
pub const RENDER_VERSION: u32 = 18;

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
        message_kind: kinds::LLM_RESPONSE,
        reaction_kind: crate::kinds::CLAUDE_CODE_REACTION,
        chat_entity_kind: ids::KIND_SESSION,
        render_version: RENDER_VERSION,
        layout: Layout::Transcript,
        remote_media: Some(datalib_etl_claude_code::ingest::REMOTE_MEDIA),
    }
}

/// One record of a transcript, and all that its nodes are made from but
/// the names of the tools it answers.
pub struct Record<'a> {
    pub source_id: &'a str,
    pub uuid: &'a str,
    /// The line as written.
    pub raw: &'a Value,
    pub at_ms: Option<i64>,
    /// How much is shown of what a tool took or gave.
    pub max_bytes: usize,
}

impl<'a> Record<'a> {
    /// Each tool call it makes that a result can name: which block it is,
    /// its id and its node.
    pub fn calls(&self) -> impl Iterator<Item = (usize, &'a str, Identity)> + '_ {
        let calls = blocks_of(self.raw).iter().enumerate();
        calls
            .filter(|(_, b)| is_a(b, "tool_use"))
            .filter_map(|(n, b)| {
                let call = str_of(b, "id")?;
                Some((n, call, self.call_id(n, call)))
            })
    }

    /// The ids of the calls it holds the results of.
    pub fn answers(&self) -> impl Iterator<Item = &'a str> {
        let results = blocks_of(self.raw).iter();
        let results = results.filter(|b| is_a(b, "tool_result"));
        results.filter_map(|b| str_of(b, "tool_use_id"))
    }

    /// Its items; `tools` names the tool of each call it answers.
    pub fn items(&self, tools: &HashMap<&str, String>) -> Vec<NormalizedChatItem> {
        match str_of(self.raw, "type") {
            Some("user") => self.by_user(tools),
            Some("assistant") => self.by_model(),
            Some("system") => self.by_system().into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// The stamp of the `n`th thing it says.
    fn nth_ms(&self, n: usize) -> Option<i64> {
        self.at_ms.map(|ms| ms + n as i64)
    }

    fn call_id(&self, n: usize, call: &str) -> Identity {
        ids::tool_use(self.source_id, self.uuid, call, self.nth_ms(n))
    }

    fn by_user(&self, tools: &HashMap<&str, String>) -> Vec<NormalizedChatItem> {
        let mut out = Vec::new();
        for b in blocks_of(self.raw)
            .iter()
            .filter(|b| is_a(b, "tool_result"))
        {
            let call = str_of(b, "tool_use_id").unwrap_or("");
            let ms = self.nth_ms(out.len());
            let name = tools.get(call).map_or("tool", String::as_str);
            let failed = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let error = if failed { " (error)" } else { "" };
            let text = tool_result_text(b.get("content"));
            let it = item(
                ids::tool_result(self.source_id, self.uuid, call, ms),
                HARNESS.to_string(),
                ms,
                details(
                    &format!("Tool result: {name}{error}"),
                    blocks::code("", &clamp(&text, self.max_bytes)),
                ),
                kinds::TOOL_RESULT,
                true,
            );
            out.push(with_images(it, b.get("content")));
        }
        let Some(content) = self.raw.pointer("/message/content") else {
            return out;
        };
        let ms = self.nth_ms(out.len());
        let (reminders, text) = split_reminders(&human_text(content).unwrap_or_default());
        if !reminders.is_empty() {
            out.push(item(
                ids::reminder(self.source_id, self.uuid, ms),
                HARNESS.to_string(),
                ms,
                reminders.iter().flat_map(|r| harness_details(r)).collect(),
                HARNESS_MESSAGE,
                true,
            ));
        }
        if text.trim().is_empty() && images_of(Some(content)).next().is_none() {
            return out;
        }
        let sidechain = self.raw.get("isSidechain").and_then(Value::as_bool);
        // A subagent's brief is the parent agent's, and what its transcript
        // is about: shown, not folded away with the harness's notices.
        let (kind, author) = if sidechain == Some(true) {
            (crate::kinds::AGENT_PROMPT, HARNESS)
        } else if written_by_the_harness(self.raw, &text) {
            (HARNESS_MESSAGE, HARNESS)
        } else {
            (kinds::USER_INPUT, "Me")
        };
        let aside = kind == HARNESS_MESSAGE;
        let mut said = match aside {
            true => harness_details(&text),
            false => blocks::markdown(&text),
        };
        let undecoded = undecoded_images(Some(content));
        if undecoded > 0 {
            let note = format!("[{undecoded} image(s) not shown: their base64 did not decode]");
            said.push(Block::Para(vec![blocks::em(note)]));
        }
        let id = ids::record(self.source_id, self.uuid, ms);
        let mut it = item(id, author.to_string(), ms, said, kind, aside);
        if kind == kinds::USER_INPUT {
            it.author_kind = AuthorKind::Account;
        }
        out.push(with_images(it, Some(content)));
        out
    }

    fn by_model(&self) -> Vec<NormalizedChatItem> {
        let model = self.raw.pointer("/message/model").and_then(Value::as_str);
        let model = model.filter(|s| !s.is_empty());
        let author_handle = model.and_then(Handle::ai_model);
        let by = model.unwrap_or("Assistant");
        let mut out = Vec::new();
        let mut said: Vec<Block> = Vec::new();
        for (i, b) in blocks_of(self.raw).iter().enumerate() {
            let ms = self.nth_ms(i);
            match str_of(b, "type") {
                Some("text") => {
                    said.extend(str_of(b, "text").into_iter().flat_map(blocks::markdown));
                }
                Some("thinking") => {
                    let thought = str_of(b, "thinking").filter(|t| !t.trim().is_empty());
                    let Some(thought) = thought else {
                        continue;
                    };
                    let id = ids::thinking_block(self.source_id, self.uuid, i, ms);
                    let text = thinking(thought);
                    out.push(NormalizedChatItem {
                        author_handle: author_handle.clone(),
                        ..item(id, by.to_string(), ms, text, kinds::LLM_THINKING, true)
                    });
                }
                Some("tool_use") => {
                    let name = str_of(b, "name").unwrap_or("tool");
                    let id = match str_of(b, "id") {
                        Some(call) => self.call_id(i, call),
                        None => ids::block_fallback(self.source_id, self.uuid, i, ms),
                    };
                    let input = b
                        .get("input")
                        .map(|input| json_block(input, self.max_bytes));
                    let text = details(&format!("Tool use: {name}"), input.unwrap_or_default());
                    out.push(item(id, by.to_string(), ms, text, kinds::TOOL_CALL, true));
                }
                _ => {}
            }
        }
        if !said.is_empty() {
            let ms = self.nth_ms(blocks_of(self.raw).len());
            let id = ids::record(self.source_id, self.uuid, ms);
            out.push(NormalizedChatItem {
                author_handle,
                ..item(id, by.to_string(), ms, said, kinds::LLM_RESPONSE, false)
            });
        }
        out
    }

    /// Hook output and stop reasons. Only the ones that say something:
    /// most `system` records are a stop-hook summary with nothing in it.
    fn by_system(&self) -> Option<NormalizedChatItem> {
        let subtype = str_of(self.raw, "subtype").unwrap_or("system");
        let content = str_of(self.raw, "content").filter(|s| !s.trim().is_empty());
        let errors = self.raw.get("hookErrors").and_then(Value::as_array);
        let errors = errors.filter(|e| !e.is_empty());
        if content.is_none() && errors.is_none() {
            return None;
        }
        let mut note = format!("system: {subtype}");
        if let Some(c) = content {
            note.push_str("\n\n");
            note.push_str(c.trim_end());
        }
        if let Some(errors) = errors {
            let errors: Vec<String> = errors.iter().map(Value::to_string).collect();
            note.push_str("\n\nhook errors: ");
            note.push_str(&errors.join(", "));
        }
        let id = ids::record(self.source_id, self.uuid, self.at_ms);
        let by = HARNESS.to_string();
        Some(NormalizedChatItem {
            kind: ItemKind::System,
            system_note: Some(note),
            ..item(id, by, self.at_ms, Vec::new(), kinds::SYSTEM, true)
        })
    }
}

/// The name of the tool that block `n` of the record calls.
pub fn tool_named(raw: &Value, n: usize) -> Option<&str> {
    str_of(blocks_of(raw).get(n)?, "name")
}

fn is_a(block: &Value, kind: &str) -> bool {
    str_of(block, "type") == Some(kind)
}

fn blocks_of(record: &Value) -> &[Value] {
    let content = record.pointer("/message/content");
    content
        .and_then(Value::as_array)
        .map_or(&[], |blocks| blocks.as_slice())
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

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::kinds::Kind;
    use serde_json::json;

    /// The items of one record, whose results are all of a tool `tool`.
    fn items(raw: Value, tool: &str) -> Vec<NormalizedChatItem> {
        let record = Record {
            source_id: "cc",
            uuid: "r1",
            raw: &raw,
            at_ms: Some(12_443_000_000_000),
            max_bytes: 1024,
        };
        let tools = record.answers().map(|call| (call, tool.to_string()));
        record.items(&tools.collect())
    }

    fn said(items: &[NormalizedChatItem]) -> Vec<(&'static str, &str, String)> {
        let said = items.iter().map(|i| {
            let kind = i.kind_label.map(Kind::label).unwrap();
            let text = blocks::draw(&i.text).trim_end().to_string();
            (kind, i.author_display.as_str(), text)
        });
        said.collect()
    }

    #[test]
    fn an_answer_reads_thought_then_call_then_text() {
        let raw = json!({"type": "assistant", "message": {"model": "claude-opus-5", "content": [
            {"type": "thinking", "thinking": "Check the emitter first."},
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "diag emitter"}},
            {"type": "text", "text": "Dish realigned."}
        ]}});
        let items = items(raw, "");
        let kinds: Vec<_> = said(&items).into_iter().map(|(k, by, _)| (k, by)).collect();
        assert_eq!(
            kinds,
            [
                ("LLM Thinking", "claude-opus-5"),
                ("Tool Call", "claude-opus-5"),
                ("LLM Response", "claude-opus-5"),
            ]
        );
        let asides: Vec<bool> = items.iter().map(|i| i.is_aside).collect();
        assert_eq!(asides, [true, true, false]);
        assert!(items.windows(2).all(|w| w[0].date_ms < w[1].date_ms));
    }

    /// A tool's name comes from whoever wrote the tool; in a summary it
    /// is text, and its output stays inside its fence. The result is the
    /// harness's, never by the tool's name.
    #[test]
    fn a_tool_named_in_markup_renders_escaped() {
        const TOOL: &str = "<script>x</script> & co";
        const DRAWN: &str = "&lt;script&gt;x&lt;/script&gt; &amp; co";
        let call = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": TOOL, "input": {}}
        ]}});
        let call = items(call, "");
        let (_, _, text) = &said(&call)[0];
        let summary = format!("<details>\n\n<summary>Tool use: {DRAWN}</summary>");
        assert!(text.starts_with(&summary), "{text}");
        let result = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "```\n<script>x</script>"}
        ]}});
        let result = items(result, TOOL);
        let (_, by, text) = &said(&result)[0];
        assert_eq!(*by, "Claude Code");
        let summary = format!("<summary>Tool result: {DRAWN}");
        assert!(text.contains(&summary), "{text}");
        let fenced = "````\n```\n<script>x</script>\n````";
        assert!(text.contains(fenced), "{text}");
    }

    #[test]
    fn a_system_record_is_shown_only_when_it_says_something() {
        let empty = json!({"type": "system", "subtype": "stop_hook_summary", "hookErrors": []});
        assert!(items(empty, "").is_empty());
        let errors =
            json!({"type": "system", "subtype": "stop_hook_summary", "hookErrors": ["no"]});
        let note = items(errors, "").remove(0).system_note.unwrap();
        assert_eq!(note, "system: stop_hook_summary\n\nhook errors: \"no\"");
    }

    /// The harness writes into the person's place too: notices it sends
    /// the agent, a subagent's brief, the reminders it prepends to a turn.
    /// None of it is "Me", or `from:me` finds the harness talking.
    #[test]
    fn what_the_harness_writes_is_not_the_persons_turn() {
        let fold = |summary: &str, body: &str| {
            format!("<details>\n\n<summary>{summary}</summary>\n\n{body}\n\n</details>")
        };
        let notice = "<task-notification>scan done</task-notification>";
        let event = "<ci-monitor-event>checks green</ci-monitor-event>";
        let harness = |text: String| vec![("Harness Message", "Claude Code", text)];
        let me = |text: &str| ("User Input", "Me", text.to_string());
        let mut reminded = harness(fold("You are in a worktree.", "You are in a worktree."));
        reminded.push(me("Raise the shields"));
        let cases = [
            (
                json!({"origin": {"kind": "human"}, "message": {"content": [
                    {"type": "text", "text": "<system-reminder>\nYou are in a worktree.\n</system-reminder>"},
                    {"type": "text", "text": "Raise the shields"}
                ]}}),
                reminded,
            ),
            (
                json!({"origin": {"kind": "task-notification"}, "message": {"content": notice}}),
                harness(fold("task-notification", notice)),
            ),
            (
                json!({"message": {"content": event}}),
                harness(fold("ci-monitor-event", event)),
            ),
            (
                json!({"isMeta": true, "message": {"content": "Caveat"}}),
                harness(fold("Caveat", "Caveat")),
            ),
            (
                json!({"isSidechain": true, "message": {"content": "Survey the nebula"}}),
                vec![("Agent Prompt", "Claude Code", "Survey the nebula".into())],
            ),
            (
                json!({"message": {"content": "Engage"}}),
                vec![me("Engage")],
            ),
        ];
        for (mut raw, want) in cases {
            raw["type"] = json!("user");
            assert_eq!(said(&items(raw, "")), want);
        }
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
}
