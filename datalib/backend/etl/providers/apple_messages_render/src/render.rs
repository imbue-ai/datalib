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

use datalib_etl_render::blocks::{self, typed, Block, Inline};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::doltlite_raw;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::render::{ChatRenderer, RenderProfile, ENTITY_KIND_CONVERSATION};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, NormalizedReaction, Recipient, UpstreamRef,
};
use datalib_etl_chat_common::unread::{integer_order, is_unread, Marks, ReadMark};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{changed_rows, Inputs, RawRange, RenderUnit, RenderUnits};
use datalib_etl_render::pages::{block_on, pages_of_rows, PageSize};
use datalib_handle::Handle;
use datalib_id::{entity_id_str, IdNamespace};
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_time::RecordStampPrecision;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::Row;

use crate::typedstream::attributed_body_text;
use datalib_sql::{sql, sql_id, Sql};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 12;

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
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// What one pass rendered, and the messages it had to leave out.
#[derive(Debug, Default)]
pub struct Rendered {
    pub rendered: usize,
    /// Chats left alone: nothing they read changed.
    pub skipped: usize,
    /// The commit the pass read; `None` when there was none to read.
    pub new_head: Option<String>,
    pub dropped: Vec<Dropped>,
}

/// The table [`Dropped`] names rows of. Every pass looks at every row's
/// key, so a pass's list is whole for it.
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

/// What a message's row and the item built from it come to: a guess at
/// a short text with its `attributedBody`, not a measurement. It turns a
/// page's byte budget into a count of messages, which the join table's
/// key answers without reading one.
const MESSAGE_BYTES: u64 = 1024;

/// Renders the chats this pass has to, a page at a time.
/// `on_render_units` is called with each page's render units before the
/// next page is read; its first call names, with no inputs, the chats
/// the pass looked for and found gone, so their documents are deleted.
pub fn render(
    raw_dir: &Path,
    source_id: &str,
    progress: &Progress,
    range: RawRange<'_>,
    size: PageSize,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
) -> Result<Rendered> {
    let db_path = doltlite_raw::db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(Rendered::default());
    }
    // No commit means nothing has been committed to render, which is
    // emptiness rather than a reason to read the working set.
    let Some(reader) = block_on(doltlite_raw::open_reader(&db_path, range.pin))? else {
        return Ok(Rendered::default());
    };
    let blob_step = datalib_etl::blob_cas::step_of_tree(raw_dir);
    let pass = Pass {
        pool: reader.pool(),
        source_id,
        blob_step: &blob_step,
        progress,
        range,
        size,
    };
    let rendered = pass.run(reader.pin(), on_doc_complete, on_render_units);
    // Closed, not dropped, on the error path too: the next open of this
    // store is a second connection until this one is actually gone.
    block_on(reader.close());
    rendered
}

struct Pass<'a> {
    pool: &'a SqlitePool,
    source_id: &'a str,
    blob_step: &'a str,
    progress: &'a Progress,
    range: RawRange<'a>,
    size: PageSize,
}

