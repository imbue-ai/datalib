//! Read the mirrored msgstore tables out of the raw doltlite store and
//! assemble a page of chats at a time for chat-common's renderer.
//!
//! The store is msgstore.db table for table, so every reference between
//! tables is a rowid (`message.chat_row_id -> chat._id -> jid._id`). This
//! is where those are resolved to the natural keys the uuids are minted
//! from: a chat is its `jid.raw_string`, a message is
//! `(chat_jid, key_id, from_me)`. Rowids are stable between backups of one
//! phone, but they are still not identity.

use datalib_etl_render::blocks::{self, typed, Block, Inline};
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl::doltlite_raw::table_exists;
use datalib_etl_chat_common::types::{AuthorKind, FileKey, NamedPerson, Recipient, UpstreamRef};
use datalib_etl_chat_common::unread::{integer_order, is_unread, Marks, ReadMark};
use datalib_etl_chat_common::{
    ItemKind, NormalizedAttachment, NormalizedChat, NormalizedChatItem, NormalizedDoc,
    NormalizedReaction, SharedPlace,
};
use datalib_etl_render::inputs::Inputs;
use datalib_etl_whatsapp::schema_raw::WaMediaFileRow;
use datalib_handle::Handle;
use datalib_schema::problems::{Problem, Reason, Severity};
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use super::ids;
use datalib_sql::{sql, sql_id, Sql};

/// The tables every pass looks at every row's key of, so its
/// [`Dropped`] report is whole for them.
pub const READ_WHOLE: &[&str] = &["chat", "message", "message_add_on"];

/// A row of one of [`READ_WHOLE`]'s tables that parse dropped, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub table: &'static str,
    pub rowid: i64,
    pub severity: Severity,
    pub problem: Problem,
}

impl Dropped {
    fn new(table: &'static str, rowid: i64, why: &str) -> Self {
        Dropped {
            table,
            rowid,
            severity: Severity::Error,
            problem: Problem::explained(Reason::NoIdentity, None, why),
        }
    }

    /// A system notice whose chat the backup no longer has, as a deleted
    /// chat leaves behind: there is nowhere to show it, and nothing anyone
    /// wrote is lost.
    fn notice_without_chat(rowid: i64, chat_row_id: i64) -> Self {
        Dropped {
            table: "message",
            rowid,
            severity: Severity::Warning,
            problem: Problem::lossy_explained(
                "system_notice_without_chat",
                None,
                &format!(
                    "a system notice in chat_row_id {chat_row_id}, which the backup no longer has"
                ),
            ),
        }
    }

    /// The sweep key, spelled as `Unparsed::entity_id` spells one.
    pub fn entity_id(&self) -> String {
        format!("{}:{}", self.table, self.rowid)
    }
}

/// The `message_type` of a system notice: "messages are end-to-end
/// encrypted", "you added …", its text most often empty.
const SYSTEM_NOTICE: i64 = 7;

/// The natural key of a message, resolved from its rowid.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MsgKey {
    pub chat_jid: String,
    pub key_id: String,
    pub from_me: i64,
}

/// What every chat looks up, read whole: one row per chat and per jid,
/// and the names the phone knows, but none per message.
pub struct Msgstore {
    jids: HashMap<i64, String>,
    names: JidNames,
    /// The chats whose `jid_row_id` names a jid row, in `_id` order.
    pub chats: Vec<ChatRow>,
    by_rowid: HashMap<i64, usize>,
    /// The chats with no jid, which no page shows.
    dropped_chats: Vec<Dropped>,
    /// Whether the backup's WhatsApp is new enough to have
    /// `message_call_log` and `call_log`, and `message_location`.
    has_calls: bool,
    has_locations: bool,
}

/// A chat with a jid.
pub struct ChatRow {
    pub rowid: i64,
    jid_row_id: i64,
    /// Its id: the render unit's key.
    pub jid: String,
    subject: Option<String>,
    /// `last_read_message_row_id`: an incoming message with a greater
    /// `_id` is unread. On a real backup that rule gives back each chat's
    /// `unseen_message_count` exactly; a chat nothing was read in points
    /// it at the seed row, `_id` 1.
    read_mark: Option<i64>,
}

/// What a pass found it cannot show: the rows of [`READ_WHOLE`]'s tables
/// no chat holds, and the messages a page leaves out because another
/// holds their key.
pub struct Drops {
    pub dropped: Vec<Dropped>,
    duplicates: HashSet<i64>,
}

impl Msgstore {
    /// `None` until a backup has been mirrored: the store's own tables
    /// are committed when it is first opened, msgstore's with the first
    /// mirror that succeeds.
    pub async fn load(pool: &SqlitePool) -> Result<Option<Self>> {
        if !table_exists(pool, "jid").await? {
            return Ok(None);
        }
        let jids = load_jids(pool).await?;
        let names = JidNames::load(pool, &jids).await?;
        let has_read_mark =
            datalib_etl::doltlite_raw::column_exists(pool, "chat", "last_read_message_row_id")
                .await?;
        let rows = Sql::dynamic(
            sql_id!("whatsapp_render.list_chats"),
            // Audited: one of two literals.
            if has_read_mark {
                "SELECT _id, jid_row_id, subject, last_read_message_row_id FROM chat ORDER BY _id"
            } else {
                "SELECT _id, jid_row_id, subject, NULL AS last_read_message_row_id FROM chat \
                 ORDER BY _id"
            },
        )
        .query()
        .fetch_all(pool)
        .await
        .context("select chat")?;
        let mut chats = Vec::with_capacity(rows.len());
        let mut dropped_chats = Vec::new();
        for r in &rows {
            let rowid: i64 = r.get("_id");
            let jid_row_id: Option<i64> = r.get("jid_row_id");
            let Some((jid_row_id, jid)) = jid_row_id.and_then(|i| Some((i, jids.get(&i)?.clone())))
            else {
                dropped_chats.push(Dropped::new(
                    "chat",
                    rowid,
                    &format!(
                        "its jid_row_id {jid_row_id:?} names no jid row, so the chat has no id"
                    ),
                ));
                continue;
            };
            chats.push(ChatRow {
                rowid,
                jid_row_id,
                jid,
                subject: r.get("subject"),
                read_mark: r.get("last_read_message_row_id"),
            });
        }
        let by_rowid = chats
            .iter()
            .enumerate()
            .map(|(i, c)| (c.rowid, i))
            .collect();
        Ok(Some(Msgstore {
            has_calls: table_exists(pool, "message_call_log").await?
                && table_exists(pool, "call_log").await?,
            has_locations: table_exists(pool, "message_location").await?,
            jids,
            names,
            chats,
            by_rowid,
            dropped_chats,
        }))
    }

    /// Everyone the phone's address book lists, one per handle.
    pub fn people(&self, source_id: &str) -> Vec<NormalizedContact> {
        self.names.directory(source_id)
    }

    fn chat(&self, rowid: Option<i64>) -> Option<&ChatRow> {
        Some(&self.chats[*self.by_rowid.get(&rowid?)?])
    }

    fn kept_chats(&self) -> Result<String> {
        let rowids: Vec<i64> = self.chats.iter().map(|c| c.rowid).collect();
        Ok(serde_json::to_string(&rowids)?)
    }

