//! Read the mirrored `chat.db` out of the raw store and render it
//! through chat-common.
//!
//! The store is `chat.db` table for table, so rows are tied together
//! the way Messages ties them — by rowid, with `chat_message_join`
//! putting a message in its chat. Identity comes from the guids beside
//! the rowids: a chat is its `chat.guid`, a message its `message.guid`,
//! both Apple-issued and the same in every copy of one account's
//! database. Attachments are named, not copied (INGEST.md says why), so
//! each renders as a placeholder carrying its path.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::changed_chats;
use datalib_etl_chat_common::render::{RenderProfile, ENTITY_KIND_CONVERSATION};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, NormalizedReaction, Recipient, UpstreamRef,
};
use datalib_etl_chat_common::unread::{integer_order, is_unread, Marks, ReadMark};
use datalib_etl_chat_common::TextFormat;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{changed_rows, Inputs, RawRange};
use datalib_handle::Handle;
use datalib_id::{entity_id_str, IdNamespace};
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_time::RecordStampPrecision;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use crate::typedstream::attributed_body_text;
use datalib_sql::{sql, sql_id, Sql};

/// v2: every id carries its row's `created_at` in its leading bits
///     (`datalib_id`'s v8 layout).
/// v4: the author span carries the author's handle as `data-handle`.
/// v5: a `+1` number without ten digits after the 1 has no handle.
/// v6: a message someone else sent is to the account (`to:me`).
/// v7: a body that cannot be decoded is a problem on its message.
/// v8: a body archived as an NSMutableAttributedString decodes; a
///     message in no chat is a problem.
/// v9: a chat is one document, keyed on the chat's own uuid, rather than
///     one per month; an inline reply is a reply edge to its thread's
///     first message.
pub const RENDER_VERSION: u32 = 9;

pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_MESSAGE: &str = "message";
/// A tapback: a message row in `chat.db`, keyed on its own guid.
pub const KIND_REACTION: &str = "reaction";

/// The tables whose diff names a changed chat: the chat itself, a
/// message, or a join that puts a message in a chat or a file on a
/// message. Handles and attachments reach their chats through the rows
/// each chat declares it read.
const FORWARD_TABLES: &[&str] = &[
    "chat",
    "chat_message_join",
    "message",
    "message_attachment_join",
];

/// Milliseconds between the unix epoch and Apple's (2001-01-01).
const APPLE_EPOCH_MS: i64 = 978_307_200_000;

/// `date_ms` is the item's `date_ms`, so the stamp in the id is the
/// row's; a chat's and a document's ids carry none, their rows' stamps
/// being derived from their items.
fn uuid(source_id: &str, entity_kind: &str, natural_key: &str, date_ms: Option<i64>) -> String {
    entity_id_str(
        IdNamespace::AppleMessages,
        source_id,
        None,
        entity_kind,
        natural_key,
        STAMP_PRECISION.stored_ms(date_ms),
    )
}

pub fn chat_uuid(source_id: &str, chat_guid: &str) -> String {
    uuid(source_id, ENTITY_KIND_CONVERSATION, chat_guid, None)
}

pub fn message_uuid(source_id: &str, message_guid: &str, date_ms: Option<i64>) -> String {
    uuid(source_id, KIND_MESSAGE, message_guid, date_ms)
}

fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: STAMP_PRECISION,
        provider: Provider::AppleMessages,
        source_label: "Messages".to_string(),
        chat_kind: crate::kinds::MESSAGES_CHAT,
        message_kind: crate::kinds::MESSAGES_MESSAGE,
        reaction_kind: crate::kinds::MESSAGES_TAPBACK,
        chat_entity_kind: ENTITY_KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Plain,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

pub use datalib_etl_chat_common::RenderOutcome;

/// What one pass rendered, and the messages it had to leave out.
pub struct Rendered {
    pub outcome: RenderOutcome,
    pub dropped: Vec<Dropped>,
}

/// The table [`Dropped`] names rows of. Every pass reads all of it, so a
/// pass's list is whole for it.
pub const DROPPED_FROM: &str = "message";

