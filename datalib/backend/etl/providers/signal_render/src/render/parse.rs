//! Parse the doltlite raw store into a small in-memory `ParsedSignal`
//! that the renderer can walk without re-querying.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_etl::read_marks;
use datalib_etl_chat_common::unread::{is_unread, Marks, ReadMark};
use datalib_etl_chat_common::BlobsAt;
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_etl_signal::ingest::schema_raw::chat_item_attachment_id_recipe;
use datalib_signal_backup::backup;
use datalib_sql::sql;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

/// SQL projection from Signal's `chat_item_attachments` edge to its
/// CAS blake3. Render reads a batch of render units' bytes through it.
pub(crate) const ATTACHMENTS_PROJECTION_SQL: &str = "
    SELECT ref_id, blake3,
           NULL AS content_type, NULL AS upstream_name
      FROM chat_item_attachments
     WHERE ref_id IN ({placeholders}) AND blake3 IS NOT NULL";

/// Result of the dolt_diff scan: the chats we need to re-render, the
/// current HEAD hash to stamp into the next cursor, and how long the
/// diff query took. All three travel together so `render` can write
/// the cursor + log the elapsed_ms without a second round-trip.
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    /// `Some(set)` → render only chats whose id is in `set`: the ones
    /// the driver found stale through their declared inputs, plus the
    /// ones the diff named. `None` → cold start, render every chat.
    pub render: Option<HashSet<String>>,
    /// Render unit keys the driver found stale whose `chats` row is gone —
    /// declared with nothing so their documents go.
    pub gone: Vec<String>,
    /// The HEAD commit hash at scan time, ready to stamp into the
    /// render cursor on success. `None` if we couldn't read HEAD —
    /// next run is another cold start.
    pub new_head: Option<String>,
    /// Wall-clock time spent in the `dolt_diff_<table>` union query.
    /// `None` on a cold start that didn't run the query (no cursor,
    /// nothing to diff against).
    pub scan_elapsed: Option<Duration>,
}

#[derive(Clone, Default)]
pub struct ParsedSignal {
    pub recipients: HashMap<String, ParsedRecipient>,
    /// Recipients whose stored frame names an ACI this build could not
    /// read, by recipient id, with what it looked like. The recipient is
    /// kept without it; the processor reports each.
    pub aci_unreadable: Vec<(String, String)>,
    /// Chat ids that `chat_items` rows name and `chats` does not hold,
    /// with how many messages each has. Read whole every run, cold or
    /// incremental, and rendered by neither; the processor reports each.
    pub orphan_chats: Vec<(String, i64)>,
    /// Chats indexed by `chat_id` for lookup from `DocRenderUnit`. The
    /// chats themselves carry no items — each item ends up in the
    /// matching render unit in `docs`.
    pub chats: HashMap<String, ParsedChat>,
    /// One render unit per chat that needs re-rendering: a chat survives
    /// Phase 1 when `dolt_diff_*` reported any row of it as
    /// added/modified/removed since the last render cursor, a read mark
    /// of one of its messages moved, or the driver found one of its
    /// declared inputs stale; it is then loaded whole in Phase 2.
    pub docs: Vec<DocRenderUnit>,
    /// Count of chats `dolt_diff` said were unchanged.
    pub docs_skipped: usize,
    /// Scan diagnostics propagated up to render so it can write the
    /// cursor + log elapsed_ms.
    pub scan: ScanResult,
    /// Every raw row each loaded chat reads, by `chat_id` — its `chats`
    /// row, its items and attachment edges from the load, its
    /// recipients as render looks them up.
    pub inputs: HashMap<String, Inputs>,
    /// Where render reads the render units' attachment bytes, a batch at a
    /// time. `None` when no store was read.
    pub blobs_at: Option<BlobsAt>,
}

#[derive(Debug, Clone)]
pub struct ParsedRecipient {
    pub id: String,
    /// `+<e164>` where the backup has the number; otherwise the ACI or
    /// PNI as bare hex, which does not say which. A handle comes from
    /// the number, else from [`ParsedRecipient::aci`].
    pub identifier: Option<String>,
    pub display_name: Option<String>,
    /// The account's id, as a UUID, read from the recipient frame
    /// itself; `None` for a group, the account, or a contact the backup
    /// knows by PNI alone.
    pub aci: Option<String>,
}