    /// Every row of [`READ_WHOLE`]'s tables a page would not show, found
    /// from their keys: no message's text is read. A message is in no
    /// kept chat, or a second with one's natural key; a reaction is to a
    /// message no page shows, or in a chat none does.
    pub async fn drops(&self, pool: &SqlitePool) -> Result<Drops> {
        let kept = self.kept_chats()?;
        let mut dropped = self.dropped_chats.clone();
        let chatless: Vec<(i64, Option<i64>, Option<i64>)> = sql!(
            "whatsapp_render.list_messages_in_no_chat",
            // Every msgstore ships a synthetic seed row at `_id=1`, in
            // chat -1 with key -1: an Android schema artifact, not a
            // message.
            "SELECT _id, chat_row_id, message_type FROM message \
              WHERE (chat_row_id IS NULL \
                     OR chat_row_id NOT IN (SELECT value FROM json_each(?1))) \
                AND NOT (chat_row_id IS -1 AND key_id IS '-1') \
              ORDER BY _id"
        )
        .query_as()
        .bind(&kept)
        .fetch_all(pool)
        .await
        .context("select the messages in no chat")?;
        for (rowid, chat_row_id, message_type) in chatless {
            dropped.push(match chat_row_id {
                Some(chat) if message_type == Some(SYSTEM_NOTICE) => {
                    Dropped::notice_without_chat(rowid, chat)
                }
                Some(chat) => Dropped::new(
                    "message",
                    rowid,
                    &format!("its chat_row_id {chat} names no chat this render kept"),
                ),
                None => Dropped::new("message", rowid, "it has no chat_row_id"),
            });
        }

        // Two rows with one natural key would mint one uuid twice; the
        // first, in the order a page reads a chat's messages, is kept.
        let twins: Vec<(i64, String, String, Option<i64>)> = sql!(
            "whatsapp_render.list_messages_with_an_earlier_twin",
            "SELECT _id, jid, key_id, from_me FROM ( \
               SELECT m._id, coalesce(j.raw_string, j.user || '@' || j.server) AS jid, \
                      m.key_id, m.from_me, \
                      row_number() OVER ( \
                        PARTITION BY coalesce(j.raw_string, j.user || '@' || j.server), \
                                     m.key_id, m.from_me \
                        ORDER BY m.chat_row_id, m.sort_id, m.timestamp, m.key_id, m._id) AS n \
                 FROM message m \
                 JOIN chat c ON c._id = m.chat_row_id \
                 JOIN jid j ON j._id = c.jid_row_id) \
              WHERE n > 1 ORDER BY _id"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .context("select the messages that share a key")?;
        let mut duplicates = HashSet::with_capacity(twins.len());
        for (rowid, jid, key_id, from_me) in twins {
            duplicates.insert(rowid);
            dropped.push(Dropped::new(
                "message",
                rowid,
                &format!(
                    "another message in {jid} has its key_id {key_id} and from_me {}; \
                     the first is kept",
                    from_me.unwrap_or(0)
                ),
            ));
        }

        let duplicate_ids = serde_json::to_string(&duplicates.iter().collect::<Vec<_>>())?;
        let reactions: Vec<(i64, Option<i64>, i64, bool)> = sql!(
            "whatsapp_render.list_reactions_no_page_shows",
            "SELECT _id, chat_row_id, parent_message_row_id, parent_kept FROM ( \
               SELECT a._id, a.chat_row_id, a.parent_message_row_id, \
                      coalesce(p._id IS NOT NULL \
                        AND p.chat_row_id IN (SELECT value FROM json_each(?1)) \
                        AND p._id NOT IN (SELECT value FROM json_each(?2)), 0) AS parent_kept \
                 FROM message_add_on a \
                 JOIN message_add_on_reaction r ON r.message_add_on_row_id = a._id \
                 LEFT JOIN message p ON p._id = a.parent_message_row_id \
                WHERE a.parent_message_row_id IS NOT NULL) \
              WHERE NOT parent_kept OR chat_row_id IS NULL \
                 OR chat_row_id NOT IN (SELECT value FROM json_each(?1)) \
              ORDER BY _id"
        )
        .query_as()
        .bind(&kept)
        .bind(&duplicate_ids)
        .fetch_all(pool)
        .await
        .context("select the reactions no page shows")?;
        for (rowid, chat_row_id, parent, parent_kept) in reactions {
            dropped.push(Dropped::new(
                "message_add_on",
                rowid,
                &if parent_kept {
                    format!(
                        "the reaction's chat_row_id {chat_row_id:?} names no chat this render kept"
                    )
                } else {
                    format!("the reaction's message {parent} is not one this render kept")
                },
            ));
        }
        Ok(Drops {
            dropped,
            duplicates,
        })
    }

    /// How many `message` rows each of `chats` has, from the index on
    /// `chat_row_id`: no message is read.
    pub async fn message_counts(
        &self,
        pool: &SqlitePool,
        chats: &[&ChatRow],
    ) -> Result<HashMap<i64, u64>> {
        let rowids: Vec<i64> = chats.iter().map(|c| c.rowid).collect();
        let rows: Vec<(i64, i64)> = sql!(
            "whatsapp_render.count_messages_of_chats",
            "SELECT chat_row_id, count(*) FROM message INDEXED BY message_by_chat_row_id \
              WHERE chat_row_id IN (SELECT value FROM json_each(?1)) GROUP BY chat_row_id"
        )
        .query_as()
        .bind(serde_json::to_string(&rowids)?)
        .fetch_all(pool)
        .await
        .context("count each chat's messages")?;
        Ok(rows
            .into_iter()
            .map(|(chat, n)| (chat, n.max(0) as u64))
            .collect())
    }

    /// The chats of `page` that hold a message, each with every one it
    /// holds, its media, calls, places and reactions.
    pub async fn load_page(
        &self,
        pool: &SqlitePool,
        source_id: &str,
        page: &[&ChatRow],
        drops: &Drops,
    ) -> Result<Vec<NormalizedChat>> {
        let names = &self.names;
        let mut chats: Vec<ChatHeader> = page.iter().map(|row| self.header(row)).collect();
        let at: HashMap<i64, usize> = page
            .iter()
            .enumerate()
            .map(|(i, row)| (row.rowid, i))
            .collect();
        let rowids: Vec<i64> = page.iter().map(|row| row.rowid).collect();

        // 1) Messages, in the order a chat's are kept when two share a key.
        let msg_rows = sql!(
            "whatsapp_render.list_messages_of_chats",
            "SELECT _id, chat_row_id, key_id, from_me, sender_jid_row_id, timestamp, \
                    message_type, text_data \
               FROM message INDEXED BY message_by_chat_row_id \
              WHERE chat_row_id IN (SELECT value FROM json_each(?1)) \
              ORDER BY chat_row_id, sort_id, timestamp, key_id, _id"
        )
        .query()
        .bind(serde_json::to_string(&rowids)?)
        .fetch_all(pool)
        .await
        .context("select a page's messages")?;
        let mut kept: Vec<(&sqlx::sqlite::SqliteRow, MsgKey, usize)> =
            Vec::with_capacity(msg_rows.len());
        let mut key_by_rowid: HashMap<i64, (MsgKey, usize)> =
            HashMap::with_capacity(msg_rows.len());
        for r in &msg_rows {
            let rowid: i64 = r.get("_id");
            let idx = at[&r.get::<i64, _>("chat_row_id")];
            chats[idx].inputs.read("message", &rowid.to_string());
            if drops.duplicates.contains(&rowid) {
                continue;
            }
            let key = MsgKey {
                chat_jid: chats[idx].chat_jid.clone(),
                key_id: r.get("key_id"),
                from_me: r.get("from_me"),
            };
            key_by_rowid.insert(rowid, (key.clone(), idx));
            kept.push((r, key, idx));
        }
        let message_ids: Vec<i64> = key_by_rowid.keys().copied().collect();
        let message_ids = serde_json::to_string(&message_ids)?;

        // 2) Media joined to its `wa_media_files` row, the file's edge: a
        //    page links the file by its path's key, held or not, and a held
        //    file's path is what chat-common reads its size by.
        let media_rows = sql!(
            "whatsapp_render.list_media_of_messages",
            "SELECT m.message_row_id, m.file_path, m.mime_type, m.file_size, \
                    m.media_caption, m.media_name, f.blake3 \
               FROM message_media m \
               LEFT JOIN wa_media_files f INDEXED BY wa_media_files_by_name \
                 ON f.name = m.file_path \
              WHERE m.message_row_id IN (SELECT value FROM json_each(?1)) \
              ORDER BY m.message_row_id"
        )
        .query()
        .bind(&message_ids)
        .fetch_all(pool)
        .await
        .context("select a page's message_media")?;
        let mut media_by_msg: HashMap<i64, Vec<NormalizedAttachment>> = HashMap::new();
        let mut unresolved: HashMap<i64, Vec<String>> = HashMap::new();
        for r in &media_rows {
            let message_row_id: i64 = r.get("message_row_id");
            let file_path: Option<String> = r.get("file_path");
            let media_name: Option<String> = r.get("media_name");
            let media_caption: Option<String> = r.get("media_caption");
            let blake3: Option<String> = r.get("blake3");
            let ref_id = blake3.and(file_path.clone());
            let inputs = &chats[key_by_rowid[&message_row_id].1].inputs;
            inputs.read("message_media", &message_row_id.to_string());
            // The registry row is declared by its id, as a diff names it;
            // one that did not resolve reaches the chat by path through
            // the render-side scan when it arrives.
            if ref_id.is_some() {
                if let Some(path) = file_path.as_deref() {
                    inputs.read("wa_media_files", &WaMediaFileRow::id_of(path));
                }
            }
            // No `ref_id` is a file the download did not find in
            // `Media/`: it renders as a placeholder, and the item's
            // problem says which attachment it is.
            if ref_id.is_none() {
                if let Some(p) = file_path.as_deref() {
                    unresolved
                        .entry(message_row_id)
                        .or_default()
                        .push(p.to_string());
                }
            }
            media_by_msg
                .entry(message_row_id)
                .or_default()
                .push(NormalizedAttachment {
                    href: None,
                    file_name: media_name.or_else(|| {
                        file_path
                            .as_deref()
                            .and_then(|p| p.rsplit('/').next())
                            .map(str::to_string)
                    }),
                    mime_type: r.get("mime_type"),
                    byte_len: r.get("file_size"),
                    source_url: file_path.clone().or_else(|| media_caption.clone()),
                    ref_id,
                    key: file_path.as_deref().map(FileKey::of::<WaMediaFileRow>),
                });
        }

        // 3) What a call's or a location's own table says of it.
        let mut details = self.load_details(pool, &message_ids).await?;

        // 4) Reactions: an add-on row keyed like a message, plus its emoji.
        let react_rows = sql!(
            "whatsapp_render.list_reactions_to_messages",
            "SELECT a._id, a.chat_row_id, a.key_id, a.from_me, a.sender_jid_row_id, \
                    a.parent_message_row_id, a.timestamp, r.reaction \
               FROM message_add_on a INDEXED BY message_add_on_by_parent \
               JOIN message_add_on_reaction r ON r.message_add_on_row_id = a._id \
              WHERE a.parent_message_row_id IN (SELECT value FROM json_each(?1)) \
              ORDER BY a.parent_message_row_id, a._id"
        )
        .query()
        .bind(&message_ids)
        .fetch_all(pool)
        .await
        .context("select a page's reactions")?;
        let mut reactions_by_parent: HashMap<i64, Vec<NormalizedReaction>> = HashMap::new();
        for r in &react_rows {
            let addon_row_id: i64 = r.get("_id");
            let parent_row_id: i64 = r.get("parent_message_row_id");
            // One in a chat no page shows is among `drops`.
            let Some(chat) = self.chat(r.get("chat_row_id")) else {
                continue;
            };
            let chat_jid = chat.jid.as_str();
            let inputs = &chats[key_by_rowid[&parent_row_id].1].inputs;
            inputs.read("message_add_on", &addon_row_id.to_string());
            inputs.read("message_add_on_reaction", &addon_row_id.to_string());
            let key_id: String = r.get("key_id");
            let from_me: i64 = r.get::<Option<i64>, _>("from_me").unwrap_or(0);
            let sender_jid_row_id: Option<i64> = r.get("sender_jid_row_id");
            if let Some(i) = sender_jid_row_id {
                inputs.read("jid", &i.to_string());
            }
            // The author's rule: the account's own reaction names nobody,
            // and a 1:1 chat leaves the sender empty, as it does on a
            // message, so the chat JID is who reacted (a group's maps to
            // no handle).
            let reactor: Option<String> = (from_me != 1).then(|| {
                sender_jid_row_id
                    .and_then(|i| self.jids.get(&i))
                    .map_or(chat_jid, String::as_str)
                    .to_string()
            });
            let emoji: Option<String> = r.get("reaction");
            let timestamp: Option<i64> = r.get("timestamp");
            let (reactor_display, reactor_kind) = match reactor.as_deref() {
                Some(j) => (names.label(j, inputs), AuthorKind::Named),
                None => ("Me".to_string(), AuthorKind::Account),
            };
            // A NULL `timestamp` column is "we don't know when", which is
            // a null `created_at` — not 1970.
            let id = ids::reaction(source_id, chat_jid, &key_id, from_me, timestamp);
            reactions_by_parent
                .entry(parent_row_id)
                .or_default()
                .push(NormalizedReaction {
                    count: 1,
                    reaction_uuid: id.uuid,
                    reactor_handle: reactor.as_deref().and_then(|j| names.handle(j)),
                    reactor_kind,
                    reactor_display,
                    source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
                    emoji: emoji.unwrap_or_else(|| "?".to_string()),
                    image: None,
                    date_ms: timestamp,
                });
        }

        // 5) Each message, with its media and reactions.
        for (r, key, idx) in &kept {
            let rowid: i64 = r.get("_id");
            let sender_jid_row_id: Option<i64> = r.get("sender_jid_row_id");
            if let Some(i) = sender_jid_row_id {
                chats[*idx].inputs.read("jid", &i.to_string());
            }
            let sender_jid = sender_jid_row_id.and_then(|i| self.jids.get(&i).cloned());
            let unread = is_unread(
                &rowid.to_string(),
                key.from_me != 0,
                Marks {
                    own: None,
                    conversation: chats[*idx].read_mark.as_ref(),
                },
                integer_order,
            );
            let detail = details.remove(&rowid);
            if let Some(d) = &detail {
                d.declare(rowid, &chats[*idx].inputs);
            }
            let mut item = build_item(
                source_id,
                key,
                sender_jid,
                r,
                names,
                &chats[*idx].inputs,
                &chats[*idx].display,
                detail.as_ref(),
                media_by_msg.remove(&rowid).unwrap_or_default(),
                reactions_by_parent.remove(&rowid).unwrap_or_default(),
                unread,
            );
            item.problems.extend(
                unresolved
                    .remove(&rowid)
                    .into_iter()
                    .flatten()
                    .map(|path| unresolved_media(&path)),
            );
            chats[*idx].items.push(item);
        }

        Ok(chats
            .into_iter()
            .filter(|c| !c.items.is_empty())
            .map(|c| c.finish(source_id))
            .collect())
    }

    /// A chat as a page starts it: its label, and the rows it has read so
    /// far, its own and its jid's.
    fn header(&self, row: &ChatRow) -> ChatHeader {
        let inputs = Inputs::default();
        inputs.read("chat", &row.rowid.to_string());
        inputs.read("jid", &row.jid_row_id.to_string());
        // Group chats use `subject`; 1:1 chats are named after whoever
        // the JID resolves to.
        let display = row
            .subject
            .clone()
            .unwrap_or_else(|| self.names.label(&row.jid, &inputs));
        let named_after = match row.subject {
            Some(_) => Vec::new(),
            None => vec![NamedPerson {
                shown: display.clone(),
                handle: self.names.handle(&row.jid),
            }],
        };
        ChatHeader {
            chat_jid: row.jid.clone(),
            display,
            named_after,
            read_mark: row
                .read_mark
                .map(|rowid| ReadMark::Through(rowid.to_string())),
            items: Vec::new(),
            inputs,
        }
    }

    /// Each call and location among `message_ids`, by the rowid of the
    /// message that shows it. A backup from a WhatsApp too old to have
    /// one of the tables has none.
    async fn load_details(
        &self,
        pool: &SqlitePool,
        message_ids: &str,
    ) -> Result<HashMap<i64, Detail>> {
        let mut out = HashMap::new();
        if self.has_calls {
            let rows = sql!(
                "whatsapp_render.list_calls_of_messages",
                "SELECT m.message_row_id, c._id AS call_id, \
                        coalesce(j.raw_string, j.user || '@' || j.server) AS peer_jid, \
                        c.jid_row_id, c.video_call, c.duration, c.group_jid_row_id \
                   FROM message_call_log m \
                   JOIN call_log c ON c._id = m.call_log_row_id \
                   LEFT JOIN jid j ON j._id = c.jid_row_id \
                  WHERE m.message_row_id IN (SELECT value FROM json_each(?1))"
            )
            .query()
            .bind(message_ids)
            .fetch_all(pool)
            .await
            .context("select a page's calls")?;
            for r in &rows {
                out.insert(
                    r.get::<i64, _>("message_row_id"),
                    Detail::Call(Call {
                        call_log_id: r.get("call_id"),
                        peer_jid: r.get("peer_jid"),
                        peer_jid_row_id: r.get("jid_row_id"),
                        video: r.get::<Option<i64>, _>("video_call").unwrap_or(0) != 0,
                        duration_s: r.get::<Option<i64>, _>("duration").unwrap_or(0),
                        // 0 where the call was not a group's.
                        in_group: r.get::<Option<i64>, _>("group_jid_row_id").unwrap_or(0) > 0,
                    }),
                );
            }
        }
        if self.has_locations {
            let rows = sql!(
                "whatsapp_render.list_locations_of_messages",
                "SELECT message_row_id, latitude, longitude, live_location_final_latitude, \
                        live_location_final_longitude, place_name, place_address, url \
                   FROM message_location \
                  WHERE message_row_id IN (SELECT value FROM json_each(?1))"
            )
            .query()
            .bind(message_ids)
            .fetch_all(pool)
            .await
            .context("select a page's locations")?;
            for r in &rows {
                out.insert(
                    r.get::<i64, _>("message_row_id"),
                    Detail::Location(Location {
                        latitude: r.get("latitude"),
                        longitude: r.get("longitude"),
                        final_latitude: r.get("live_location_final_latitude"),
                        final_longitude: r.get("live_location_final_longitude"),
                        place_name: r.get("place_name"),
                        place_address: r.get("place_address"),
                        url: r.get("url"),
                    }),
                );
            }
        }
        Ok(out)
    }
}

/// An attachment whose `file_path` matched no file the download found in
/// the backup's `Media/` tree: it renders as a placeholder.
fn unresolved_media(path: &str) -> Problem {
    Problem::explained(
        Reason::FetchFailed,
        Some("attachment".to_string()),
        &format!("{path} is not among the media files the backup holds"),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_item(
    source_id: &str,
    key: &MsgKey,
    sender_jid: Option<String>,
    r: &sqlx::sqlite::SqliteRow,
    names: &JidNames,
    inputs: &Inputs,
    chat_display: &str,
    detail: Option<&Detail>,
    attachments: Vec<NormalizedAttachment>,
    reactions: Vec<NormalizedReaction>,
    unread: bool,
) -> NormalizedChatItem {
    let timestamp: Option<i64> = r.get("timestamp");
    let message_type: Option<i64> = r.get("message_type");
    let text_data: Option<String> = r.get("text_data");

    let author_kind = if key.from_me == 1 {
        AuthorKind::Account
    } else {
        AuthorKind::Named
    };
    let author_display = if key.from_me == 1 {
        "Me".to_string()
    } else if let Some(j) = sender_jid.as_deref() {
        names.label(j, inputs)
    } else {
        // 1:1 incoming: the chat JID IS the sender, by definition.
        names.label(&key.chat_jid, inputs)
    };
    let author_handle = if key.from_me == 1 {
        None
    } else {
        names.handle(sender_jid.as_deref().unwrap_or(&key.chat_jid))
    };

    let peer_jid = match detail {
        Some(Detail::Call(call)) if !call.in_group => call.peer_jid.as_deref(),
        _ => None,
    };
    // A group is no one's handle.
    let peer = match peer_jid {
        Some(j) => blocks::person(&names.label(j, inputs), names.handle(j).as_ref()),
        None => blocks::person(chat_display, names.handle(&key.chat_jid).as_ref()),
    };
    let (text, mentions) = match text_data.filter(|t| !t.trim().is_empty()) {
        Some(t) => {
            let (text, mentions) = names.with_mentions(&t, inputs);
            (Some(text), mentions)
        }
        None => (None, Vec::new()),
    };
    let body = body_of(
        message_type.unwrap_or(0),
        text,
        !attachments.is_empty(),
        detail,
        Who {
            from_me: key.from_me == 1,
            author: blocks::person(&author_display, author_handle.as_ref()),
            peer,
        },
    );

    let id = ids::message(
        source_id,
        &key.chat_jid,
        &key.key_id,
        key.from_me,
        timestamp,
    );
    NormalizedChatItem {
        place: body.place,
        reply_to: None,
        message_uuid: id.uuid,
        author_handle,
        author_kind,
        author_display,
        // A NULL `timestamp` column is "we don't know when", which is a
        // null `created_at` — not 1970. See
        // `docs/dev/data_architecture_parse_and_render.md` §6.
        date_ms: timestamp,
        date_offset_secs: None,
        text: body.text,
        kind: body.kind,
        attachments,
        reactions,
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: None,
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
        is_aside: false,
        message_id_header: None,
        branch: Vec::new(),
        unread,
        read_with: None,
        replies: None,
        recipients: (key.from_me != 1)
            .then(Recipient::the_account)
            .into_iter()
            .collect(),
        mentions,
        problems: body.problem.into_iter().collect(),
    }
}

// WhatsApp for Android's `message.message_type` codes. WhatsApp publishes
// none of them. 0-3, 5, 7, 9 and 16 are from The Binary Hick, "New
// msgstore, Who Dis?" (2022), and 4 and 15 from Belkasoft, "Android
// WhatsApp Forensics. Part II". The rest, and 15 and 16 again, are from
// which side tables a real backup's rows of each type join: 13 and 20
// only `message_media`, 15 `message_revoked`, 16 `message_location`, 90
// `message_call_log` (every one), 99 `message_album`. A call or a place is
// drawn from its own table's row whatever its type.
const TEXT: i64 = 0;
const IMAGE: i64 = 1;
const AUDIO: i64 = 2;
const VIDEO: i64 = 3;
const CONTACT_CARD: i64 = 4;
const LOCATION: i64 = 5;
const DOCUMENT: i64 = 9;
const GIF: i64 = 13;
/// "This message was deleted": the row stays, its content gone.
const DELETED: i64 = 15;
const LIVE_LOCATION: i64 = 16;
const STICKER: i64 = 20;
const CALL: i64 = 90;
/// An album: a row that groups the media messages after it, with nothing
/// of its own to show.
const ALBUM: i64 = 99;
/// Types from here up are system events in older backups (a chat renamed,
/// a member added); one that carries text is drawn as a system line.
const FIRST_SYSTEM_EVENT: i64 = 50;

/// What a message is besides its `message` row, from its own table.
#[derive(Debug, Clone, PartialEq)]
pub enum Detail {
    Call(Call),
    Location(Location),
}

/// A call, from `call_log` through `message_call_log`.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    call_log_id: i64,
    /// Who was called, or who called, and their `jid` row.
    peer_jid: Option<String>,
    peer_jid_row_id: Option<i64>,
    video: bool,
    duration_s: i64,
    /// A group call, which names the chat rather than a person.
    in_group: bool,
}

/// A place sent, from `message_location`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Location {
    latitude: Option<f64>,
    longitude: Option<f64>,
    /// Where a live location was when its sharing ended.
    final_latitude: Option<f64>,
    final_longitude: Option<f64>,
    place_name: Option<String>,
    place_address: Option<String>,
    url: Option<String>,
}

impl Detail {
    fn declare(&self, message_rowid: i64, inputs: &Inputs) {
        match self {
            Detail::Call(call) => {
                inputs.read("message_call_log", &message_rowid.to_string());
                inputs.read("call_log", &call.call_log_id.to_string());
                if let Some(jid) = call.peer_jid_row_id {
                    inputs.read("jid", &jid.to_string());
                }
            }
            Detail::Location(_) => inputs.read("message_location", &message_rowid.to_string()),
        }
    }
}

/// Who a line about a message names: the account, the author, and the
/// other side of a call the account made.
struct Who {
    from_me: bool,
    author: Inline,
    peer: Inline,
}

/// How a message draws: its kind, what it says, and the problem
/// when render cannot show it.
#[derive(Debug, PartialEq)]
struct Body {
    kind: ItemKind,
    text: Vec<Block>,
    place: Option<SharedPlace>,
    problem: Option<Problem>,
}

impl Body {
    fn text(text: String) -> Self {
        Body {
            kind: ItemKind::Text,
            text: typed(&text),
            place: None,
            problem: None,
        }
    }

