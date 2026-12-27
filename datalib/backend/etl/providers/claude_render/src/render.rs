//! What a conversation, its messages, a project and its sections are as
//! nodes, each from the payload it is given.

use datalib_etl_chat_common::branches::{in_reading_order, TreeNode};
use datalib_etl_chat_common::kinds as chat_kinds;
use datalib_etl_chat_common::normalize::{capitalize, iso_to_ms};
use datalib_etl_chat_common::render::{RenderProfile, ENTITY_KIND_CONVERSATION};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
};
use datalib_etl_chat_common::{FileKey, Layout};
use datalib_etl_claude::ids;
use datalib_etl_claude::ingest::schema_raw::{ConversationAttachmentRow, REMOTE_MEDIA};
use datalib_etl_render::blocks::{self, Block};
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::content::{self, field};
use crate::kinds;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 23;

pub const SOURCE_LABEL: &str = "Claude";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Claude,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: chat_kinds::CHAT,
        // Per-item kind is always set via `kind_label`; nominal fallback.
        message_kind: chat_kinds::LLM_RESPONSE,
        reaction_kind: kinds::CLAUDE_REACTION,
        chat_entity_kind: ENTITY_KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: Layout::Transcript,
        remote_media: Some(REMOTE_MEDIA),
    }
}

/// A project is no chat, but its page is one's shape: a title over a list
/// of sections, each a node.
pub fn project_profile() -> RenderProfile {
    RenderProfile {
        chat_kind: kinds::PROJECT,
        message_kind: kinds::PROJECT_KNOWLEDGE,
        chat_entity_kind: ids::KIND_PROJECT,
        remote_media: None,
        ..profile()
    }
}

/// The uuid of the project a conversation is in.
pub fn project_of(conversation: &Value) -> Option<&str> {
    field(conversation.get("project")?, "uuid")
}

fn list<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    let items = record.get(key).and_then(Value::as_array);
    items.map_or(&[], Vec::as_slice)
}

fn filled<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    field(record, key).filter(|s| !s.trim().is_empty())
}

/// Who an item is by and what kind it is, as its node says.
struct Author<'a> {
    kind: Kind,
    display: String,
    model: Option<&'a str>,
    author_kind: AuthorKind,
}

impl<'a> Author<'a> {
    fn of_message(sender: Option<&str>, model: Option<&'a str>) -> Self {
        let named = capitalize(sender.unwrap_or("unknown"));
        let by = |kind, display, model, author_kind| Author {
            kind,
            display,
            model,
            author_kind,
        };
        match sender.map(str::to_ascii_lowercase).as_deref() {
            Some("human" | "user") => by(chat_kinds::USER_INPUT, named, None, AuthorKind::Account),
            Some("assistant") => {
                let display = model.unwrap_or("Assistant").to_string();
                by(chat_kinds::LLM_RESPONSE, display, model, AuthorKind::Named)
            }
            Some(_) => by(chat_kinds::TOOL_CALL, named, None, AuthorKind::Named),
            None => by(chat_kinds::TOOL_CALL, named, None, AuthorKind::Unknown),
        }
    }

    fn of_step(block_type: &str, model: Option<&'a str>) -> Self {
        Author {
            kind: match block_type {
                "thinking" => chat_kinds::LLM_THINKING,
                "tool_result" => chat_kinds::TOOL_RESULT,
                _ => chat_kinds::TOOL_CALL,
            },
            display: model.unwrap_or(block_type).to_string(),
            model,
            author_kind: AuthorKind::Named,
        }
    }

    fn item(&self, id: Identity, text: Vec<Block>, date_ms: Option<i64>) -> NormalizedChatItem {
        NormalizedChatItem {
            author_display: self.display.clone(),
            author_handle: self.model.and_then(Handle::ai_model),
            author_kind: self.author_kind,
            kind_label: Some(self.kind),
            text,
            ..NormalizedChatItem::new(id, date_ms)
        }
    }
}

