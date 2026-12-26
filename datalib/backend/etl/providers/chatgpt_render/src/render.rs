//! What a conversation, its messages and what it was held in are as
//! nodes, each from the payload it is given.

use datalib_etl_chat_common::branches::{in_reading_order, TreeNode};
use datalib_etl_chat_common::kinds as chat_kinds;
use datalib_etl_chat_common::normalize::{capitalize, iso_to_ms};
use datalib_etl_chat_common::render::{RenderProfile, ENTITY_KIND_CONVERSATION};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NormalizedChat, NormalizedChatItem,
};
use datalib_etl_chat_common::Layout;
use datalib_etl_chatgpt::ids;
use datalib_etl_chatgpt::ingest::schema_raw::REMOTE_MEDIA;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::content::{self, field};
use crate::kinds;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 22;

pub const SOURCE_LABEL: &str = "ChatGPT";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Chatgpt,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: chat_kinds::CHAT,
        // Per-message kind is always set via `kind_label`; nominal fallback.
        message_kind: chat_kinds::LLM_RESPONSE,
        reaction_kind: kinds::CHATGPT_REACTION,
        chat_entity_kind: ENTITY_KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: Layout::Transcript,
        remote_media: Some(REMOTE_MEDIA),
    }
}

/// The project or custom GPT a conversation was held in.
pub fn gizmo_of(conversation: &Value) -> Option<&str> {
    field(conversation, "gizmo_id")
}

/// A `create_time`: seconds since the epoch, or a stamp already written out.
fn created(record: &Value) -> Option<String> {
    let at = record.get("create_time")?;
    let Some(seconds) = at.as_f64() else {
        return at.as_str().map(str::to_string);
    };
    let at = jiff::Timestamp::from_microsecond((seconds * 1_000_000.0).round() as i64).ok()?;
    Some(at.strftime("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string())
}

/// A message of a conversation's `mapping`, which holds each under a node
/// that names the one it answers.
struct Message<'a> {
    id: &'a str,
    created: Option<String>,
    raw: &'a Value,
}

/// Every message in reading order, with the branches it sits in: the
/// branch ending at `current_node`, the one last seen, every other version
/// folded in where it forked.
fn messages(conversation: &Value) -> Vec<(Message<'_>, Vec<String>)> {
    let mapping = conversation.get("mapping").and_then(Value::as_object);
    let held = mapping.into_iter().flatten().filter_map(|(key, node)| {
        let raw = node.get("message").filter(|m| m.is_object())?;
        let id = field(raw, "id").unwrap_or(key);
        let parent = field(node, "parent");
        let created = created(raw);
        Some((TreeNode { id, parent }, Message { id, created, raw }))
    });
    let mut by_time: Vec<_> = held.collect();
    by_time.sort_by(|(_, a), (_, b)| a.created.cmp(&b.created));
    in_reading_order(by_time, field(conversation, "current_node"))
}

/// Everything said in `conversation`, in reading order. A message that
/// shows nothing, such as an empty thought, is left out.
pub fn items(source_id: &str, id: &str, conversation: &Value) -> Vec<NormalizedChatItem> {
    let mut last_ms = created(conversation).as_deref().and_then(iso_to_ms);
    let mut items = Vec::new();
    for (message, branch) in messages(conversation) {
        let mut problems = Vec::new();
        let own = message.created.as_deref();
        // One with no stamp of its own is just after the one before it.
        let sent = own_stamp_ms(own, "create_time", iso_to_ms, &mut problems)
            .or_else(|| last_ms.map(|before| before + 1));
        last_ms = sent.or(last_ms);

        let content = message.raw.get("content").unwrap_or(&Value::Null);
        let mut text = content::body(content).unwrap_or_else(|unread| {
            problems.push(Problem::field("content", Reason::UncoveredType, unread));
            Vec::new()
        });
        text.extend(content::cited(message.raw));
        let files = content::files(message.raw);
        if text.is_empty() && files.is_empty() && problems.is_empty() {
            continue;
        }

        let role = message.raw.pointer("/author/role").and_then(Value::as_str);
        let kind = kind_of(role, field(content, "content_type"));
        let said = message.raw.get("metadata");
        let model = said.and_then(|m| field(m, "model_slug"));
        let by_model = [chat_kinds::LLM_RESPONSE, chat_kinds::LLM_THINKING].contains(&kind);
        let model = model.filter(|_| by_model);
        let from_account = kind == chat_kinds::USER_INPUT;
        items.push(NormalizedChatItem {
            author_display: match role {
                _ if from_account => "User".to_string(),
                _ if by_model => model.unwrap_or("Assistant").to_string(),
                role => capitalize(role.unwrap_or("unknown")),
            },
            author_handle: model.and_then(Handle::ai_model),
            author_kind: match role {
                _ if from_account => AuthorKind::Account,
                None => AuthorKind::Unknown,
                Some(_) => AuthorKind::Named,
            },
            text,
            kind: match files.is_empty() {
                true => ItemKind::Text,
                false => ItemKind::Attachment,
            },
            // Tool traffic folds away, but a file a tool made (a generated
            // image) is what was asked for.
            is_aside: kind == chat_kinds::TOOL_RESULT && files.is_empty(),
            attachments: files,
            kind_label: Some(kind),
            branch,
            problems,
            ..NormalizedChatItem::new(ids::message(source_id, id, message.id, sent), sent)
        });
    }
    items
}

fn kind_of(role: Option<&str>, content_type: Option<&str>) -> Kind {
    match role.unwrap_or("").to_ascii_lowercase().as_str() {
        "user" => chat_kinds::USER_INPUT,
        "assistant" => match content_type {
            Some("thoughts" | "reasoning_recap") => chat_kinds::LLM_THINKING,
            _ => chat_kinds::LLM_RESPONSE,
        },
        "system" => chat_kinds::SYSTEM,
        "tool" | "function" => chat_kinds::TOOL_RESULT,
        _ => chat_kinds::TOOL_CALL,
    }
}

/// A conversation's own node, in what it was held in.
pub fn chat(source_id: &str, id: &str, payload: &Value) -> NormalizedChat {
    let title = field(payload, "title").unwrap_or("(untitled)").to_string();
    let held_in = gizmo_of(payload).map(|gizmo| gizmo_node(source_id, gizmo));
    NormalizedChat {
        title: Some(title.clone()),
        source_url: Some(format!("https://chatgpt.com/c/{id}")),
        containers: held_in.into_iter().collect(),
        ..NormalizedChat::new(ids::conversation(source_id, id), title)
    }
}

/// The project or custom GPT a conversation was held in, a place. The
/// store keeps only its id, so it has no name. A project's id starts
/// `g-p-`, as its chatgpt.com address shows (`/g/g-p-…/project`).
pub fn gizmo_node(source_id: &str, gizmo: &str) -> DataNodeRow {
    let id = ids::gizmo(source_id, gizmo);
    let kind = match gizmo.starts_with("g-p-") {
        true => kinds::CHATGPT_PROJECT,
        false => kinds::CUSTOM_GPT,
    };
    DataNodeRow::new(id.uuid, source_id, kind)
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}