impl Pass<'_> {
    fn run(
        &self,
        pin: &datalib_etl::pin::Pin,
        on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
        on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
    ) -> Result<Rendered> {
        // chat.db's tables arrive with the first mirror; a store opened
        // before one succeeded has nothing to render yet.
        if !block_on(doltlite_raw::table_exists(self.pool, "handle"))? {
            return Ok(Rendered::default());
        }
        let chats = block_on(Chats::load(self.pool))?;
        let dropped = block_on(dropped(self.pool))?;
        let forward = match block_on(changed_rows(self.pool, self.range, pin, FORWARD_TABLES))? {
            Some(changed) => Some(block_on(forward_chats(self.pool, &changed, &chats))?),
            None => None,
        };
        let plan = plan(&chats, self.range, forward.as_ref());
        on_render_units(&plan.gone)?;

        let rowids: Vec<i64> = plan.render.iter().map(|&i| chats.rows[i].rowid).collect();
        let counts = block_on(message_counts(self.pool, &rowids))?;
        let weights: Vec<u64> = rowids
            .iter()
            .map(|r| counts.get(r).copied().unwrap_or(0))
            .collect();
        let profile = profile();
        let mut renderer = ChatRenderer::new(
            &profile,
            self.source_id,
            self.blob_step,
            plan.render.len(),
            self.progress,
            on_doc_complete,
        );
        let no_blobs = BlobBundle::default();
        for page in pages_of_rows(&weights, MESSAGE_BYTES, self.size) {
            let page: Vec<&ChatRow> = plan.render[page].iter().map(|&i| &chats.rows[i]).collect();
            for chat in block_on(self.load_page(&chats, &page))? {
                renderer.render_chat(&chat, &no_blobs)?;
            }
            on_render_units(&renderer.take_render_units())?;
        }
        Ok(Rendered {
            rendered: renderer.finish().docs_rendered,
            skipped: plan.skipped,
            new_head: Some(pin.commit().to_string()),
            dropped,
        })
    }

    /// The chats of `page`, each with every message it holds.
    async fn load_page(&self, chats: &Chats, page: &[&ChatRow]) -> Result<Vec<NormalizedChat>> {
        let pool = self.pool;
        let mut builds: Vec<ChatBuild> = page.iter().map(|row| chats.build(row)).collect();
        let at: HashMap<i64, usize> = page
            .iter()
            .enumerate()
            .map(|(i, row)| (row.rowid, i))
            .collect();

        let rowids: Vec<i64> = page.iter().map(|row| row.rowid).collect();
        let joins: Vec<(i64, i64)> = sql!(
            "apple_messages_render.list_messages_of_chats",
            "SELECT chat_id, message_id FROM chat_message_join \
              WHERE chat_id IN (SELECT value FROM json_each(?1)) \
              ORDER BY chat_id, message_id"
        )
        .query_as()
        .bind(serde_json::to_string(&rowids)?)
        .fetch_all(pool)
        .await
        .context("select a page's chat_message_join")?;
        let mut chat_of_message: HashMap<i64, usize> = HashMap::new();
        for (chat_id, message_id) in joins {
            let i = at[&chat_id];
            builds[i]
                .inputs
                .read("chat_message_join", &format!("{chat_id}|{message_id}"));
            // A message joined to several chats is the last one's.
            if chats.owner(message_id).unwrap_or(chat_id) == chat_id {
                chat_of_message.insert(message_id, i);
            }
        }
        let message_ids: Vec<i64> = chat_of_message.keys().copied().collect();
        let message_ids = serde_json::to_string(&message_ids)?;

        let mut attachments: HashMap<i64, Vec<NormalizedAttachment>> = HashMap::new();
        let files = sql!(
            "apple_messages_render.list_attachments_of_messages",
            "SELECT j.message_id, a.ROWID AS attachment_id, a.filename, a.mime_type, \
                    a.transfer_name, a.total_bytes \
               FROM message_attachment_join j \
               JOIN attachment a ON a.ROWID = j.attachment_id \
              WHERE j.message_id IN (SELECT value FROM json_each(?1)) \
              ORDER BY j.message_id, j.attachment_id"
        )
        .query()
        .bind(&message_ids)
        .fetch_all(pool)
        .await
        .context("select a page's attachments")?;
        for r in &files {
            let (message_id, attachment_id): (i64, i64) =
                (r.get("message_id"), r.get("attachment_id"));
            let inputs = &builds[chat_of_message[&message_id]].inputs;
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

        let thread_originator = chats.thread_originator;
        let messages = Sql::dynamic(
            sql_id!("apple_messages_render.list_messages"),
            format!(
                // Safe: the one interpolation is one of two literals in `Chats::load`.
                "SELECT ROWID, guid, text, attributedBody, date, is_from_me, is_read, handle_id, \
                    item_type, other_handle, group_action_type, group_title, associated_message_guid, \
                    associated_message_type, associated_message_emoji, {thread_originator} \
               FROM message WHERE ROWID IN (SELECT value FROM json_each(?1)) \
              ORDER BY date, ROWID"
            ),
        )
        .query()
        .bind(&message_ids)
        .fetch_all(pool)
        .await
        .context("select a page's messages")?;
        for r in &messages {
            let rowid: i64 = r.get("ROWID");
            let chat = &mut builds[chat_of_message[&rowid]];
            chat.add_message(
                r,
                &chats.handles,
                attachments.remove(&rowid),
                self.source_id,
            );
        }
        Ok(builds
            .into_iter()
            .map(|c| c.finish(self.source_id))
            .collect())
    }
}