/// Everything said in `conversation`, in reading order: each message, and
/// before it an item for each thought, tool call and result in it, and for
/// each text said before the last of them ("I'll read the file first.").
pub fn items(source_id: &str, conversation: &Value) -> Vec<NormalizedChatItem> {
    let model = filled(conversation, "model");
    let mut last_ms = field(conversation, "created_at").and_then(iso_to_ms);
    let mut items = Vec::new();
    for (message, branch) in messages(conversation) {
        let uuid = uuid_of(message);
        let mut problems = Vec::new();
        let own = field(message, "created_at");
        // One with no stamp of its own is just after the one before it.
        let sent = own_stamp_ms(own, "created_at", iso_to_ms, &mut problems)
            .or_else(|| last_ms.map(|before| before + 1));
        last_ms = sent.or(last_ms);
        let author = Author::of_message(field(message, "sender"), model);

        let content = list(message, "content");
        let is_step = |block: &Value| {
            matches!(
                field(block, "type"),
                Some("thinking" | "tool_use" | "tool_result")
            )
        };
        let is_text = |block: &&Value| field(block, "type") == Some("text");
        let answer_from = content.iter().rposition(is_step).map_or(0, |i| i + 1);
        for (at, block) in content[..answer_from].iter().enumerate() {
            let text = content::block(block);
            // A thought claude.ai sent no words of.
            let is_empty = text.is_empty() && field(block, "type") == Some("thinking");
            if is_empty || !is_step(block) && !is_text(&block) {
                continue;
            }
            let mut problems = Vec::new();
            let started = field(block, "start_timestamp");
            let started = own_stamp_ms(started, "start_timestamp", iso_to_ms, &mut problems)
                .or_else(|| sent.map(|ms| ms + at as i64 + 1));
            let id = block_id(source_id, uuid, at, block, started);
            let kind = field(block, "type").unwrap_or("");
            let step = is_step(block).then(|| Author::of_step(kind, model));
            let by = step.as_ref().unwrap_or(&author);
            items.push(NormalizedChatItem {
                is_aside: is_step(block),
                branch: branch.clone(),
                problems,
                ..by.item(id, text, started)
            });
        }

        let answer = content[answer_from..].iter().filter(is_text);
        let mut said: Vec<Block> = answer.flat_map(content::block).collect();
        said.extend(content::sources_list(content.iter().filter(is_text)));
        let pasted = list(message, "attachments").iter();
        said.extend(pasted.flat_map(content::attachment));
        let files: Vec<_> = list(message, "files").iter().filter_map(file).collect();
        items.push(NormalizedChatItem {
            kind: match files.is_empty() {
                true => ItemKind::Text,
                false => ItemKind::Attachment,
            },
            attachments: files,
            branch,
            problems,
            ..author.item(ids::message(source_id, uuid, sent), said, sent)
        });
    }
    items
}

fn uuid_of(message: &Value) -> &str {
    field(message, "uuid").unwrap_or("")
}

/// Every message with a uuid, in reading order, with the branches it sits
/// in: the branch ending at the leaf the account last saw, every other
/// version folded in where it forked. An export names no leaf.
fn messages(conversation: &Value) -> Vec<(&Value, Vec<String>)> {
    let messages = list(conversation, "chat_messages").iter();
    let mut by_time: Vec<&Value> = messages.filter(|m| field(m, "uuid").is_some()).collect();
    by_time.sort_by_key(|m| (field(m, "created_at").unwrap_or(""), uuid_of(m)));
    let tree = by_time.into_iter().map(|m| {
        let parent = field(m, "parent_message_uuid");
        (
            TreeNode {
                id: uuid_of(m),
                parent,
            },
            m,
        )
    });
    let leaf = field(conversation, "current_leaf_message_uuid");
    in_reading_order(tree.collect(), leaf)
}

fn block_id(source_id: &str, of: &str, at: usize, block: &Value, ms: Option<i64>) -> Identity {
    match field(block, "type").unwrap_or("") {
        "thinking" => return ids::thinking_block(source_id, of, at, ms),
        "tool_use" => field(block, "id").map(|id| ids::tool_use(source_id, of, id, ms)),
        "tool_result" => {
            field(block, "tool_use_id").map(|id| ids::tool_result(source_id, of, id, ms))
        }
        _ => None,
    }
    // Its place is all that names a text, or a tool's block with no id.
    .unwrap_or_else(|| ids::block_fallback(source_id, of, at, ms))
}

fn file(raw: &Value) -> Option<NormalizedAttachment> {
    let id = ["file_uuid", "id", "uuid"].iter();
    let id = id.filter_map(|key| field(raw, key)).next()?;
    let kind = field(raw, "file_kind").or(field(raw, "file_type"));
    let is_image = kind.is_some_and(|k| k.eq_ignore_ascii_case("image") || k.starts_with("image/"));
    Some(NormalizedAttachment {
        href: None,
        file_name: content::file_name(raw).map(str::to_string),
        mime_type: is_image.then(|| "image/png".to_string()),
        byte_len: None,
        source_url: None,
        ref_id: Some(id.to_string()),
        key: Some(FileKey::of::<ConversationAttachmentRow>(id)),
    })
}

