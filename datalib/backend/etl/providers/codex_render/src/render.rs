//! A rollout's lines as what the page shows of them. Only the
//! `response_item` lines carry content the page shows — the `event_msg`
//! lines repeat them for the UI — but the `user_message` events are the
//! one record of what the person actually typed, as against what Codex
//! injected under the user role.

use std::collections::{HashMap, HashSet};

use datalib_etl_agent_sessions_render::kinds::HARNESS_MESSAGE;
use datalib_etl_agent_sessions_render::{
    clamp, details, harness_details, item, json_block, str_of, thinking, with_images,
};
use datalib_etl_chat_common::kinds;
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::render::{Layout, RenderProfile};
use datalib_etl_chat_common::types::{AuthorKind, ItemKind, NormalizedChatItem};
use datalib_etl_codex::ids;
use datalib_etl_codex::ingest::parse::is_typed_message;
use datalib_etl_codex::ingest::REF_KEY;
use datalib_etl_render::blocks::{self, Block};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

/// Bump when what this crate writes for a line changes, so that everything
/// is built again.
pub const RENDER_VERSION: u32 = 16;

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
        message_kind: kinds::LLM_RESPONSE,
        reaction_kind: crate::kinds::CODEX_REACTION,
        chat_entity_kind: ids::KIND_THREAD,
        render_version: RENDER_VERSION,
        layout: Layout::Transcript,
        remote_media: Some(datalib_etl_codex::ingest::REMOTE_MEDIA),
    }
}

/// What a line takes from the lines around it; [`crate::raw::LINES`] says
/// what each is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Around {
    pub at_ms: Option<i64>,
    pub model: Option<String>,
    pub typed: bool,
    pub tool: Option<String>,
}

/// [`Around`] for each of a thread's `lines`, which are all of them and in
/// order: none for one of a type the page shows nothing of.
pub fn around<'a>(lines: impl Iterator<Item = &'a Value> + Clone) -> Vec<Option<Around>> {
    let of_type = |line: &'a Value, wanted: &str| {
        (str_of(line, "type") == Some(wanted)).then(|| &line["payload"])
    };
    let mut tool_names: HashMap<&str, &str> = HashMap::new();
    let mut typed: HashSet<&str> = HashSet::new();
    for line in lines.clone() {
        if let Some(p) = of_type(line, "response_item") {
            let name = match str_of(p, "type") {
                Some("function_call") | Some("custom_tool_call") => str_of(p, "name"),
                Some("local_shell_call") => Some("shell"),
                _ => None,
            };
            tool_names.extend(str_of(p, "call_id").zip(name));
        } else if let Some(p) = of_type(line, "event_msg") {
            let said = str_of(p, "message").filter(|_| str_of(p, "type") == Some("user_message"));
            typed.extend(said.map(str::trim));
        }
    }

    let mut model: Option<&str> = None;
    let mut last_ms: Option<i64> = None;
    let around = lines.map(|line| {
        let own_ms = str_of(line, "timestamp").and_then(iso_to_ms);
        let after_last = last_ms.map(|last| last + 1);
        last_ms = own_ms.max(after_last);
        if let Some(p) = of_type(line, "turn_context") {
            model = str_of(p, "model").or(model);
        }
        let item = of_type(line, "response_item");
        let p = item.or_else(|| of_type(line, "compacted"))?;
        let answers = match str_of(p, "type") {
            Some("function_call_output") | Some("custom_tool_call_output") => str_of(p, "call_id"),
            _ => None,
        };
        let by_user = str_of(p, "role") == Some("user");
        Some(Around {
            at_ms: last_ms,
            model: model.map(String::from),
            typed: by_user && typed.contains(message_text(p.get("content")).0.trim()),
            tool: answers.and_then(|id| tool_names.get(id).map(|n| n.to_string())),
        })
    });
    around.collect()
}

/// One line of a thread, and all that its node is made from.
pub struct Line<'a> {
    pub source_id: &'a str,
    pub thread: &'a str,
    pub line_no: i64,
    pub around: Around,
    /// How much is shown of what a tool took or gave.
    pub max_bytes: usize,
}