/// The handles the account holding a chat goes by: `me:self`, which its
/// own messages are written under, and the address or number its
/// `account_login` names (`E:` or `P:` before it). None for a login of
/// another shape.
fn account_handles(login: Option<&str>) -> Vec<Handle> {
    let own = login.and_then(|l| match l.split_once(':') {
        Some(("E" | "e", address)) => Handle::email(address),
        Some(("P" | "p", number)) => Handle::phone(number),
        _ => None,
    });
    match own {
        Some(handle) => vec![Handle::me(), handle],
        None => Vec::new(),
    }
}

/// What every chat looks up, read whole: one row per chat, per person
/// and per person in a chat, but none per message.
struct Chats {
    handles: HashMap<i64, String>,
    rows: Vec<ChatRow>,
    by_rowid: HashMap<i64, usize>,
    members: HashMap<i64, Vec<i64>>,
    /// The chat of each message joined to more than one chat: the last,
    /// as a walk of the join table in key order leaves it.
    owners: HashMap<i64, i64>,
    /// `thread_originator_guid`, or a NULL in its place for an older
    /// `chat.db`, which predates inline replies.
    thread_originator: &'static str,
}

struct ChatRow {
    rowid: i64,
    guid: String,
    identifier: Option<String>,
    display_name: Option<String>,
    /// The Apple ID or number the chat was held under: `E:` an address,
    /// `P:` a number.
    account_login: Option<String>,
}