    fn system(line: Vec<Inline>) -> Self {
        Body {
            kind: ItemKind::System,
            text: vec![Block::Para(line)],
            place: None,
            problem: None,
        }
    }
}

/// A message with a `message_media` row is an attachment whatever its
/// type. Without one, each type draws as what it is; a type with nothing
/// to show is never an empty message.
fn body_of(
    message_type: i64,
    text: Option<Vec<Block>>,
    has_attachments: bool,
    detail: Option<&Detail>,
    who: Who,
) -> Body {
    let has_text = text.is_some();
    let as_is = |kind| Body {
        kind,
        text: text.unwrap_or_default(),
        place: None,
        problem: None,
    };
    if has_attachments {
        return as_is(ItemKind::Attachment);
    }
    // A call or a place is known by its own table's row, whatever its type.
    match detail {
        Some(Detail::Call(call)) => return Body::system(call_line(call, who)),
        Some(Detail::Location(at)) => return location_body(message_type == LIVE_LOCATION, at),
        None => {}
    }
    match message_type {
        TEXT => as_is(ItemKind::Text),
        SYSTEM_NOTICE => as_is(ItemKind::System),
        CALL if who.from_me => Body::system(vec![blocks::text("Call to "), who.peer]),
        CALL => Body::system(vec![blocks::text("Call from "), who.author]),
        ALBUM if who.from_me => Body::system(vec![blocks::text("You sent an album")]),
        ALBUM => Body::system(vec![who.author, blocks::text(" sent an album")]),
        DELETED if who.from_me => Body::system(vec![blocks::text("You deleted a message")]),
        DELETED => Body::system(vec![who.author, blocks::text(" deleted a message")]),
        IMAGE | AUDIO | VIDEO | CONTACT_CARD | DOCUMENT | GIF | STICKER | LOCATION
        | LIVE_LOCATION
            if !has_text =>
        {
            Body::text(format!("{}, not in this backup", media_label(message_type)))
        }
        mt if has_text && mt >= FIRST_SYSTEM_EVENT => as_is(ItemKind::System),
        _ if has_text => as_is(ItemKind::Text),
        mt => Body {
            problem: Some(Problem::explained(
                Reason::UncoveredType,
                Some("message_type".to_string()),
                &format!("message_type {mt} with no text, which render does not know how to draw"),
            )),
            ..Body::system(vec![blocks::text(format!(
                "A WhatsApp message of a kind Datalib cannot show yet (type {mt})"
            ))])
        },
    }
}

fn media_label(message_type: i64) -> &'static str {
    match message_type {
        IMAGE => "Photo",
        AUDIO => "Audio",
        VIDEO => "Video",
        CONTACT_CARD => "Contact card",
        DOCUMENT => "Document",
        GIF => "GIF",
        STICKER => "Sticker",
        LOCATION => "Location",
        LIVE_LOCATION => "Live location",
        _ => "Message",
    }
}