/// A `message` row no chat holds, so no page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub rowid: i64,
    /// The chat a `chat_message_join` row names that the `chat` table
    /// lacks; `None` when no join row names the message at all.
    pub missing_chat: Option<i64>,
}

impl Dropped {
    pub fn entity_id(&self) -> String {
        format!("{DROPPED_FROM}:{}", self.rowid)
    }

    pub fn problem(&self) -> Problem {
        let why = match self.missing_chat {
            Some(chat) => format!(
                "chat_message_join puts it in chat {chat}, which the chat table does not have"
            ),
            None => "no chat_message_join row puts it in a chat".to_string(),
        };
        Problem::explained(Reason::NoIdentity, None, &why)
    }
}

pub fn render(
    raw_dir: &Path,
    source_id: &str,
    progress: &Progress,
    range: RawRange<'_>,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<Rendered> {
    let db_path = doltlite_raw::db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(Rendered {
            outcome: RenderOutcome::default(),
            dropped: Vec::new(),
        });
    }
    let loaded = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            // No commit means nothing has been committed to render, which
            // is emptiness rather than a reason to read the working set.
            let Some(reader) = doltlite_raw::open_reader(&db_path, range.pin).await? else {
                return Ok(Loaded::default());
            };
            // chat.db's tables arrive with the first mirror; a store
            // opened before one succeeded has nothing to render yet.
            if !doltlite_raw::table_exists(reader.pool(), "handle").await? {
                reader.close().await;
                return Ok(Loaded::default());
            }
            let loaded = load(reader.pool(), source_id, range, reader.pin()).await;
            // Closed, not dropped: the next open of this store is a
            // second connection until this one is actually gone.
            reader.close().await;
            loaded
        })
    })?;

    let Loaded {
        chats: all_chats,
        forward,
        head: new_head,
        dropped,
    } = loaded;
    let mut changed = changed_chats(all_chats, range, forward.as_ref(), |guid| {
        chat_uuid(source_id, guid)
    });
    let summary = datalib_etl_chat_common::render_all(
        &profile(),
        &changed.chats,
        source_id,
        &datalib_etl::blob_cas::step_of_tree(raw_dir),
        &HashMap::new(),
        progress,
        on_doc_complete,
    )?;
    changed.render_units.extend(summary.render_units);
    Ok(Rendered {
        outcome: RenderOutcome {
            rendered: summary.docs_rendered,
            skipped: changed.skipped,
            new_head,
            scan_elapsed: None,
            render_units: changed.render_units,
        },
        dropped,
    })
}

#[derive(Default)]
struct Loaded {
    /// Every chat at the pinned commit.
    chats: Vec<NormalizedChat>,
    /// The guids of the chats the diff since the cursor names; `None`
    /// renders everything.
    forward: Option<HashSet<String>>,
    head: Option<String>,
    dropped: Vec<Dropped>,
}