impl ParsedRecipient {
    /// The name the backup shows, else the number, else the account id
    /// as Signal spells it: `identifier` holds an ACI or PNI as bare hex,
    /// which reads as nothing.
    pub fn display(&self) -> String {
        self.display_name
            .clone()
            .or_else(|| self.identifier.clone().filter(|i| i.starts_with('+')))
            .or_else(|| self.aci.clone())
            .or_else(|| self.identifier.clone())
            .unwrap_or_else(|| format!("recipient_{}", self.id))
    }
}

#[derive(Debug, Clone)]
pub struct ParsedChat {
    pub id: String,
    pub recipient_id: String,
}

/// One chat's items, its one rendered document.
#[derive(Debug, Clone, Default)]
pub struct DocRenderUnit {
    pub chat_id: String,
    pub items: Vec<ParsedChatItem>,
}

#[derive(Debug, Clone)]
pub struct ParsedChatItem {
    /// `chat_items.id`, as read — the key the diff names and the
    /// attachment edges hang off.
    pub item_pk: String,
    pub author_id: String,
    pub date_sent: i64,
    pub text: Option<String>,
    /// True when ChatItem.directionalDetails was `outgoing`. Drives
    /// "me" attribution in the rendered markdown.
    pub outgoing: bool,
    /// A message someone else sent whose read mark says the account has
    /// not read it. Never set on an outgoing one.
    pub unread: bool,
    /// Attachments on this item, ordered by their position in the
    /// `StandardMessage.attachments` repeated field (matches the
    /// `slot` we stored at download time).
    pub attachments: Vec<ParsedAttachment>,
    /// The ACI of each person the text mentions, in the order of the
    /// `U+FFFC` placeholders that stand for them in `text`; `None` for
    /// one whose ACI this build could not read, so the rest keep their
    /// places.
    pub mentions: Vec<Option<String>>,
    /// The `date_sent` of the message this one quotes, where it quotes
    /// one: Signal's quote names its target by that stamp and the
    /// author's number in that backup.
    pub quotes_sent: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ParsedAttachment {
    /// Its `chat_item_attachments` row.
    pub row_id: String,
    /// The row's `ref_id`: the media name the bytes were stored under,
    /// which may be an older snapshot's when this one carried none.
    pub ref_id: String,
    pub content_type: Option<String>,
    pub file_name: Option<String>,
    pub is_image: bool,
}

pub fn parse_raw_dir(input: &Path) -> Result<ParsedSignal> {
    parse(input, "signal", RawRange::cold())
}

pub fn parse(input: &Path, source_id: &str, range: RawRange<'_>) -> Result<ParsedSignal> {
    let db_path = datalib_etl::doltlite_raw::db_path_for(input);
    if !db_path.is_file() {
        return Ok(ParsedSignal::default());
    }
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(async move { parse_async(&db_path, source_id, range).await })
    })
}

async fn parse_async(db_path: &Path, source_id: &str, range: RawRange<'_>) -> Result<ParsedSignal> {
    // Opened at the driver's commit, else HEAD. No commit means nothing
    // has been committed here to render: emptiness, not a reason to read
    // the working set.
    let Some(reader) = datalib_etl::doltlite_raw::open_reader(db_path, range.pin)
        .await
        .with_context(|| format!("open raw doltlite for render at {}", db_path.display()))?
    else {
        return Ok(ParsedSignal::default());
    };
    let commit = reader.pin().commit().to_string();
    let parsed = parse_open(&reader, source_id, range).await;
    // Closed, not dropped: render opens this store again for the bytes.
    reader.close().await;
    let mut parsed = parsed?;
    parsed.blobs_at = Some(BlobsAt {
        db_path: db_path.to_path_buf(),
        commit,
    });
    Ok(parsed)
}