/// "Missed voice call from Riker", "Video call to Riker, 4:12". A call
/// with no duration was not picked up.
fn call_line(call: &Call, who: Who) -> Vec<Inline> {
    let (medium, cap) = if call.video {
        ("video", "Video")
    } else {
        ("voice", "Voice")
    };
    let length = (call.duration_s > 0).then(|| clock(call.duration_s));
    let (before, person, after) = match (who.from_me, length) {
        (false, None) => (format!("Missed {medium} call from "), who.author, None),
        (false, Some(l)) => (format!("{cap} call from "), who.author, Some(l)),
        (true, None) => (
            format!("{cap} call to "),
            who.peer,
            Some("not answered".to_string()),
        ),
        (true, Some(l)) => (format!("{cap} call to "), who.peer, Some(l)),
    };
    let after = after.map(|a| blocks::text(format!(", {a}")));
    [blocks::text(before), person]
        .into_iter()
        .chain(after)
        .collect()
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A place sent: its name and address, and where it is; a live
/// location where its sharing ended, where the backup has that. A link
/// the place came with is the message's text. A place the backup holds no
/// coordinates for is said in words, as WhatsApp shows it.
fn location_body(live: bool, at: &Location) -> Body {
    let named: Vec<&str> = [at.place_name.as_deref(), at.place_address.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let name = (!named.is_empty()).then(|| named.join(", "));
    let (lat, lon) = match (at.final_latitude, at.final_longitude) {
        (Some(lat), Some(lon)) if live => (Some(lat), Some(lon)),
        _ => (at.latitude, at.longitude),
    };
    let url = at.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let (Some(lat), Some(lon)) = (lat, lon) else {
        let what = if live { "Live location" } else { "Location" };
        let said: Vec<String> = [name, url.map(str::to_string)]
            .into_iter()
            .flatten()
            .collect();
        return Body::text(if said.is_empty() {
            what.to_string()
        } else {
            format!("{what}: {}", said.join(" "))
        });
    };
    Body {
        kind: ItemKind::Text,
        text: url.map(typed).unwrap_or_default(),
        place: Some(SharedPlace {
            name,
            lat,
            lon,
            live,
        }),
        problem: None,
    }
}

struct ChatHeader {
    chat_jid: String,
    display: String,
    named_after: Vec<NamedPerson>,
    read_mark: Option<ReadMark>,
    items: Vec<NormalizedChatItem>,
    inputs: Inputs,
}

impl ChatHeader {
    /// The chat as one document, keyed on the chat's own uuid, its items
    /// in time order.
    fn finish(self, source_id: &str) -> NormalizedChat {
        let chat_id = ids::chat(source_id, &self.chat_jid);
        let mut items = self.items;
        items.sort_by_key(|i| i.date_ms);
        let whole = NormalizedDoc {
            document_uuid: chat_id.uuid.clone(),
            source_ref: None,
            items,
            orphan_reactions: Vec::new(),
        };
        NormalizedChat {
            account_handles: Vec::new(),
            inputs: self.inputs.declared(),
            id: self.chat_jid,
            containers: Vec::new(),
            filed_under: Vec::new(),
            kind: None,
            chat_uuid: chat_id.uuid,
            display: self.display,
            named_after: self.named_after,
            author: None,
            external_id: Some(chat_id.natural_key),
            source_url: None,
            upstream_account: None,
            title: None,
            render_units: vec![whole],
        }
    }
}

/// `jid._id -> raw_string`. A few seed rows carry a NULL `raw_string`;
/// `user@server` is spelled for those so a row still has a key.
async fn load_jids(pool: &SqlitePool) -> Result<HashMap<i64, String>> {
    let rows = sql!(
        "whatsapp_render.list_jids",
        "SELECT _id, coalesce(raw_string, user || '@' || server) AS jid FROM jid"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select jid")?;
    Ok(rows
        .iter()
        .map(|r| (r.get::<i64, _>("_id"), r.get::<String, _>("jid")))
        .collect())
}

/// Who a JID is. A `…@lid` (linked id) is an opaque number;
/// `lid_display_name` may name it and `jid_map` may say which phone
/// number it stands for. Neither table is total — the measured backup
/// mapped 5 of 6 `@lid` chats and named none. The names a person sees
/// in WhatsApp come from `wa.db` (`wa_db_contacts`): the address-book
/// name, and the name someone gave themselves. So: address book, then
/// `lid_display_name`, then their own name, then the phone number
/// (`label_from_jid` makes it dialable), then the raw JID.
#[derive(Default)]
struct JidNames {
    display_name: HashMap<String, String>,
    phone_jid: HashMap<String, String>,
    /// `wa_contacts.display_name`, by jid: the phone's address book.
    book_name: HashMap<String, String>,
    /// `wa_contacts.wa_name`, by jid: the name the person set themselves.
    own_name: HashMap<String, String>,
    /// Every `wa_contacts` row for a jid, in `_id` order: what the
    /// provider's account of the person is built from.
    book: HashMap<String, Vec<serde_json::Value>>,
    /// Whether the store has `wa_db_contacts` to declare reads of.
    has_contacts: bool,
    /// `jid` string → its row id, so a name lookup can declare the
    /// `lid_display_name` and `jid_map` rows it consulted (both keyed by
    /// the linked id's `jid._id`), found or not.
    row_id: HashMap<String, i64>,
}

impl JidNames {
    async fn load(pool: &SqlitePool, jids: &HashMap<i64, String>) -> Result<Self> {
        let mut out = Self::default();
        for (rowid, jid) in jids {
            out.row_id.entry(jid.clone()).or_insert(*rowid);
        }
        // Older msgstore versions have neither LID table, and a backup may
        // come without wa.db: absent is "nothing to map", not a failed render.
        if table_exists(pool, "lid_display_name").await? {
            let rows = sql!(
                "whatsapp_render.list_lid_display_names",
                "SELECT lid_row_id, display_name FROM lid_display_name"
            )
            .query()
            .fetch_all(pool)
            .await
            .context("select lid_display_name")?;
            for r in &rows {
                let name: String = r.get("display_name");
                if let Some(lid) = jids.get(&r.get::<i64, _>("lid_row_id")) {
                    if !name.trim().is_empty() {
                        out.display_name.insert(lid.clone(), name);
                    }
                }
            }
        }
        if table_exists(pool, "wa_db_contacts").await? {
            out.has_contacts = true;
            let rows: Vec<(String, String)> = sql!(
                "whatsapp_render.list_wa_db_contacts",
                "SELECT jid, rows FROM wa_db_contacts"
            )
            .query_as()
            .fetch_all(pool)
            .await
            .context("select wa_db_contacts")?;
            for (jid, contact_rows) in rows {
                let contact_rows: Vec<serde_json::Value> =
                    serde_json::from_str(&contact_rows).unwrap_or_default();
                let first = |field: &str| {
                    contact_rows
                        .iter()
                        .filter_map(|r| r.get(field)?.as_str())
                        .map(str::trim)
                        .find(|n| !n.is_empty())
                        .map(String::from)
                };
                if let Some(n) = first("display_name") {
                    out.book_name.insert(jid.clone(), n);
                }
                if let Some(n) = first("wa_name") {
                    out.own_name.insert(jid.clone(), n);
                }
                out.book.insert(jid, contact_rows);
            }
        }
        if table_exists(pool, "jid_map").await? {
            let rows = sql!(
                "whatsapp_render.list_lid_to_jid_map",
                "SELECT lid_row_id, jid_row_id FROM jid_map"
            )
            .query()
            .fetch_all(pool)
            .await
            .context("select jid_map")?;
            for r in &rows {
                let lid = jids.get(&r.get::<i64, _>("lid_row_id"));
                let jid = jids.get(&r.get::<i64, _>("jid_row_id"));
                if let (Some(lid), Some(jid)) = (lid, jid) {
                    out.phone_jid.insert(lid.clone(), jid.clone());
                }
            }
        }
        Ok(out)
    }

    /// A linked id's handle is its phone number's, where `jid_map` knows
    /// it, else the linked id's own.
    fn handle(&self, jid: &str) -> Option<Handle> {
        Handle::whatsapp_jid(self.phone_jid.get(jid).map_or(jid, String::as_str))
            .or_else(|| Handle::whatsapp_lid(jid))
    }

    /// The person as the phone's address book has them: every name an
    /// entry gives, the name they gave themselves, their company and
    /// title, keyed by their number. `None` for a jid with no handle
    /// or no entry.
    fn contact(&self, jid: &str, source_id: &str) -> Option<NormalizedContact> {
        let handle = self.handle(jid)?;
        // Under the jid and, for a linked id, its number, as `label` reads.
        let phone = self.phone_jid.get(jid).map(String::as_str);
        let rows: Vec<&serde_json::Value> = [Some(jid), phone.filter(|p| *p != jid)]
            .into_iter()
            .flatten()
            .filter_map(|j| self.book.get(j))
            .flatten()
            .collect();
        if rows.is_empty() {
            return None;
        }
        let field = |row: &serde_json::Value, name: &str| {
            row.get(name)?
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(String::from)
        };
        let mut c = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
        let mut push_name = |name: Option<String>| {
            if let Some(name) = name {
                if !c.names.contains(&name) {
                    c.names.push(name);
                }
            }
        };
        for row in &rows {
            push_name(field(row, "display_name"));
        }
        for row in &rows {
            push_name(
                match (field(row, "given_name"), field(row, "family_name")) {
                    (Some(g), Some(f)) => Some(format!("{g} {f}")),
                    (g, f) => g.or(f),
                },
            );
        }
        for row in &rows {
            push_name(field(row, "wa_name"));
        }
        c.handles.push(ContactHandle::of(handle));
        c.org = rows.iter().find_map(|r| field(r, "company"));
        c.title = rows.iter().find_map(|r| field(r, "title"));
        Some(c)
    }

    /// Everyone the address book lists, one per handle: a linked id and
    /// the number it stands for, each with an entry, are one person with
    /// both entries' names. A group has no handle and no card.
    fn directory(&self, source_id: &str) -> Vec<NormalizedContact> {
        let mut jids: Vec<&String> = self.book.keys().collect();
        jids.sort();
        let mut out: Vec<NormalizedContact> = Vec::new();
        for c in jids.into_iter().filter_map(|j| self.contact(j, source_id)) {
            match out.iter_mut().find(|held| held.key == c.key) {
                None => out.push(c),
                Some(held) => {
                    for name in c.names {
                        if !held.names.contains(&name) {
                            held.names.push(name);
                        }
                    }
                    held.org = held.org.take().or(c.org);
                    held.title = held.title.take().or(c.title);
                }
            }
        }
        out
    }

    /// Typed text with each person it mentions as a chip, and who they are,
    /// each once. WhatsApp writes a mention as `@` and the digits of the
    /// person's jid, which the app draws as their name; digits no jid in
    /// the backup has are left as typed.
    fn with_mentions(&self, text: &str, inputs: &Inputs) -> (Vec<Block>, Vec<Handle>) {
        let mut line: Vec<Inline> = Vec::new();
        let mut mentioned: Vec<Handle> = Vec::new();
        let mut typed_from = 0;
        for (at, digits) in at_numbers(text) {
            let jid = ["s.whatsapp.net", "lid"]
                .into_iter()
                .map(|server| format!("{digits}@{server}"))
                .find_map(|jid| Some((*self.row_id.get(&jid)?, jid)));
            let Some((rowid, jid)) = jid else { continue };
            let Some(handle) = self.handle(&jid) else {
                continue;
            };
            inputs.read("jid", &rowid.to_string());
            line.extend(blocks::typed_runs(&text[typed_from..at]));
            let shown = format!("@{}", self.label(&jid, inputs));
            line.push(blocks::person(&shown, Some(&handle)));
            typed_from = at + 1 + digits.len();
            if !mentioned.contains(&handle) {
                mentioned.push(handle);
            }
        }
        if line.is_empty() {
            return (typed(text), mentioned);
        }
        line.extend(blocks::typed_runs(&text[typed_from..]));
        (vec![Block::Para(line)], mentioned)
    }

    fn label(&self, jid: &str, inputs: &Inputs) -> String {
        if let Some(rowid) = self.row_id.get(jid) {
            let rowid = rowid.to_string();
            inputs.read("lid_display_name", &rowid);
            inputs.read("jid_map", &rowid);
        }
        let phone = self.phone_jid.get(jid).map(String::as_str);
        let this_or_phone = [Some(jid), phone];
        if self.has_contacts {
            for j in this_or_phone.iter().flatten() {
                inputs.read("wa_db_contacts", j);
            }
        }
        let from = |names: &HashMap<String, String>| {
            this_or_phone
                .iter()
                .flatten()
                .find_map(|j| names.get(*j).cloned())
        };
        if let Some(name) = from(&self.book_name) {
            return name;
        }
        if let Some(name) = self.display_name.get(jid) {
            return name.clone();
        }
        if let Some(name) = from(&self.own_name) {
            return name;
        }
        let jid = match self.phone_jid.get(jid) {
            Some(phone) => {
                if let Some(rowid) = self.row_id.get(phone) {
                    inputs.read("jid", &rowid.to_string());
                }
                phone.as_str()
            }
            None => jid,
        };
        label_from_jid(jid)
    }
}

/// Each `@` that starts a word and is followed by a whole number, with
/// where it is and the number's digits.
fn at_numbers(text: &str) -> Vec<(usize, &str)> {
    text.match_indices('@')
        .filter(|(at, _)| !text[..*at].ends_with(char::is_alphanumeric))
        .filter_map(|(at, _)| {
            let rest = &text[at + 1..];
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let whole = end > 0 && !rest[end..].starts_with(char::is_alphanumeric);
            whole.then(|| (at, &rest[..end]))
        })
        .collect()
}

/// WhatsApp's own account, which sends its feature tips.
const WHATSAPP_ACCOUNT: &str = "0@s.whatsapp.net";

/// A person no name was found for: WhatsApp's own account by its name,
/// anyone else by their number, or for a linked id with none, its last
/// digits, which tell two strangers apart; the chip's tooltip has the
/// whole id.
fn label_from_jid(jid: &str) -> String {
    if jid == WHATSAPP_ACCOUNT {
        return "WhatsApp".to_string();
    }
    if let Some((user, server)) = jid.split_once('@') {
        let digits = !user.is_empty() && user.chars().all(|c| c.is_ascii_digit());
        if (server.starts_with("s.whatsapp.net") || server.starts_with("c.us")) && digits {
            return format!("+{user}");
        }
        if server == "lid" && digits {
            let tail = &user[user.len().saturating_sub(4)..];
            return format!("WhatsApp user …{tail}");
        }
    }
    jid.to_string()
}

#[cfg(test)]
mod jid_names_tests {
    use super::{blocks, typed, Handle, Inputs, JidNames};

    /// The address book's account of a person: every name its entries
    /// give, keyed by the number, reached through a linked id too; a jid
    /// with no entry, or no handle, has none.
    #[test]
    fn an_address_book_entry_is_the_providers_account_of_the_person() {
        let mut names = JidNames {
            has_contacts: true,
            ..JidNames::default()
        };
        let riker = "17015550101@s.whatsapp.net".to_string();
        names.phone_jid.insert("8@lid".into(), riker.clone());
        names.book.insert(
            riker.clone(),
            vec![
                serde_json::json!({"display_name": "William Riker", "given_name": "William",
                    "family_name": "Riker", "wa_name": "Number One", "company": "Starfleet",
                    "title": " First Officer "}),
                serde_json::json!({"display_name": "Will Riker (Starfleet)", "wa_name": "Number One"}),
            ],
        );
        names.book.insert(
            "bridge-crew@g.us".into(),
            vec![serde_json::json!({"display_name": "Bridge"})],
        );
        // A row under the linked id itself counts as well as the number's.
        names
            .book
            .insert("8@lid".into(), vec![serde_json::json!({"wa_name": "Bill"})]);
        let c = names.contact("8@lid", "wa").expect("through the linked id");
        assert_eq!(c.key, "tel:+17015550101");
        assert_eq!(
            c.names,
            [
                "William Riker",
                "Will Riker (Starfleet)",
                "Bill",
                "Number One"
            ],
            "every distinct name once, the address book's first, from both jids"
        );
        assert_eq!(c.handles.len(), 1);
        assert_eq!(c.handles[0].handle, Handle::tel("+17015550101"));
        assert_eq!(c.org.as_deref(), Some("Starfleet"));
        assert_eq!(c.title.as_deref(), Some("First Officer"));
        assert_eq!(names.contact(&riker, "wa").map(|c| c.key), Some(c.key));
        assert!(
            names.contact("17015550109@s.whatsapp.net", "wa").is_none(),
            "no entry"
        );
        assert!(
            names.contact("bridge-crew@g.us", "wa").is_none(),
            "no handle"
        );
        let listed: Vec<(String, usize)> = names
            .directory("wa")
            .into_iter()
            .map(|c| (c.key, c.names.len()))
            .collect();
        assert_eq!(
            listed,
            [("tel:+17015550101".to_string(), 4)],
            "the number and its linked id are one card with every name; the group has none"
        );
    }

    /// A mention was drawn as the digits WhatsApp stores, and who it named
    /// was not findable.
    #[test]
    fn a_mention_is_a_chip_for_whoever_the_backup_says_it_is() {
        let mut names = JidNames::default();
        let riker = "17015550101@s.whatsapp.net";
        names.row_id.insert(riker.into(), 2);
        names.row_id.insert("8@lid".into(), 8);
        names.row_id.insert("9@lid".into(), 9);
        names.phone_jid.insert("8@lid".into(), riker.into());
        names.own_name.insert(riker.into(), "Will Riker".into());
        let inputs = Inputs::default();
        let drawn = |text: &str| {
            let (text, mentioned) = names.with_mentions(text, &inputs);
            let mentioned: Vec<String> = mentioned.iter().map(|h| h.as_str().to_string()).collect();
            (blocks::draw(&text).trim_end().to_string(), mentioned)
        };
        let chip = "[@Will Riker](tel:+17015550101 \"@Will Riker (+17015550101)\")";
        let number = vec!["tel:+17015550101".to_string()];
        assert_eq!(
            drawn("@17015550101, report. @8!"),
            (format!("{chip}, report. {chip}!"), number),
            "by number or by linked id, one person"
        );
        assert_eq!(drawn("Ask @9").1, ["whatsapp:9"]);
        for plain in [
            "@17015550199 is nobody here",
            "riker@17015550101",
            "@17015550101st",
            "@ 17015550101",
            "17015550101",
        ] {
            let (text, mentioned) = names.with_mentions(plain, &inputs);
            assert_eq!((text, mentioned), (typed(plain), Vec::new()), "{plain}");
        }
    }

    /// Most people in a current backup are a linked id, not a phone JID;
    /// without the map their messages would carry no handle at all.
    #[test]
    fn a_linked_id_takes_its_phone_numbers_handle() {
        let mut names = JidNames::default();
        names.phone_jid.insert(
            "1@lid".to_string(),
            "17015550101@s.whatsapp.net".to_string(),
        );
        let phone = Handle::tel("+17015550101");
        assert_eq!(names.handle("1@lid"), phone);
        assert_eq!(names.handle("17015550101@s.whatsapp.net"), phone);
        assert_eq!(names.handle("3@lid"), Handle::whatsapp_lid("3@lid"));
        assert_eq!(names.handle("bridge-crew@g.us"), None);
    }

    /// The precedence: a learned name, else the phone number behind the
    /// linked id, else the linked id's last digits — and a mapping that is
    /// missing must not turn into a blank.
    #[test]
    fn name_then_mapped_phone_then_raw_jid() {
        let mut names = JidNames::default();
        names.phone_jid.insert(
            "1@lid".to_string(),
            "17015550102@s.whatsapp.net".to_string(),
        );
        names.phone_jid.insert(
            "2@lid".to_string(),
            "17015550101@s.whatsapp.net".to_string(),
        );
        names
            .display_name
            .insert("2@lid".to_string(), "Will Riker".to_string());
        let inputs = Inputs::default();
        assert_eq!(names.label("1@lid", &inputs), "+17015550102");
        assert_eq!(names.label("2@lid", &inputs), "Will Riker");
        assert_eq!(
            names.label("100000000000108@lid", &inputs),
            "WhatsApp user …0108",
            "a stranger's chat was titled by the raw id"
        );
        assert_eq!(
            names.label("17015550104@s.whatsapp.net", &inputs),
            "+17015550104"
        );
        assert_eq!(names.label("bridge-crew@g.us", &inputs), "bridge-crew@g.us");
    }

    /// WhatsApp's own account, which sends its feature tips, is
    /// `0@s.whatsapp.net`: called "WhatsApp", as the phone shows it, and
    /// not the number `+0`.
    #[test]
    fn whatsapps_own_account_is_called_whatsapp() {
        let names = JidNames::default();
        let inputs = Inputs::default();
        assert_eq!(names.label("0@s.whatsapp.net", &inputs), "WhatsApp");
    }

    /// `wa.db`'s names: the address book first — over a linked id's own
    /// `lid_display_name` too, since it is what the phone shows — then
    /// `lid_display_name`, then the name someone set themselves, each
    /// found through the linked id's phone number as well as the id.
    #[test]
    fn address_book_then_lid_name_then_own_name() {
        let mut names = JidNames {
            has_contacts: true,
            ..JidNames::default()
        };
        let phone = |n: u8| format!("170155501{n:02}@s.whatsapp.net");
        names.phone_jid.insert("7@lid".into(), phone(2));
        names.phone_jid.insert("9@lid".into(), phone(4));
        names
            .display_name
            .insert("9@lid".into(), "Worf, Son of Mogh".into());
        names.book_name.insert(phone(2), "Data".into());
        names.book_name.insert(phone(4), "Worf".into());
        names.own_name.insert(phone(3), "Geordi La Forge".into());
        names.own_name.insert(phone(2), "Commander Data".into());
        let inputs = Inputs::default();
        assert_eq!(names.label("7@lid", &inputs), "Data", "through the phone");
        assert_eq!(names.label("9@lid", &inputs), "Worf", "book over lid name");
        assert_eq!(names.label(&phone(3), &inputs), "Geordi La Forge");
        assert_eq!(names.label(&phone(5), &inputs), "+17015550105");
        let declared: Vec<String> = inputs
            .declared()
            .into_iter()
            .filter(|i| i.table == "wa_db_contacts")
            .map(|i| i.id)
            .collect();
        assert!(
            declared.contains(&phone(5)),
            "a jid with no contact is still declared, so one added later re-renders: {declared:?}"
        );
    }
}