async fn load(
    pool: &SqlitePool,
    source_id: &str,
    range: RawRange<'_>,
    pin: &datalib_etl::pin::Pin,
) -> Result<Loaded> {
    let handles: HashMap<i64, String> = sql!(
        "apple_messages_render.list_handles",
        "SELECT ROWID, id FROM handle"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select handle")?
    .iter()
    .map(|r| (r.get("ROWID"), r.get("id")))
    .collect();

    let mut chats: Vec<ChatBuild> = Vec::new();
    let mut chat_idx: HashMap<i64, usize> = HashMap::new();
    let chat_rows = sql!(
        "apple_messages_render.list_chats",
        "SELECT ROWID, guid, chat_identifier, display_name FROM chat ORDER BY ROWID"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select chat")?;
    for r in &chat_rows {
        let rowid: i64 = r.get("ROWID");
        let inputs = Inputs::default();
        inputs.read("chat", &rowid.to_string());
        chat_idx.insert(rowid, chats.len());
        chats.push(ChatBuild {
            guid: r.get("guid"),
            identifier: r.get::<Option<String>, _>("chat_identifier"),
            display_name: r.get::<Option<String>, _>("display_name"),
            participants: Vec::new(),
            items: Vec::new(),
            reactions: Vec::new(),
            replies: Vec::new(),
            inputs,
        });
    }

    let members = sql!(
        "apple_messages_render.list_chat_members",
        "SELECT chat_id, handle_id FROM chat_handle_join"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select chat_handle_join")?;
    for r in &members {
        let (chat_id, handle_id): (i64, i64) = (r.get("chat_id"), r.get("handle_id"));
        if let Some(&idx) = chat_idx.get(&chat_id) {
            let chat = &mut chats[idx];
            chat.inputs
                .read("chat_handle_join", &format!("{chat_id}|{handle_id}"));
            chat.inputs.read("handle", &handle_id.to_string());
            if let Some(id) = handles.get(&handle_id) {
                chat.participants.push(id.clone());
            }
        }
    }

    let mut chat_of_message: HashMap<i64, usize> = HashMap::new();
    let mut missing_chat_of_message: HashMap<i64, i64> = HashMap::new();
    let joins = sql!(
        "apple_messages_render.list_chat_messages",
        "SELECT chat_id, message_id FROM chat_message_join"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select chat_message_join")?;
    for r in &joins {
        let (chat_id, message_id): (i64, i64) = (r.get("chat_id"), r.get("message_id"));
        match chat_idx.get(&chat_id) {
            Some(&idx) => {
                chats[idx]
                    .inputs
                    .read("chat_message_join", &format!("{chat_id}|{message_id}"));
                chat_of_message.insert(message_id, idx);
            }
            None => {
                missing_chat_of_message.insert(message_id, chat_id);
            }
        }
    }

    let mut attachments: HashMap<i64, Vec<NormalizedAttachment>> = HashMap::new();
    let files = sql!(
        "apple_messages_render.list_message_attachments",
        "SELECT j.message_id, a.ROWID AS attachment_id, a.filename, a.mime_type, \
                a.transfer_name, a.total_bytes \
           FROM message_attachment_join j \
           JOIN attachment a ON a.ROWID = j.attachment_id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select attachment")?;
    for r in &files {
        let (message_id, attachment_id): (i64, i64) = (r.get("message_id"), r.get("attachment_id"));
        let Some(&idx) = chat_of_message.get(&message_id) else {
            continue;
        };
        let inputs = &chats[idx].inputs;
        inputs.read(
            "message_attachment_join",
            &format!("{message_id}|{attachment_id}"),
        );
        inputs.read("attachment", &attachment_id.to_string());
        let filename: Option<String> = r.get("filename");
        attachments
            .entry(message_id)
            .or_default()
            .push(NormalizedAttachment {
                href: None,
                file_name: r.get::<Option<String>, _>("transfer_name").or_else(|| {
                    filename
                        .as_deref()
                        .and_then(|p| p.rsplit('/').next())
                        .map(str::to_string)
                }),
                mime_type: r.get("mime_type"),
                byte_len: r.get::<Option<i64>, _>("total_bytes").filter(|n| *n > 0),
                source_url: filename,
                ref_id: None,
                key: None,
            });
    }

    // An older `chat.db` predates inline replies.
    let thread_originator =
        if doltlite_raw::column_exists(pool, "message", "thread_originator_guid").await? {
            "thread_originator_guid"
        } else {
            "NULL AS thread_originator_guid"
        };
    let messages = Sql::dynamic(sql_id!("apple_messages_render.list_messages"), format!(
        // Safe: the one interpolation is one of two literals above.
        "SELECT ROWID, guid, text, attributedBody, date, is_from_me, is_read, handle_id, item_type, \
                group_action_type, group_title, associated_message_guid, \
                associated_message_type, associated_message_emoji, {thread_originator} \
           FROM message ORDER BY date, ROWID"
    )).query()
    .fetch_all(pool)
    .await
    .context("select message")?;
    let mut dropped = Vec::new();
    for r in &messages {
        let rowid: i64 = r.get("ROWID");
        let Some(&idx) = chat_of_message.get(&rowid) else {
            dropped.push(Dropped {
                rowid,
                missing_chat: missing_chat_of_message.get(&rowid).copied(),
            });
            continue;
        };
        let chat = &mut chats[idx];
        chat.inputs.read("message", &rowid.to_string());
        let handle_id: i64 = r.get("handle_id");
        if handle_id > 0 {
            chat.inputs.read("handle", &handle_id.to_string());
        }
        let from_me: i64 = r.get("is_from_me");
        let (author_handle, author_display, author_kind) = if from_me == 1 {
            (None, "Me".to_string(), AuthorKind::Account)
        } else {
            match handles.get(&handle_id).or(chat.identifier.as_ref()) {
                // A Messages handle is a phone number or an Apple ID email.
                Some(id) => (
                    Handle::tel(id).or_else(|| Handle::email(id)),
                    id.clone(),
                    AuthorKind::Named,
                ),
                None => (None, "?".to_string(), AuthorKind::Unknown),
            }
        };
        let guid: String = r.get("guid");
        let date_ms = apple_date_ms(r.get("date"));
        let tapback: i64 = r.get("associated_message_type");
        if (2000..4000).contains(&tapback) {
            chat.reactions.push(Tapback {
                target: r
                    .get::<Option<String>, _>("associated_message_guid")
                    .map(|s| target_guid(&s).to_string())
                    .unwrap_or_default(),
                removal: tapback >= 3000,
                reaction: NormalizedReaction {
                    count: 1,
                    reaction_uuid: uuid(source_id, KIND_REACTION, &guid, date_ms),
                    reactor_handle: author_handle,
                    reactor_kind: author_kind,
                    reactor_display: author_display,
                    emoji: tapback_emoji(tapback % 1000, r.get("associated_message_emoji")),
                    date_ms,
                    source_ref: Some(UpstreamRef::new(KIND_REACTION, guid)),
                },
            });
            continue;
        }
        let attachments = attachments.remove(&rowid).unwrap_or_default();
        let item_type: i64 = r.get("item_type");
        let system_note = (item_type != 0)
            .then(|| group_event(item_type, r.get("group_action_type"), r.get("group_title")));
        let read_mark = r
            .get::<Option<i64>, _>("is_read")
            .map(|read| ReadMark::Read(read != 0));
        let unread = is_unread(
            &rowid.to_string(),
            from_me != 0,
            Marks {
                own: read_mark.as_ref(),
                conversation: None,
            },
            integer_order,
        );
        let kind = match (&system_note, attachments.is_empty()) {
            (Some(_), _) => ItemKind::System,
            (None, false) => ItemKind::Attachment,
            (None, true) => ItemKind::Text,
        };
        let mut problems = Vec::new();
        let text = body_text(r.get("text"), r.get("attributedBody"), &mut problems);
        if let Some(target) = r.get::<Option<String>, _>("thread_originator_guid") {
            chat.replies.push((chat.items.len(), target));
        }
        chat.items.push(NormalizedChatItem {
            reply_to: None,
            message_uuid: message_uuid(source_id, &guid, date_ms),
            author_handle,
            author_kind,
            author_display,
            date_ms,
            date_offset_secs: None,
            text,
            kind,
            attachments,
            reactions: Vec::new(),
            labels: Vec::new(),
            system_note,
            source_url: None,
            kind_label: None,
            source_ref: Some(UpstreamRef::new(KIND_MESSAGE, guid)),
            is_aside: false,
            branch: Vec::new(),
            unread,
            replies: None,
            recipients: (from_me == 0)
                .then(Recipient::the_account)
                .into_iter()
                .collect(),
            mentions: Vec::new(),
            problems,
        });
    }

    let forward = changed_rows(pool, range, pin, FORWARD_TABLES)
        .await?
        .map(|changed| forward_chats(&changed, &chats, &chat_idx, &chat_of_message));
    Ok(Loaded {
        chats: chats.into_iter().map(|c| c.finish(source_id)).collect(),
        forward,
        head: Some(pin.commit().to_string()),
        dropped,
    })
}

/// The guids of the chats the diff names, at the pinned commit. A chat
/// the diff names that is gone from it cannot be mapped here; the driver
/// finds it through the row it declared, and `narrow_by` reports it gone.
fn forward_chats(
    changed: &HashMap<String, HashSet<String>>,
    chats: &[ChatBuild],
    chat_idx: &HashMap<i64, usize>,
    chat_of_message: &HashMap<i64, usize>,
) -> HashSet<String> {
    let keys = |table: &str| changed.get(table).into_iter().flatten();
    let first = |key: &str| key.split('|').next().and_then(|s| s.parse::<i64>().ok());
    let by_chat = keys("chat")
        .chain(keys("chat_message_join"))
        .filter_map(|k| first(k))
        .filter_map(|c| chat_idx.get(&c));
    let by_message = keys("message")
        .chain(keys("message_attachment_join"))
        .filter_map(|k| first(k))
        .filter_map(|m| chat_of_message.get(&m));
    by_chat
        .chain(by_message)
        .map(|&idx| chats[idx].guid.clone())
        .collect()
}

struct ChatBuild {
    guid: String,
    identifier: Option<String>,
    display_name: Option<String>,
    participants: Vec<String>,
    items: Vec<NormalizedChatItem>,
    reactions: Vec<Tapback>,
    /// Each inline reply, by its index in `items`, and the guid of the
    /// first message of the thread it was sent in, which is all `chat.db`
    /// records of what it answers.
    replies: Vec<(usize, String)>,
    inputs: Inputs,
}

struct Tapback {
    target: String,
    removal: bool,
    reaction: NormalizedReaction,
}

impl ChatBuild {
    fn finish(mut self, source_id: &str) -> NormalizedChat {
        // Tapbacks, in date order: an add lands on its message, a
        // removal takes the same person's same tapback off it again.
        let index: HashMap<String, usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| Some((it.source_ref.as_ref()?.native_id.clone(), i)))
            .collect();
        for t in self.reactions {
            let Some(&i) = index.get(&t.target) else {
                continue;
            };
            let on = &mut self.items[i].reactions;
            if t.removal {
                if let Some(pos) = on.iter().rposition(|r| {
                    r.reactor_display == t.reaction.reactor_display && r.emoji == t.reaction.emoji
                }) {
                    on.remove(pos);
                }
            } else {
                on.push(t.reaction);
            }
        }

        for (i, target) in &self.replies {
            if let Some(&t) = index.get(target) {
                self.items[*i].reply_to = Some(self.items[t].message_uuid.clone());
            }
        }
        let chat_uuid = chat_uuid(source_id, &self.guid);
        let whole = NormalizedDoc {
            document_uuid: chat_uuid.clone(),
            source_ref: None,
            items: self.items,
            orphan_reactions: Vec::new(),
        };
        let title = self.display_name.filter(|s| !s.trim().is_empty());
        // A chat with no name of its own is called by its people.
        let named_after = match title {
            Some(_) => Vec::new(),
            None => self
                .participants
                .iter()
                .map(|id| NamedPerson {
                    shown: id.clone(),
                    handle: Handle::tel(id).or_else(|| Handle::email(id)),
                })
                .collect(),
        };
        let display = title
            .or_else(|| (!self.participants.is_empty()).then(|| self.participants.join(", ")))
            .or(self.identifier)
            .unwrap_or_else(|| self.guid.clone());
        NormalizedChat {
            named_after,
            account_handles: Vec::new(),
            inputs: self.inputs.declared(),
            containers: Vec::new(),
            filed_under: Vec::new(),
            chat_uuid,
            external_id: Some(self.guid.clone()),
            id: self.guid,
            display,
            title: None,
            account: None,
            author: None,
            project: None,
            upstream_account: None,
            source_url: None,
            org_uuid: None,
            org_name: None,
            render_units: vec![whole],
        }
    }
}

/// `message.date`: nanoseconds since 2001 in any database written this
/// decade, seconds in one older than that. A zero is "no date".
fn apple_date_ms(date: Option<i64>) -> Option<i64> {
    let v = date.filter(|d| *d != 0)?;
    let ms = if v.abs() < 100_000_000_000 {
        v * 1000
    } else {
        v / 1_000_000
    };
    Some(ms + APPLE_EPOCH_MS)
}

/// The body: `text` where the row still has one, else the string inside
/// `attributedBody`. An attachment's placeholder character is not text.
fn body_text(
    text: Option<String>,
    body: Option<Vec<u8>>,
    problems: &mut Vec<Problem>,
) -> Option<String> {
    let raw = match text.filter(|t| !t.is_empty()) {
        Some(t) => t,
        None => {
            let body = body?;
            attributed_body_text(&body).or_else(|| {
                problems.push(Problem::field(
                    "attributedBody",
                    Reason::CoercionFailed,
                    &format!("{} bytes, not a typedstream archive", body.len()),
                ));
                None
            })?
        }
    };
    let cleaned = raw.replace('\u{fffc}', "").trim().to_string();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// `associated_message_guid` is `p:<part>/<guid>` or `bp:<guid>`.
fn target_guid(s: &str) -> &str {
    s.rsplit_once('/')
        .map(|(_, g)| g)
        .or_else(|| s.strip_prefix("bp:"))
        .unwrap_or(s)
}

fn tapback_emoji(kind: i64, custom: Option<String>) -> String {
    match kind {
        0 => "❤️",
        1 => "👍",
        2 => "👎",
        3 => "😂",
        4 => "‼️",
        5 => "❓",
        _ => return custom.unwrap_or_else(|| "?".to_string()),
    }
    .to_string()
}

fn group_event(item_type: i64, action: i64, title: Option<String>) -> String {
    match (item_type, action) {
        (1, 0) => "Added someone to the group".to_string(),
        (1, 1) => "Removed someone from the group".to_string(),
        (2, _) => format!("Named the group “{}”", title.unwrap_or_default()),
        (3, _) => "Left the group".to_string(),
        _ => format!("Messages event (item_type {item_type})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_apple_epoch_in_nanoseconds_or_seconds() {
        // 2026-04-05T09:15:00Z, as a modern row and as a pre-2011 one.
        assert_eq!(
            apple_date_ms(Some(797_073_300_000_000_000)),
            Some(1_775_380_500_000)
        );
        assert_eq!(apple_date_ms(Some(797_073_300)), Some(1_775_380_500_000));
        assert_eq!(apple_date_ms(Some(0)), None);
        assert_eq!(apple_date_ms(None), None);
    }

    #[test]
    fn tapback_targets_and_emoji() {
        assert_eq!(target_guid("p:0/ABC-123"), "ABC-123");
        assert_eq!(target_guid("bp:ABC-123"), "ABC-123");
        assert_eq!(tapback_emoji(0, None), "❤️");
        assert_eq!(tapback_emoji(6, Some("🖖".into())), "🖖");
    }

    #[test]
    fn a_placeholder_only_body_is_no_text() {
        let mut problems = Vec::new();
        assert_eq!(
            body_text(Some("\u{fffc}".into()), None, &mut problems),
            None
        );
        assert_eq!(
            body_text(Some(" hi ".into()), None, &mut problems).as_deref(),
            Some("hi")
        );
        assert_eq!(body_text(None, None, &mut problems), None);
        assert_eq!(problems, vec![], "none of these lost anything");
    }

    /// A body that cannot be decoded is a problem on its message, not only
    /// a log line. Its size is reported, not its bytes.
    #[test]
    fn a_body_that_cannot_be_decoded_is_a_problem_on_its_message() {
        let mut problems = Vec::new();
        assert_eq!(
            body_text(None, Some(b"not an archive".to_vec()), &mut problems),
            None
        );
        assert_eq!(
            problems,
            vec![Problem::field(
                "attributedBody",
                Reason::CoercionFailed,
                "14 bytes, not a typedstream archive",
            )]
        );
    }
}