async fn parse_open(
    reader: &datalib_etl::doltlite_raw::Reader,
    source_id: &str,
    range: RawRange<'_>,
) -> Result<ParsedSignal> {
    let pool = reader.pool().clone();
    let pin = reader.pin().clone();

    let (recipients, aci_unreadable) = load_recipients(&pool).await?;
    let chats = load_chats(&pool).await?;
    let orphan_chats = load_orphan_chats(&pool).await?;

    // ── Phase 1: which chats changed since the cursor? ────────────
    let scan = scan_diff(&pool, range, &pin, source_id, &chats).await?;

    // Decide the load set.
    let (to_load_chats, docs_skipped) = match &scan.render {
        None => {
            let ids = load_all_chat_ids(&pool).await?;
            // The incremental load below keeps only chats that exist, so
            // the cold one must too, or the two disagree on a message
            // whose chat is gone.
            let ids = ids
                .into_iter()
                .filter(|id| chats.contains_key(id))
                .collect();
            (ids, 0usize)
        }
        Some(changed) => {
            let total = chats.len();
            let to_load: HashSet<String> = changed
                .iter()
                .filter(|cid| chats.contains_key(*cid))
                .cloned()
                .collect();
            let skipped = total.saturating_sub(to_load.len());
            (to_load, skipped)
        }
    };

    // ── Phase 2: targeted load for to_load_chats ──────────────────
    let docs = if to_load_chats.is_empty() {
        Vec::new()
    } else {
        let marks = read_marks::load(&pool).await?;
        load_render_units(&pool, &to_load_chats, &marks).await?
    };

    let mut inputs: HashMap<String, Inputs> = HashMap::new();
    for render_unit in &docs {
        let read = inputs.entry(render_unit.chat_id.clone()).or_default();
        read.read("chats", &render_unit.chat_id);
        for item in &render_unit.items {
            read.read("chat_items", &item.item_pk);
            if !item.outgoing {
                read.read(read_marks::TABLE, &item.item_pk);
            }
            for att in &item.attachments {
                read.read("chat_item_attachments", &att.row_id);
            }
        }
    }

    Ok(ParsedSignal {
        recipients,
        aci_unreadable,
        orphan_chats,
        chats,
        docs,
        docs_skipped,
        scan,
        inputs,
        blobs_at: None,
    })
}

/// Every recipient, and those whose ACI would not read.
type Recipients = (HashMap<String, ParsedRecipient>, Vec<(String, String)>);