impl Line<'_> {
    /// What `raw`, the line as written, shows.
    pub fn item(&self, raw: &Value) -> Option<NormalizedChatItem> {
        let p = &raw["payload"];
        match str_of(raw, "type")? {
            "response_item" => self.response_item(p),
            "compacted" => self.compacted(p),
            _ => None,
        }
    }

    fn id(&self) -> datalib_id::Identity {
        ids::record(self.source_id, self.thread, self.line_no, self.around.at_ms)
    }

    fn response_item(&self, p: &Value) -> Option<NormalizedChatItem> {
        let max_bytes = self.max_bytes;
        match str_of(p, "type")? {
            "message" => self.message(p),
            "reasoning" => {
                let thought = reasoning_text(p);
                (!thought.trim().is_empty())
                    .then(|| self.by_model(self.id(), thinking(&thought), kinds::LLM_THINKING))
            }
            "function_call" => {
                let body = str_of(p, "arguments").map(|a| json_or_text(a, max_bytes));
                Some(self.tool_call(p, str_of(p, "name"), body))
            }
            "local_shell_call" => {
                let command = p.pointer("/action/command").and_then(Value::as_array);
                let words = command.into_iter().flatten().filter_map(Value::as_str);
                let command = words.collect::<Vec<_>>().join(" ");
                let body = blocks::code("", &clamp(&command, max_bytes));
                Some(self.tool_call(p, Some("shell"), Some(body)))
            }
            "custom_tool_call" => {
                let body = str_of(p, "input").map(|i| blocks::code("", &clamp(i, max_bytes)));
                Some(self.tool_call(p, str_of(p, "name"), body))
            }
            "web_search_call" => {
                let action = p.get("action").filter(|a| !a.is_null());
                let body = action.map(|a| json_or_text(&a.to_string(), max_bytes));
                Some(self.tool_call(p, Some("web_search"), body))
            }
            "function_call_output" | "custom_tool_call_output" => Some(self.tool_result(p)),
            _ => None,
        }
    }

    /// An item the model said or did.
    fn by_model(
        &self,
        id: datalib_id::Identity,
        text: Vec<Block>,
        kind: datalib_schema::kinds::Kind,
    ) -> NormalizedChatItem {
        let model = self.around.model.as_deref();
        let aside = kind != kinds::LLM_RESPONSE;
        let by = model.unwrap_or("Codex").to_string();
        NormalizedChatItem {
            author_handle: model.and_then(Handle::ai_model),
            ..item(id, by, self.around.at_ms, text, kind, aside)
        }
    }

    fn message(&self, p: &Value) -> Option<NormalizedChatItem> {
        let (text, not_shown) = message_text(p.get("content"));
        let not_shown = (not_shown > 0).then(|| {
            let note = format!("[{not_shown} image(s) not shown]");
            Block::Para(vec![blocks::em(note)])
        });
        let images = images_of(p.get("content"));
        if text.trim().is_empty() && not_shown.is_none() && images.is_empty() {
            return None;
        }
        // What the person typed, as against what Codex injected under the
        // same role: the record's own tags where it has them, else the UI
        // events an older Codex wrote, else the shape of the text.
        let typed = || is_typed_message(p).unwrap_or(self.around.typed || !looks_injected(&text));
        let at_ms = self.around.at_ms;
        let mut it = match str_of(p, "role") {
            Some("assistant") => {
                self.by_model(self.id(), blocks::markdown(&text), kinds::LLM_RESPONSE)
            }
            Some("user") if typed() => NormalizedChatItem {
                author_kind: AuthorKind::Account,
                ..item(
                    self.id(),
                    "Me".to_string(),
                    at_ms,
                    blocks::markdown(&text),
                    kinds::USER_INPUT,
                    false,
                )
            },
            // An injected blob — a permissions primer, a whole AGENTS.md —
            // is cut like a tool output: the store keeps it, the page
            // keeps this much.
            _ => item(
                self.id(),
                HARNESS.to_string(),
                at_ms,
                harness_details(&clamp(&text, self.max_bytes)),
                HARNESS_MESSAGE,
                true,
            ),
        };
        it.text.extend(not_shown);
        Some(with_images(it, images))
    }

    fn tool_call(
        &self,
        p: &Value,
        name: Option<&str>,
        body: Option<Vec<Block>>,
    ) -> NormalizedChatItem {
        let id = match str_of(p, "call_id") {
            Some(c) => ids::tool_use(self.source_id, self.thread, c, self.around.at_ms),
            None => self.id(),
        };
        let summary = format!("Tool call: {}", name.unwrap_or("tool"));
        let text = details(&summary, body.unwrap_or_default());
        NormalizedChatItem {
            author_handle: None,
            ..self.by_model(id, text, kinds::TOOL_CALL)
        }
    }

    fn tool_result(&self, p: &Value) -> NormalizedChatItem {
        let at_ms = self.around.at_ms;
        let name = self.around.tool.as_deref().or_else(|| str_of(p, "name"));
        let (text, failed) = output_text(p.get("output"));
        let error = if failed { " (error)" } else { "" };
        let summary = format!("Tool result: {}{error}", name.unwrap_or("tool"));
        let id = match str_of(p, "call_id") {
            Some(c) => ids::tool_result(self.source_id, self.thread, c, at_ms),
            None => self.id(),
        };
        let it = item(
            id,
            HARNESS.to_string(),
            at_ms,
            details(&summary, blocks::code("", &clamp(&text, self.max_bytes))),
            kinds::TOOL_RESULT,
            true,
        );
        with_images(it, images_of(p.get("output")))
    }

    /// Codex folded the history into a summary; the summary is what the
    /// model saw from then on.
    fn compacted(&self, p: &Value) -> Option<NormalizedChatItem> {
        let message = str_of(p, "message").filter(|m| !m.trim().is_empty())?;
        let summary = clamp(message.trim_end(), self.max_bytes);
        Some(NormalizedChatItem {
            kind: ItemKind::System,
            system_note: Some(format!("context compacted\n\n{summary}")),
            ..item(
                self.id(),
                HARNESS.to_string(),
                self.around.at_ms,
                Vec::new(),
                kinds::SYSTEM,
                true,
            )
        })
    }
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
fn json_or_text(s: &str, max_bytes: usize) -> Vec<Block> {
    match serde_json::from_str::<Value>(s) {
        Ok(v) => json_block(&v, max_bytes),
        Err(_) => blocks::code("", &clamp(s, max_bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::kinds::Kind;
    use serde_json::json;

    const T: &str = "2364-04-11T10:00:00.000Z";

    fn line(ts: &str, kind: &str, payload: Value) -> Value {
        json!({"timestamp": ts, "type": kind, "payload": payload})
    }

    fn response(ts: &str, payload: Value) -> Value {
        line(ts, "response_item", payload)
    }

    fn user(text: &str) -> Value {
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})
    }

    fn items(lines: &[Value]) -> Vec<NormalizedChatItem> {
        let around = around(lines.iter());
        let items = lines.iter().zip(around).enumerate();
        let items = items.filter_map(|(i, (raw, around))| {
            let line = Line {
                source_id: "codex",
                thread: "t1",
                line_no: i as i64 + 1,
                around: around?,
                max_bytes: 1024,
            };
            line.item(raw)
        });
        items.collect()
    }

    fn labels(items: &[NormalizedChatItem]) -> Vec<&'static str> {
        items
            .iter()
            .map(|i| i.kind_label.map(Kind::label).unwrap())
            .collect()
    }

    #[test]
    fn a_turn_reads_prompt_then_tool_traffic_then_answer() {
        let items = items(&[
            line(T, "session_meta", json!({"id": "t1"})),
            response(
                T,
                json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "<permissions instructions>\nsandboxed"}]}),
            ),
            response(
                T,
                user("# AGENTS.md instructions for /Users/picard/src/enterprise\n\nRun the diagnostics first."),
            ),
            line(T, "turn_context", json!({"turn_id": "u1", "model": "gpt-5.3-codex"})),
            response(T, user("Realign the deflector dish")),
            line(T, "event_msg", json!({"type": "user_message", "message": "Realign the deflector dish"})),
            response(
                "2364-04-11T10:00:02.000Z",
                json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "**Checking the emitter first**"}], "encrypted_content": "xxx"}),
            ),
            response(
                "2364-04-11T10:00:03.000Z",
                json!({"type": "function_call", "name": "shell", "arguments": "{\"command\":[\"bash\",\"-lc\",\"diag emitter\"]}", "call_id": "call_1"}),
            ),
            response(
                "2364-04-11T10:00:04.000Z",
                json!({"type": "function_call_output", "call_id": "call_1", "output": "{\"output\":\"emitter nominal\",\"metadata\":{\"exit_code\":0,\"duration_seconds\":0.2}}"}),
            ),
            response(
                "2364-04-11T10:00:05.000Z",
                json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "call_2", "input": "*** Begin Patch\n*** Update File: dish.conf\n@@\n-threshold=0.5\n+threshold=0.3\n*** End Patch"}),
            ),
            response(
                "2364-04-11T10:00:06.000Z",
                json!({"type": "custom_tool_call_output", "call_id": "call_2", "output": "Success. Updated the following files:\nM dish.conf"}),
            ),
            response(
                "2364-04-11T10:00:07.000Z",
                json!({"type": "message", "role": "assistant", "phase": "final_answer", "content": [{"type": "output_text", "text": "Dish realigned."}]}),
            ),
            line("2364-04-11T10:00:07.000Z", "event_msg", json!({"type": "agent_message", "message": "Dish realigned."})),
        ]);
        assert_eq!(
            labels(&items),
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
        let drawn = |i: usize| blocks::draw(&items[i].text);
        assert!(drawn(4).contains("Tool call: shell"));
        assert!(drawn(4).contains("diag emitter"));
        assert_eq!(
            items[5].author_display, "Codex",
            "a tool's result is the harness's, never the tool's name"
        );
        let result = drawn(5);
        assert!(result.contains("Tool result: shell"), "{result}");
        assert!(result.contains("emitter nominal"));
        assert!(
            !result.contains("exit_code"),
            "the wrapped output is unwrapped: {result}"
        );
        assert!(drawn(7).contains("Tool result: apply_patch"));
        assert_eq!(items[8].author_display, "gpt-5.3-codex");
        // Stamps never run backwards, though most lines share a second.
        let stamps: Vec<i64> = items.iter().map(|i| i.date_ms.unwrap()).collect();
        assert!(stamps.windows(2).all(|w| w[0] < w[1]), "{stamps:?}");
    }

    /// A prompt the person typed is a prompt even when it starts with
    /// a tag, because the UI's event says they typed it.
    #[test]
    fn what_the_person_typed_is_never_a_harness_message() {
        let items = items(&[
            response(T, user("<html> is what I want")),
            line(
                T,
                "event_msg",
                json!({"type": "user_message", "message": "<html> is what I want"}),
            ),
            response(
                T,
                user("<environment_context>\n<cwd>/x</cwd>\n</environment_context>"),
            ),
        ]);
        assert_eq!(labels(&items), ["User Input", "Harness Message"]);
    }

    /// A tool's name comes from whoever wrote the tool; in a summary it
    /// is text.
    #[test]
    fn a_tool_named_in_markup_renders_escaped() {
        let items = items(&[response(
            T,
            json!({"type": "function_call", "call_id": "c1", "name": "<script>x</script> & co", "arguments": "{}"}),
        )]);
        let text = blocks::draw(&items[0].text);
        assert!(
            text.starts_with(
                "<details>\n\n<summary>Tool call: &lt;script&gt;x&lt;/script&gt; &amp; co</summary>"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_failed_shell_call_and_a_compaction_say_so() {
        let items = items(&[
            response(
                T,
                json!({"type": "local_shell_call", "call_id": "c1", "status": "completed", "action": {"type": "exec", "command": ["bash", "-lc", "false"]}}),
            ),
            response(
                T,
                json!({"type": "function_call_output", "call_id": "c1", "output": "{\"output\":\"\",\"metadata\":{\"exit_code\":1,\"duration_seconds\":0.1}}"}),
            ),
            line(
                T,
                "compacted",
                json!({"message": "Earlier: the dish was realigned."}),
            ),
            response(
                T,
                json!({"type": "reasoning", "summary": [], "encrypted_content": "xxx"}),
            ),
        ]);
        assert_eq!(items.len(), 3, "redacted reasoning adds no item");
        let drawn = |i: usize| blocks::draw(&items[i].text);
        assert!(drawn(0).contains("Tool call: shell"));
        assert!(drawn(0).contains("bash -lc false"));
        assert!(drawn(1).contains("Tool result: shell (error)"));
        assert_eq!(items[2].kind, ItemKind::System);
        let note = items[2].system_note.as_deref().unwrap();
        assert!(note.contains("context compacted"));
    }

    #[test]
    fn arguments_that_are_not_json_are_shown_verbatim() {
        assert_eq!(
            json_or_text("{\"a\":1}", 1024),
            blocks::code("json", "{\n  \"a\": 1\n}")
        );
        assert_eq!(json_or_text("not json", 1024), blocks::code("", "not json"));
        assert_eq!(json_or_text("{}", 1024), Vec::new());
    }
}