impl Chats {
    async fn load(pool: &SqlitePool) -> Result<Self> {
        let handles: HashMap<i64, String> = sql!(
            "apple_messages_render.list_handles",
            "SELECT ROWID, id FROM handle"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .context("select handle")?
        .into_iter()
        .collect();
        let rows: Vec<ChatRow> = sql!(
            "apple_messages_render.list_chats",
            "SELECT ROWID, guid, chat_identifier, display_name, account_login FROM chat ORDER BY ROWID"
        )
        .query()
        .fetch_all(pool)
        .await
        .context("select chat")?
        .iter()
        .map(|r| ChatRow {
            rowid: r.get("ROWID"),
            guid: r.get("guid"),
            identifier: r.get("chat_identifier"),
            display_name: r.get("display_name"),
            account_login: r.get("account_login"),
        })
        .collect();
        let by_rowid = rows.iter().enumerate().map(|(i, r)| (r.rowid, i)).collect();
        let mut members: HashMap<i64, Vec<i64>> = HashMap::new();
        let pairs: Vec<(i64, i64)> = sql!(
            "apple_messages_render.list_chat_members",
            "SELECT chat_id, handle_id FROM chat_handle_join"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .context("select chat_handle_join")?;
        for (chat_id, handle_id) in pairs {
            members.entry(chat_id).or_default().push(handle_id);
        }
        let owners: HashMap<i64, i64> = sql!(
            "apple_messages_render.list_messages_in_several_chats",
            "SELECT message_id, max(chat_id) FROM chat_message_join \
              WHERE chat_id IN (SELECT ROWID FROM chat) \
              GROUP BY message_id HAVING count(*) > 1"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .context("select the messages in several chats")?
        .into_iter()
        .collect();
        let thread_originator =
            if doltlite_raw::column_exists(pool, "message", "thread_originator_guid").await? {
                "thread_originator_guid"
            } else {
                "NULL AS thread_originator_guid"
            };
        Ok(Chats {
            handles,
            rows,
            by_rowid,
            members,
            owners,
            thread_originator,
        })
    }

    /// The chat a message joined to several is in; `None` for one joined
    /// to one at most.
    fn owner(&self, message_id: i64) -> Option<i64> {
        self.owners.get(&message_id).copied()
    }

    fn guid(&self, chat_id: i64) -> Option<&str> {
        let &i = self.by_rowid.get(&chat_id)?;
        Some(&self.rows[i].guid)
    }

    /// `row` with its people and no message yet.
    fn build(&self, row: &ChatRow) -> ChatBuild {
        let inputs = Inputs::default();
        inputs.read("chat", &row.rowid.to_string());
        let mut participants = Vec::new();
        for &handle_id in self.members.get(&row.rowid).into_iter().flatten() {
            inputs.read("chat_handle_join", &format!("{}|{handle_id}", row.rowid));
            inputs.read("handle", &handle_id.to_string());
            if let Some(id) = self.handles.get(&handle_id) {
                participants.push(id.clone());
            }
        }
        ChatBuild {
            guid: row.guid.clone(),
            identifier: row.identifier.clone(),
            display_name: row.display_name.clone(),
            account_login: row.account_login.clone(),
            participants,
            items: Vec::new(),
            reactions: Vec::new(),
            replies: Vec::new(),
            inputs,
        }
    }
}

/// Every message no chat holds: no join row names it, or each that does
/// names a chat the `chat` table lacks. Keys only, in two walks of the
/// join table and one of the message table's keys; no message is read.
async fn dropped(pool: &SqlitePool) -> Result<Vec<Dropped>> {
    let rowids: Vec<i64> = sql!(
        "apple_messages_render.list_messages_in_no_chat",
        "SELECT ROWID FROM message WHERE ROWID NOT IN \
           (SELECT j.message_id FROM chat_message_join j JOIN chat c ON c.ROWID = j.chat_id) \
         ORDER BY ROWID"
    )
    .query_scalar()
    .fetch_all(pool)
    .await
    .context("select the messages in no chat")?;
    if rowids.is_empty() {
        return Ok(Vec::new());
    }
    let missing: HashMap<i64, i64> = sql!(
        "apple_messages_render.list_missing_chats_of_messages",
        "SELECT message_id, max(chat_id) FROM chat_message_join \
          WHERE message_id IN (SELECT value FROM json_each(?1)) GROUP BY message_id"
    )
    .query_as()
    .bind(serde_json::to_string(&rowids)?)
    .fetch_all(pool)
    .await
    .context("select the chats the messages in no chat name")?
    .into_iter()
    .collect();
    Ok(rowids
        .into_iter()
        .map(|rowid| Dropped {
            rowid,
            missing_chat: missing.get(&rowid).copied(),
        })
        .collect())
}

/// The guids of the chats the diff names, at the pinned commit. A chat
/// the diff names that is gone from it cannot be mapped here; the driver
/// finds it through the row it declared, and names it by its guid.
async fn forward_chats(
    pool: &SqlitePool,
    changed: &HashMap<String, HashSet<String>>,
    chats: &Chats,
) -> Result<HashSet<String>> {
    let keys = |table: &str| changed.get(table).into_iter().flatten();
    let first = |key: &str| key.split('|').next().and_then(|s| s.parse::<i64>().ok());
    let by_chat: Vec<i64> = keys("chat")
        .chain(keys("chat_message_join"))
        .filter_map(|k| first(k))
        .collect();
    let messages: BTreeSet<i64> = keys("message")
        .chain(keys("message_attachment_join"))
        .filter_map(|k| first(k))
        .collect();
    let by_message: Vec<i64> = match messages.is_empty() {
        true => Vec::new(),
        false => sql!(
            "apple_messages_render.list_chats_of_messages",
            "SELECT max(chat_id) FROM chat_message_join \
              WHERE message_id IN (SELECT value FROM json_each(?1)) \
                AND chat_id IN (SELECT ROWID FROM chat) \
              GROUP BY message_id"
        )
        .query_scalar()
        .bind(serde_json::to_string(&messages)?)
        .fetch_all(pool)
        .await
        .context("select the chats of the changed messages")?,
    };
    Ok(by_chat
        .into_iter()
        .chain(by_message)
        .filter_map(|c| chats.guid(c).map(str::to_string))
        .collect())
}

/// The chats a pass renders, by their index in [`Chats::rows`], and the
/// render units it names empty first.
struct Plan {
    render: Vec<usize>,
    /// The chats the pass looked for that no row holds any more, as
    /// render units with no inputs.
    gone: RenderUnits,
    skipped: usize,
}

/// Every chat, or on a narrowed pass the ones the diff names in
/// `changed` and the ones the driver found stale, both by guid.
fn plan(chats: &Chats, range: RawRange<'_>, changed: Option<&HashSet<String>>) -> Plan {
    let Some(wanted) = range.narrow(changed) else {
        return Plan {
            render: (0..chats.rows.len()).collect(),
            gone: Vec::new(),
            skipped: 0,
        };
    };
    let render: Vec<usize> = (0..chats.rows.len())
        .filter(|&i| wanted.contains(&chats.rows[i].guid))
        .collect();
    let held: HashSet<&str> = render
        .iter()
        .map(|&i| chats.rows[i].guid.as_str())
        .collect();
    let gone = wanted
        .iter()
        .filter(|guid| !held.contains(guid.as_str()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|key| RenderUnit {
            key: key.clone(),
            inputs: Vec::new(),
        })
        .collect();
    Plan {
        skipped: chats.rows.len() - render.len(),
        render,
        gone,
    }
}

/// How many join rows each chat of `rowids` has, from the join table's
/// key, which leads with the chat: no message is read.
async fn message_counts(pool: &SqlitePool, rowids: &[i64]) -> Result<HashMap<i64, u64>> {
    let rows: Vec<(i64, i64)> = sql!(
        "apple_messages_render.count_messages_of_chats",
        "SELECT chat_id, count(*) FROM chat_message_join \
          WHERE chat_id IN (SELECT value FROM json_each(?1)) GROUP BY chat_id"
    )
    .query_as()
    .bind(serde_json::to_string(rowids)?)
    .fetch_all(pool)
    .await
    .context("count each chat's messages")?;
    Ok(rows
        .into_iter()
        .map(|(chat, n)| (chat, n.max(0) as u64))
        .collect())
}

struct ChatBuild {
    guid: String,
    identifier: Option<String>,
    display_name: Option<String>,
    account_login: Option<String>,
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
    /// One `message` row: an item, or a tapback on one.
    fn add_message(
        &mut self,
        r: &SqliteRow,
        handles: &HashMap<i64, String>,
        attachments: Option<Vec<NormalizedAttachment>>,
        source_id: &str,
    ) {
        let rowid: i64 = r.get("ROWID");
        self.inputs.read("message", &rowid.to_string());
        let handle_id: i64 = r.get("handle_id");
        if handle_id > 0 {
            self.inputs.read("handle", &handle_id.to_string());
        }
        let from_me: i64 = r.get("is_from_me");
        let (author_handle, author_display, author_kind) = if from_me == 1 {
            (None, "Me".to_string(), AuthorKind::Account)
        } else {
            match handles.get(&handle_id).or(self.identifier.as_ref()) {
                Some(id) => (handle_of(id), id.clone(), AuthorKind::Named),
                None => (None, "?".to_string(), AuthorKind::Unknown),
            }
        };
        let guid: String = r.get("guid");
        let date_ms = apple_date_ms(r.get("date"));
        let tapback: i64 = r.get("associated_message_type");
        if (2000..4000).contains(&tapback) {
            self.reactions.push(Tapback {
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
                    image: None,
                    date_ms,
                    source_ref: Some(UpstreamRef::new(KIND_REACTION, guid)),
                },
            });
            return;
        }
        let attachments = attachments.unwrap_or_default();
        let item_type: i64 = r.get("item_type");
        let mut mentions = Vec::new();
        let event = (item_type != 0).then(|| {
            let actor = match &author_kind {
                AuthorKind::Account => blocks::text("You"),
                AuthorKind::Unknown => blocks::text("Someone"),
                _ => blocks::person(&author_display, author_handle.as_ref()),
            };
            let other: i64 = r.get("other_handle");
            if other > 0 {
                self.inputs.read("handle", &other.to_string());
            }
            let other = handles.get(&other).map(String::as_str);
            mentions.extend(other.and_then(handle_of));
            group_event(
                item_type,
                r.get("group_action_type"),
                r.get("group_title"),
                actor,
                other,
            )
        });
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
        let kind = match (&event, attachments.is_empty()) {
            (Some(_), _) => ItemKind::System,
            (None, false) => ItemKind::Attachment,
            (None, true) => ItemKind::Text,
        };
        let mut problems = Vec::new();
        let said = body_text(r.get("text"), r.get("attributedBody"), &mut problems);
        let text = match event {
            Some(line) => vec![Block::Para(line)],
            None => said.map(|t| typed(&t)).unwrap_or_default(),
        };
        if let Some(target) = r.get::<Option<String>, _>("thread_originator_guid") {
            self.replies.push((self.items.len(), target));
        }
        self.items.push(NormalizedChatItem {
            place: None,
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
            system_note: None,
            source_url: None,
            kind_label: None,
            source_ref: Some(UpstreamRef::new(KIND_MESSAGE, guid)),
            is_aside: false,
            message_id_header: None,
            branch: Vec::new(),
            unread,
            read_with: None,
            replies: None,
            recipients: (from_me == 0)
                .then(Recipient::the_account)
                .into_iter()
                .collect(),
            mentions,
            problems,
        });
    }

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
                    handle: handle_of(id),
                })
                .collect(),
        };
        let display = title
            .or_else(|| (!self.participants.is_empty()).then(|| self.participants.join(", ")))
            .or(self.identifier)
            .unwrap_or_else(|| self.guid.clone());
        NormalizedChat {
            named_after,
            account_handles: account_handles(self.account_login.as_deref()),
            inputs: self.inputs.declared(),
            containers: Vec::new(),
            filed_under: Vec::new(),
            kind: None,
            chat_uuid,
            external_id: Some(self.guid.clone()),
            id: self.guid,
            display,
            title: None,
            author: None,
            upstream_account: None,
            source_url: None,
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

/// A Messages handle is a phone number or an Apple ID's address.
fn handle_of(id: &str) -> Option<Handle> {
    Handle::phone(id).or_else(|| Handle::email(id))
}

/// `actor` did it, to `other` where it was done to someone.
fn group_event(
    item_type: i64,
    action: i64,
    title: Option<String>,
    actor: Inline,
    other: Option<&str>,
) -> Vec<Inline> {
    let other = other.map_or_else(
        || blocks::text("someone"),
        |id| blocks::person(id, handle_of(id).as_ref()),
    );
    let plain = |did: &str| vec![blocks::text(did)];
    let did = match (item_type, action) {
        (1, 0) => vec![
            blocks::text(" added "),
            other,
            blocks::text(" to the group"),
        ],
        (1, 1) => vec![
            blocks::text(" removed "),
            other,
            blocks::text(" from the group"),
        ],
        (2, _) => plain(&format!(" named the group “{}”", title.unwrap_or_default())),
        (3, _) => plain(" left the group"),
        _ => return plain(&format!("Messages event (item_type {item_type})")),
    };
    std::iter::once(actor).chain(did).collect()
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
    fn a_group_event_names_who_did_it_and_to_whom() {
        let worf = || blocks::person("+12025550102", handle_of("+12025550102").as_ref());
        let drawn = |item_type, action, other| {
            let line = group_event(item_type, action, None, worf(), other);
            blocks::draw(&[Block::Para(line)]).trim_end().to_string()
        };
        let chip = "[+12025550102](tel:+12025550102 \"+12025550102\")";
        assert_eq!(drawn(3, 0, None), format!("{chip} left the group"));
        assert_eq!(
            drawn(1, 0, Some("q@continuum.test")),
            format!(
                "{chip} added [q@continuum.test](mailto:q@continuum.test \"q@continuum.test\") \
                 to the group"
            )
        );
        assert_eq!(
            drawn(1, 1, None),
            format!("{chip} removed someone from the group")
        );
    }

    #[test]
    fn the_account_login_names_the_account() {
        let names = |login| -> Vec<String> {
            account_handles(login)
                .iter()
                .map(|h| h.as_str().to_string())
                .collect()
        };
        assert_eq!(
            names(Some("E:picard@enterprise.example")),
            ["me:self", "email:picard@enterprise.example"]
        );
        assert_eq!(
            names(Some("P:+12025550101")),
            ["me:self", "tel:+12025550101"]
        );
        assert!(names(Some("picard")).is_empty());
        assert!(names(None).is_empty());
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