async fn load_recipients(pool: &sqlx::SqlitePool) -> Result<Recipients> {
    let mut recipients: HashMap<String, ParsedRecipient> = HashMap::new();
    let mut unreadable: Vec<(String, String)> = Vec::new();
    let rrows = sql!(
        "signal_render.list_recipients",
        "SELECT id, identifier, display_name, json(payload) AS payload FROM recipients"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read recipients")?;
    for r in &rrows {
        let id: String = r.try_get("id")?;
        let identifier: Option<String> = r.try_get("identifier")?;
        let display_name: Option<String> = r.try_get("display_name")?;
        let payload: String = r.try_get("payload")?;
        let aci = aci_of(&payload).unwrap_or_else(|sample| {
            unreadable.push((id.clone(), sample));
            None
        });
        recipients.insert(
            id.clone(),
            ParsedRecipient {
                id,
                identifier,
                display_name,
                aci,
            },
        );
    }
    unreadable.sort();
    Ok((recipients, unreadable))
}

/// The ACI in a stored recipient frame, as a dashed lowercase UUID;
/// `Ok(None)` for a frame that has none (a group, the account, a contact
/// known by PNI alone). The frame is the proto as JSON (`WirePayload`,
/// read back through `json(payload)`), and only the one path is read,
/// so a field the proto gains or loses elsewhere costs nothing.
/// `Err` holds what an unreadable frame or ACI looked like.
fn aci_of(payload: &str) -> Result<Option<String>, String> {
    let frame: serde_json::Value =
        serde_json::from_str(payload).map_err(|e| format!("not JSON: {e}"))?;
    let aci = match frame.pointer("/destination/Contact/aci") {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(aci) => aci,
    };
    let bytes: Option<Vec<u8>> = aci.as_array().and_then(|a| {
        a.iter()
            .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
            .collect()
    });
    match bytes.as_deref().map(uuid_of) {
        Some(Some(uuid)) => Ok(Some(uuid)),
        _ => Err(aci.to_string()),
    }
}

fn uuid_of(bytes: &[u8]) -> Option<String> {
    if bytes.len() != 16 {
        return None;
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    datalib_uuid_text::canonical(&hex)
}

async fn load_chats(pool: &sqlx::SqlitePool) -> Result<HashMap<String, ParsedChat>> {
    let crows = sql!(
        "signal_render.list_chats",
        "SELECT id, recipient_id FROM chats ORDER BY id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read chats")?;
    let mut chats: HashMap<String, ParsedChat> = HashMap::new();
    for r in &crows {
        let id: String = r.try_get("id")?;
        let recipient_id: String = r.try_get("recipient_id")?;
        chats.insert(
            id.clone(),
            ParsedChat {
                id: id.clone(),
                recipient_id,
            },
        );
    }
    Ok(chats)
}

async fn load_orphan_chats(pool: &sqlx::SqlitePool) -> Result<Vec<(String, i64)>> {
    // `named` finds each distinct `chat_id` with one seek of the index, as
    // SQLite's own DISTINCT would walk every entry: a run costs a seek per
    // chat, plus the messages of the chats that are gone.
    sql!(
        "signal_render.count_messages_of_missing_chats",
        "WITH RECURSIVE named(chat_id) AS (
             SELECT min(chat_id) FROM chat_items INDEXED BY chat_items_by_chat
             UNION ALL
             SELECT (SELECT min(chat_id) FROM chat_items INDEXED BY chat_items_by_chat
                      WHERE chat_id > named.chat_id)
               FROM named WHERE named.chat_id IS NOT NULL
         )
         SELECT n.chat_id,
                (SELECT COUNT(*) FROM chat_items INDEXED BY chat_items_by_chat
                  WHERE chat_id = n.chat_id)
           FROM named n
          WHERE n.chat_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM chats c WHERE c.id = n.chat_id)
          ORDER BY n.chat_id"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .context("find messages whose chat is gone")
}

async fn load_all_chat_ids(pool: &sqlx::SqlitePool) -> Result<HashSet<String>> {
    let rows = sql!(
        "signal_render.list_chat_ids_with_messages",
        "SELECT DISTINCT chat_id FROM chat_items"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("load all chat_ids")?;
    let mut out: HashSet<String> = HashSet::with_capacity(rows.len());
    for r in &rows {
        out.insert(r.try_get::<String, _>("chat_id")?);
    }
    Ok(out)
}

async fn scan_diff(
    pool: &SqlitePool,
    range: RawRange<'_>,
    pin: &datalib_etl::pin::Pin,
    source_id: &str,
    chats: &HashMap<String, ParsedChat>,
) -> Result<ScanResult> {
    let scan = datalib_etl::doltlite_raw::scan_render_units(
        pool,
        range.cursor,
        pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            // A recipient change reaches a chat through the inputs it
            // declared; nothing fans out.
            fanout_query: None,
            render_unit_query: "
                SELECT DISTINCT chat_id FROM (
                    SELECT coalesce(to_id, from_id) AS chat_id
                      FROM dolt_diff_chats
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_chat_id, from_chat_id)
                      FROM dolt_diff_chat_items
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    -- Attachment changes propagate to their owning chat by
                    -- joining the diff vtab back to the live `chat_items`
                    -- table (which is at HEAD, the same ref the
                    -- surrounding diff queries are projecting to).
                    SELECT chat_items.chat_id
                      FROM dolt_diff_chat_item_attachments ca
                      JOIN chat_items
                        ON chat_items.id = coalesce(ca.to_chat_item_id, ca.from_chat_item_id)
                     WHERE ca.from_ref = ?1 AND ca.to_ref = ?2
                       AND ca.diff_type != 'unchanged'
                )
                WHERE chat_id IS NOT NULL
            ",
        },
    )
    .await?;
    let mut forward = scan.render;
    if let (Some(forward), Some(from)) = (forward.as_mut(), range.cursor) {
        forward.extend(marked_since(pool, from, pin).await?);
    }
    // The driver names render units by the chat uuid; the load wants chat ids.
    let by_uuid: HashMap<String, &str> = chats
        .keys()
        .map(|id| (super::ids::chat(source_id, id).uuid, id.as_str()))
        .collect();
    let narrowed = range.narrow_by(forward.as_ref(), |key| {
        by_uuid.get(key).map(|id| id.to_string())
    });
    Ok(ScanResult {
        render: narrowed.render,
        gone: narrowed.gone,
        new_head: scan.new_head,
        scan_elapsed: scan.scan_elapsed,
    })
}