/// A conversation's own node, in its organization and its project.
pub fn chat(source_id: &str, id: &str, payload: &Value, org: Option<&str>) -> NormalizedChat {
    let title = field(payload, "name").filter(|s| !s.is_empty());
    let title = title.unwrap_or("(untitled)").to_string();
    let org = org.map(|org| org_node(source_id, org, None));
    let project = project_of(payload).map(|project| project_node(source_id, project));
    NormalizedChat {
        title: Some(title.clone()),
        containers: org.into_iter().chain(project).collect(),
        ..NormalizedChat::new(ids::conversation(source_id, id), title)
    }
}

/// An organization a person switches to on claude.ai: a personal plan or a
/// Team workspace. One no row names is called by its uuid.
pub fn org_node(source_id: &str, org: &str, name: Option<&str>) -> DataNodeRow {
    let id = ids::organization(source_id, org);
    DataNodeRow::new(id.uuid, source_id, kinds::ORGANIZATION)
        .named(Some(name.unwrap_or(org).to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// A project the store holds no row of, so with no name and no page.
pub fn project_node(source_id: &str, project: &str) -> DataNodeRow {
    let id = ids::project(source_id, project);
    DataNodeRow::new(id.uuid, source_id, kinds::PROJECT)
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// A project's own node, in its organization.
pub fn project(source_id: &str, id: &str, payload: &Value, org: Option<&str>) -> NormalizedChat {
    let name = filled(payload, "name").unwrap_or("(untitled project)");
    // Whoever made it, in a Team workspace often not the account.
    let creator = payload.get("creator").and_then(|c| filled(c, "full_name"));
    let org = org.map(|org| org_node(source_id, org, None));
    NormalizedChat {
        title: Some(format!("Claude Project · {name}")),
        author: creator.map(str::to_string),
        source_url: Some(format!("https://claude.ai/project/{id}")),
        containers: org.into_iter().collect(),
        ..NormalizedChat::new(ids::project(source_id, id), name.to_string())
    }
}

fn dated(project: &Value) -> Option<i64> {
    let stamps = ["created_at", "updated_at"].into_iter();
    stamps
        .filter_map(|key| field(project, key).and_then(iso_to_ms))
        .next()
}

/// A section of a project's page, headed by what it is: upstream says no
/// author for one.
fn section(id: Identity, heading: &str, kind: Kind, text: Vec<Block>) -> NormalizedChatItem {
    let date_ms = id.at;
    NormalizedChatItem {
        author_display: heading.to_string(),
        author_kind: AuthorKind::NoAuthor,
        kind_label: Some(kind),
        text,
        ..NormalizedChatItem::new(id, date_ms)
    }
}

/// What a project says of itself: its description, then its instructions.
/// They have no date but the project's.
pub fn about(source_id: &str, id: &str, project: &Value) -> Vec<NormalizedChatItem> {
    let at = |after: i64| dated(project).map(|ms| ms + after);
    let description = filled(project, "description").map(|text| {
        let id = ids::project_description(source_id, id, at(1));
        let kind = kinds::PROJECT_DESCRIPTION;
        section(id, "Description", kind, blocks::markdown(text))
    });
    let instructions = filled(project, "prompt_template").map(|text| {
        let id = ids::project_instructions(source_id, id, at(2));
        let kind = kinds::PROJECT_INSTRUCTIONS;
        section(id, "Custom instructions", kind, blocks::markdown(text))
    });
    description.into_iter().chain(instructions).collect()
}

/// One knowledge document of `project`, its text cut at `max_bytes`.
pub fn doc(
    source_id: &str,
    id: &str,
    doc: &Value,
    project: &Value,
    max_bytes: Option<usize>,
) -> NormalizedChatItem {
    let created = field(doc, "created_at").and_then(iso_to_ms);
    let ms = created.or_else(|| dated(project).map(|ms| ms + 3));
    section(
        ids::project_document(source_id, id, ms),
        filled(doc, "file_name").unwrap_or("(unnamed document)"),
        kinds::PROJECT_KNOWLEDGE,
        clamped_doc(field(doc, "content").unwrap_or(""), max_bytes),
    )
}

/// Bound one knowledge document's inline text, appending a visible
/// marker when it is cut. Truncates on a char boundary so the result is
/// still valid UTF-8, and says how much was dropped so a reader knows
/// to raise the ceiling (or open the source) rather than assuming the
/// document ends there.
fn clamped_doc(content: &str, max_bytes: Option<usize>) -> Vec<Block> {
    let Some(max) = max_bytes.filter(|max| content.len() > *max) else {
        return blocks::markdown(content);
    };
    let mut cut = max;
    while cut > 0 && !content.is_char_boundary(cut) {
        cut -= 1;
    }
    let note = format!(
        "[truncated: showing {cut} of {} bytes — raise max_project_doc_bytes to see more; \
         the raw store has all of it]",
        content.len()
    );
    let mut said = blocks::markdown(&content[..cut]);
    said.push(Block::Para(vec![blocks::em(note)]));
    said
}

#[cfg(test)]
mod project_doc_tests {
    use super::*;

    #[test]
    fn short_docs_are_untouched() {
        assert_eq!(clamped_doc("hello", Some(128)), blocks::markdown("hello"));
        assert_eq!(clamped_doc("hello", None), blocks::markdown("hello"));
    }

    /// The whole point of the ceiling: a book-sized knowledge doc must
    /// not reach the page (or the node) at full length.
    #[test]
    fn long_docs_are_cut_and_say_so() {
        let big = "x".repeat(10_000);
        let out = blocks::draw(&clamped_doc(&big, Some(100)));
        assert!(
            out.len() < 400,
            "expected a bounded result, got {}",
            out.len()
        );
        assert!(out.starts_with(&"x".repeat(100)));
        assert!(
            out.contains("truncated: showing 100 of 10000 bytes"),
            "a reader has to be able to tell the doc was cut: {out}"
        );
    }

    /// Cutting mid-codepoint would produce invalid UTF-8; we back up to
    /// the previous boundary instead. 'é' is two bytes, so a limit of 5
    /// lands inside the third one.
    #[test]
    fn cuts_on_a_char_boundary() {
        let s = "ééé";
        assert_eq!(s.len(), 6);
        let out = blocks::draw(&clamped_doc(s, Some(5)));
        assert!(out.starts_with("éé"), "got {out:?}");
        assert!(out.contains("showing 4 of 6 bytes"), "got {out:?}");
    }

    /// A zero ceiling keeps the marker rather than emitting an empty
    /// section, so the doc still shows up as existing.
    #[test]
    fn zero_ceiling_still_names_the_document() {
        let out = blocks::draw(&clamped_doc("anything", Some(0)));
        assert!(out.contains("showing 0 of 8 bytes"), "got {out:?}");
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;
    use serde_json::json;

    fn msg(uuid: &str, parent: Option<&str>, at: &str) -> Value {
        json!({"uuid": uuid, "parent_message_uuid": parent, "sender": "human", "created_at": at})
    }

    fn placed(msgs: &[Value], leaf: Option<&str>) -> Vec<(String, String)> {
        messages(&json!({"chat_messages": msgs, "current_leaf_message_uuid": leaf}))
            .into_iter()
            .map(|(m, branch)| (uuid_of(m).to_string(), branch.join("/")))
            .collect()
    }

    /// An edited prompt starts a branch. The edit left behind, and its
    /// answer, are kept on their own branch just before the edit that
    /// replaced them, where they used to read as if sent in turn.
    #[test]
    fn the_edit_left_behind_is_kept_on_its_own_branch() {
        let msgs = [
            msg("q1", Some("00000000-0000-4000-8000-000000000000"), "1"),
            msg("a1", Some("q1"), "2"),
            msg("q2-old", Some("a1"), "3"),
            msg("a2-old", Some("q2-old"), "4"),
            msg("q2", Some("a1"), "5"),
            msg("a2", Some("q2"), "6"),
        ];
        let on = |id: &str, b: &str| (id.to_string(), b.to_string());
        assert_eq!(
            placed(&msgs, Some("a2")),
            [
                on("q1", ""),
                on("a1", ""),
                on("q2-old", "q2-old"),
                on("a2-old", "q2-old"),
                on("q2", ""),
                on("a2", ""),
            ]
        );
    }

    /// An export-shaped payload has no leaf, and a chain can loop: every
    /// message, by time, on one branch.
    #[test]
    fn no_leaf_or_a_loop_reads_every_message_by_time() {
        let msgs = [msg("q1", None, "1"), msg("a1", Some("q1"), "2")];
        let flat = [
            ("q1".to_string(), String::new()),
            ("a1".to_string(), String::new()),
        ];
        assert_eq!(placed(&msgs, None), flat);
        assert_eq!(placed(&msgs, Some("nope")), flat);
        let looped = [msg("q1", Some("a1"), "1"), msg("a1", Some("q1"), "2")];
        assert_eq!(placed(&looped, Some("a1")).len(), 2);
    }
}