/// The chats holding a message whose read mark moved since `from`. A
/// message that went took its mark with it, and the `chat_items` diff
/// already names its chat.
async fn marked_since(
    pool: &SqlitePool,
    from: &str,
    pin: &datalib_etl::pin::Pin,
) -> Result<Vec<String>> {
    let moved = read_marks::moved(pool, from, pin.commit()).await?;
    if moved.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<&str> = moved.iter().map(|m| m.id.as_str()).collect();
    sql!(
        "signal_render.list_chats_of_messages",
        "SELECT DISTINCT chat_id FROM chat_items WHERE id IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(serde_json::to_string(&ids)?)
    .fetch_all(pool)
    .await
    .context("the chats of the moved read marks")
}

async fn load_render_units(
    pool: &sqlx::SqlitePool,
    chat_ids: &HashSet<String>,
    marks: &BTreeMap<String, ReadMark>,
) -> Result<Vec<DocRenderUnit>> {
    if chat_ids.is_empty() {
        return Ok(Vec::new());
    }
    let chat_ids_json = serde_json::to_string(chat_ids)?;
    let irows = sql!(
        "signal_render.list_messages_of_chats",
        "SELECT id, chat_id, author_id, date_sent, json(payload) AS payload
           FROM chat_items
          WHERE chat_id IN (SELECT value FROM json_each(?))
          ORDER BY chat_id, date_sent"
    )
    .query()
    .bind(&chat_ids_json)
    .fetch_all(pool)
    .await
    .context("read chat_items")?;
    let edges: HashMap<String, String> = sql!(
        "signal_render.list_attachments_of_chats",
        "SELECT a.id, a.ref_id
           FROM chat_item_attachments a
           JOIN chat_items i ON i.id = a.chat_item_id
          WHERE i.chat_id IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(&chat_ids_json)
    .fetch_all(pool)
    .await
    .context("read chat_item_attachments")?
    .into_iter()
    .collect();

    let mut render_unit_idx: HashMap<String, usize> = HashMap::new();
    let mut docs: Vec<DocRenderUnit> = Vec::new();
    for r in &irows {
        let chat_id: String = r.try_get("chat_id")?;
        let author_id: String = r.try_get("author_id")?;
        let date_sent: i64 = r.try_get("date_sent")?;
        let payload: String = r.try_get("payload")?;
        let idx = *render_unit_idx.entry(chat_id.clone()).or_insert_with(|| {
            docs.push(DocRenderUnit {
                chat_id: chat_id.clone(),
                items: Vec::new(),
            });
            docs.len() - 1
        });
        let item_pk: String = r.try_get("id")?;
        let Decoded {
            text,
            outgoing,
            attachments,
            mentions,
            quotes_sent,
        } = decode_chat_item(&payload);
        let unread = is_unread(
            &item_pk,
            outgoing,
            Marks {
                own: marks.get(&item_pk),
                conversation: None,
            },
            |_, _| None,
        );
        // Each slot by the edge download wrote for it, which holds the
        // bytes an older snapshot stored when this one has none.
        let attachments = attachments
            .into_iter()
            .enumerate()
            .filter_map(|(slot, meta)| {
                let row_id = chat_item_attachment_id_recipe(&item_pk, slot);
                let ref_id = edges.get(&row_id)?.clone();
                Some(ParsedAttachment {
                    row_id,
                    ref_id,
                    content_type: meta.content_type,
                    file_name: meta.file_name,
                    is_image: meta.is_image,
                })
            })
            .collect();
        docs[idx].items.push(ParsedChatItem {
            item_pk,
            author_id,
            date_sent,
            text,
            outgoing,
            unread,
            attachments,
            mentions,
            quotes_sent,
        });
    }
    Ok(docs)
}

/// What render takes from one stored chat item.
#[derive(Debug, Default)]
struct Decoded {
    text: Option<String>,
    outgoing: bool,
    /// One per `StandardMessage.attachments` slot, in order.
    attachments: Vec<AttachmentMeta>,
    mentions: Vec<Option<String>>,
    quotes_sent: Option<i64>,
}

/// What a message's payload says about one attachment slot.
#[derive(Debug, Default)]
struct AttachmentMeta {
    content_type: Option<String>,
    file_name: Option<String>,
    is_image: bool,
}

/// Parse a `chat_items.payload` JSON string (a `Frame::ChatItem`
/// serialized via serde). Returns empty defaults for non-StandardMessage
/// chat items so the renderer can skip them cleanly without panicking.
fn decode_chat_item(payload: &str) -> Decoded {
    let ci: backup::ChatItem = match serde_json::from_str(payload) {
        Ok(c) => c,
        Err(_) => return Decoded::default(),
    };
    use backup::chat_item::DirectionalDetails;
    let outgoing = matches!(
        ci.directional_details,
        Some(DirectionalDetails::Outgoing(_))
    );
    match ci.item {
        Some(backup::chat_item::Item::StandardMessage(sm)) => {
            let mentions = sm.text.as_ref().map(mentioned_acis).unwrap_or_default();
            let text = sm.text.and_then(|t| {
                if t.body.is_empty() {
                    None
                } else {
                    Some(t.body)
                }
            });
            let attachments = sm.attachments.iter().map(attachment_meta).collect();
            let quotes_sent = sm
                .quote
                .and_then(|q| q.target_sent_timestamp)
                .and_then(|t| i64::try_from(t).ok());
            Decoded {
                text,
                outgoing,
                attachments,
                mentions,
                quotes_sent,
            }
        }
        _ => Decoded {
            outgoing,
            ..Decoded::default()
        },
    }
}

/// The ACIs a message's text mentions, in the order they appear: each
/// is a `mentionAci` body range over the `U+FFFC` that stands for it.
fn mentioned_acis(text: &backup::Text) -> Vec<Option<String>> {
    use backup::body_range::AssociatedValue;
    let mut ranges: Vec<&backup::BodyRange> = text
        .body_ranges
        .iter()
        .filter(|r| matches!(r.associated_value, Some(AssociatedValue::MentionAci(_))))
        .collect();
    ranges.sort_by_key(|r| r.start);
    ranges
        .into_iter()
        .map(|r| match &r.associated_value {
            Some(AssociatedValue::MentionAci(bytes)) => uuid_of(bytes),
            _ => None,
        })
        .collect()
}

fn attachment_meta(att: &backup::MessageAttachment) -> AttachmentMeta {
    let Some(ptr) = att.pointer.as_ref() else {
        return AttachmentMeta::default();
    };
    let content_type = ptr.content_type.clone();
    AttachmentMeta {
        is_image: content_type
            .as_deref()
            .is_some_and(|ct| ct.starts_with("image/")),
        content_type,
        file_name: ptr.file_name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backup::chat_item::{DirectionalDetails, IncomingMessageDetails, OutgoingMessageDetails};

    fn stored(directional: DirectionalDetails) -> String {
        serde_json::to_string(&backup::ChatItem {
            directional_details: Some(directional),
            item: Some(backup::chat_item::Item::StandardMessage(
                backup::StandardMessage {
                    text: Some(backup::Text {
                        body: "Hailing frequencies open, sir.".into(),
                        body_ranges: vec![],
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        })
        .unwrap()
    }

    /// The stored frame carries no `read`: the ingest keeps it as a read
    /// mark. A frame stored with its `read` still decodes, the `read`
    /// ignored.
    #[test]
    fn a_stored_frame_holds_no_read_flag_and_one_with_it_still_decodes() {
        let unread = stored(DirectionalDetails::Incoming(IncomingMessageDetails {
            read: false,
            ..Default::default()
        }));
        let frame: serde_json::Value = serde_json::from_str(&unread).unwrap();
        let details = &frame["directional_details"]["Incoming"];
        assert!(
            details.is_object() && details.get("read").is_none(),
            "{frame}"
        );
        assert!(!decode_chat_item(&unread).outgoing);

        let mut before = frame.clone();
        before["directional_details"]["Incoming"]["read"] = serde_json::json!(false);
        let decoded = decode_chat_item(&before.to_string());
        assert_eq!(
            decoded.text.as_deref(),
            Some("Hailing frequencies open, sir.")
        );
        let outgoing = decode_chat_item(&stored(DirectionalDetails::Outgoing(
            OutgoingMessageDetails::default(),
        )));
        assert!(outgoing.outgoing);
    }

    /// The mentions come in the order of their placeholders whatever the
    /// order of the ranges, a style range is none, and an ACI that is not
    /// one keeps its place as `None`.
    #[test]
    fn a_messages_mentions_are_its_mention_ranges_in_text_order() {
        use backup::body_range::AssociatedValue;
        let range = |start, value| backup::BodyRange {
            start,
            length: 1,
            associated_value: Some(value),
        };
        let aci = |last: u8| {
            let mut b = vec![0u8; 16];
            b[15] = last;
            b
        };
        let payload = serde_json::to_string(&backup::ChatItem {
            item: Some(backup::chat_item::Item::StandardMessage(
                backup::StandardMessage {
                    text: Some(backup::Text {
                        body: "\u{FFFC}, \u{FFFC} and \u{FFFC}".into(),
                        body_ranges: vec![
                            range(6, AssociatedValue::MentionAci(vec![1, 2, 3])),
                            range(0, AssociatedValue::Style(1)),
                            range(10, AssociatedValue::MentionAci(aci(0xb))),
                            range(0, AssociatedValue::MentionAci(aci(0xa))),
                        ],
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            decode_chat_item(&payload).mentions,
            [
                Some("00000000-0000-0000-0000-00000000000a".to_string()),
                None,
                Some("00000000-0000-0000-0000-00000000000b".to_string()),
            ]
        );
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;
    use datalib_etl::blob_cas::CasEdgeRow;
    use datalib_etl::bulk::SQLITE_MAX_VARIABLES;
    use datalib_etl::doltlite_raw::WirePayloadRow;
    use datalib_etl_signal::ingest::schema_raw::{
        ChatItemAttachmentRow, ChatItemRow, ChatRow, CHAT_ITEMS_BY_CHAT_INDEX_DDL,
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// More chats to render than SQLite binds in one statement (#1156):
    /// every chat still comes back as its own render unit.
    #[tokio::test]
    async fn loads_more_chats_than_sqlite_binds_in_one_statement() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        for ddl in [ChatItemRow::ddl(), ChatItemAttachmentRow::ddl()] {
            Sql::dynamic(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        let n = SQLITE_MAX_VARIABLES + 1;
        test_sql!("WITH RECURSIVE s(value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM s WHERE value < ?1)
             INSERT INTO chat_items (id, chat_id, author_id, date_sent, payload)
             SELECT 'i' || value, 'c' || value, 'worf', value, '{}' FROM s").query()
        .bind(n as i64)
        .execute(&pool)
        .await
        .unwrap();
        let chats: HashSet<String> = (1..=n).map(|i| format!("c{i}")).collect();

        let docs = load_render_units(&pool, &chats, &BTreeMap::new())
            .await
            .unwrap();

        assert_eq!(docs.len(), n);
        assert!(docs.iter().all(|d| d.items.len() == 1));
    }

    /// Messages whose `chats` row is gone are counted by chat id on every
    /// run, cold or incremental, rather than skipped with a log line.
    #[tokio::test]
    async fn messages_whose_chat_is_gone_are_counted_by_chat() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        for ddl in [
            ChatRow::ddl(),
            ChatItemRow::ddl(),
            CHAT_ITEMS_BY_CHAT_INDEX_DDL.to_string(),
        ] {
            Sql::dynamic(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        for q in [
            test_sql!("INSERT INTO chats (id, recipient_id, payload) VALUES ('enterprise', 'picard', '{}')"),
            test_sql!("INSERT INTO chat_items (id, chat_id, author_id, date_sent, payload) VALUES \
                ('i1', 'enterprise', 'worf', 1, '{}'), \
                ('i2', 'stargazer', 'worf', 2, '{}'), \
                ('i3', 'stargazer', 'worf', 3, '{}')"),
        ] {
            q.query().execute(&pool).await.unwrap();
        }
        assert_eq!(
            load_orphan_chats(&pool).await.unwrap(),
            [("stargazer".to_string(), 2)]
        );
    }

    /// Finding the messages whose chat is gone walked every message in the
    /// backup on every render, a run where nothing changed included. It
    /// costs a seek per chat, and the orphans' own messages.
    #[tokio::test(flavor = "multi_thread")]
    async fn finding_messages_whose_chat_is_gone_walks_chats_not_messages() {
        const MESSAGES: i64 = 2_000;
        // Counting covers only connections opened after it starts.
        datalib_sql_work::budget::start_counting();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        for ddl in [
            ChatRow::ddl(),
            ChatItemRow::ddl(),
            CHAT_ITEMS_BY_CHAT_INDEX_DDL.to_string(),
        ] {
            Sql::dynamic(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        test_sql!(
            "INSERT INTO chats (id, recipient_id, payload) VALUES \
            ('enterprise', 'picard', '{}'), ('defiant', 'sisko', '{}')"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        test_sql!("WITH RECURSIVE s(value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM s WHERE value < ?1)
             INSERT INTO chat_items (id, chat_id, author_id, date_sent, payload)
             SELECT chat || value, chat, 'worf', value, '{}'
               FROM s, (SELECT 'enterprise' AS chat UNION ALL SELECT 'defiant')").query()
        .bind(MESSAGES)
        .execute(&pool)
        .await
        .unwrap();
        test_sql!(
            "INSERT INTO chat_items (id, chat_id, author_id, date_sent, payload) VALUES \
            ('s1', 'stargazer', 'picard', 1, '{}'), ('s2', 'stargazer', 'picard', 2, '{}')"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();

        let (orphans, statements) = datalib_sql_work::Budget::rows_scanned(50)
            .check("the messages whose chat is gone", load_orphan_chats(&pool))
            .await;

        assert_eq!(orphans.unwrap(), [("stargazer".to_string(), 2)]);
        let counted = statements.get("signal_render.count_messages_of_missing_chats");
        assert_eq!(counted.map(|w| w.runs), Some(1), "{statements:?}");
    }
}

#[cfg(test)]
mod recipient_tests {
    use super::{aci_of, ParsedRecipient};
    use datalib_signal_backup::backup::{self, recipient::Destination};

    fn frame(destination: Option<Destination>) -> String {
        serde_json::to_string(&backup::Recipient { id: 7, destination }).unwrap()
    }

    /// Only the ACI's path is read: a frame written by an older proto,
    /// lacking a field this build's requires, or carrying one it does not
    /// know, still gives its ACI; an ACI that is not one says what it
    /// looked like instead of vanishing. Decoding the whole `Recipient`
    /// would drop every ACI once the proto gains a required field.
    #[test]
    fn the_aci_is_read_alone_and_a_bad_one_is_said() {
        let aci: Vec<u8> = (0..16).collect();
        let mut v: serde_json::Value =
            serde_json::from_str(&frame(Some(Destination::Contact(backup::Contact {
                aci: Some(aci),
                ..Default::default()
            }))))
            .unwrap();
        v["destination"]["Contact"]["field_added_upstream"] = serde_json::json!(true);
        v["destination"]["Contact"]
            .as_object_mut()
            .unwrap()
            .remove("blocked")
            .expect("the frame carries `blocked`");
        v.as_object_mut().unwrap().remove("id").expect("and `id`");
        assert_eq!(
            aci_of(&v.to_string()),
            Ok(Some("00010203-0405-0607-0809-0a0b0c0d0e0f".to_string()))
        );
        v["destination"]["Contact"]["aci"] = serde_json::json!([1, 2, 3]);
        assert_eq!(aci_of(&v.to_string()), Err("[1,2,3]".to_string()));
        v["destination"]["Contact"]["aci"] = serde_json::json!("not bytes");
        assert!(aci_of(&v.to_string()).is_err());
        assert!(aci_of("not json").is_err());
    }

    /// A recipient the backup knows by ACI and nothing else reads as the
    /// ACI Signal spells, not the bare hex the download stored.
    #[test]
    fn a_nameless_recipient_reads_as_its_number_else_its_aci() {
        let r = |identifier: &str, aci: Option<&str>| ParsedRecipient {
            id: "8".into(),
            identifier: Some(identifier.into()),
            display_name: None,
            aci: aci.map(String::from),
        };
        let dashed = "0195683a-d140-87f9-bdf6-234da6d6880f";
        assert_eq!(
            r("0195683ad14087f9bdf6234da6d6880f", Some(dashed)).display(),
            dashed
        );
        assert_eq!(r("+17015550101", Some(dashed)).display(), "+17015550101");
        assert_eq!(r("abcdef", None).display(), "abcdef");
    }

    /// The ACI is read from the frame the download stored whole, so a
    /// recipient with no number still names a person.
    #[test]
    fn the_aci_is_read_from_the_stored_frame() {
        let aci: Vec<u8> = (0..16).map(|i| 0x10 * i as u8 + i as u8).collect();
        let contact = |aci: Option<Vec<u8>>, pni: Option<Vec<u8>>| {
            frame(Some(Destination::Contact(backup::Contact {
                aci,
                pni,
                ..Default::default()
            })))
        };
        assert_eq!(
            aci_of(&contact(Some(aci.clone()), None)),
            Ok(Some("00112233-4455-6677-8899-aabbccddeeff".to_string()))
        );
        assert_eq!(
            aci_of(&contact(None, Some(aci.clone()))),
            Ok(None),
            "a PNI is no ACI"
        );
        assert!(
            aci_of(&contact(Some(vec![1, 2, 3]), None)).is_err(),
            "not a UUID, and said so"
        );
        assert_eq!(
            aci_of(&frame(Some(Destination::Self_(backup::Self_::default())))),
            Ok(None)
        );
        assert_eq!(aci_of(&frame(None)), Ok(None));
    }
}
