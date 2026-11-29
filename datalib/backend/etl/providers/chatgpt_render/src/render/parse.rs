//! Reads the doltlite
//! database written by [`datalib_etl_chatgpt::ingest`] (or, when no DB is present,
//! the legacy JSON tree under
//! `me.json` + `conversations.json` + `conversations/<id>.json`) and
//! flattens it into typed rows.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl_chat_common::BlobsAt;
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_etl_render::processor::Unparsed;
use serde_json::{Map, Value};
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use super::sentinels::clean_text;
use datalib_etl_chatgpt::ingest::db::{db_path_for, LoadedConversation, LoadedRaw};
use datalib_etl_chatgpt::ingest::image_asset_file_id;
use datalib_etl_chatgpt::ingest::schema_raw::ConversationAttachmentRow;
use datalib_sql::sql;

/// SQL projection that maps a ChatGPT `file_id` to its CAS blake3.
/// Render reads a batch of conversations' bytes through it.
pub(crate) const ATTACHMENTS_PROJECTION_SQL: &str = "
    SELECT file_id AS ref_id, blake3,
           NULL AS content_type, NULL AS upstream_name
      FROM chatgpt_attachments
     WHERE file_id IN ({placeholders}) AND blake3 IS NOT NULL";

#[derive(Debug, Clone)]
pub struct OAAccountRow {
    pub account_id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct OAConversationRow {
    pub account_id: Option<String>,
    pub conversation_id: String,
    pub title: Option<String>,
    pub create_time: Option<String>,
    pub update_time: Option<String>,
    pub current_node: Option<String>,
    pub default_model_slug: Option<String>,
    pub gizmo_id: Option<String>,
    pub gizmo_type: Option<String>,
    pub is_archived: Option<bool>,
    pub is_starred: Option<bool>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct OAMessageRow {
    pub conversation_id: String,
    pub message_id: String,
    pub parent_id: Option<String>,
    pub role: Option<String>,
    pub recipient: Option<String>,
    pub channel: Option<String>,
    pub content_type: Option<String>,
    pub text: String,
    pub status: Option<String>,
    pub end_turn: Option<bool>,
    pub weight: Option<f64>,
    pub model_slug: Option<String>,
    pub create_time: Option<String>,
    pub update_time: Option<String>,
    pub raw_json: Value,
    /// Surfaced attachments — both `metadata.attachments[]` entries and
    /// `image_asset_pointer` parts in `multimodal_text` content. The
    /// renderer emits one link per attachment.
    pub attachments: Vec<OAAttachmentRef>,
}

#[derive(Debug, Clone)]
pub struct OAAttachmentRef {
    pub file_id: String,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub is_image: bool,
}

#[derive(Debug, Clone)]
pub struct OAContentPartRow {
    pub message_id: String,
    pub part_index: usize,
    pub kind: String,
    pub language: Option<String>,
    pub text: Option<String>,
    pub raw_json: Value,
}

/// One conversation as it sits between download and render: the upstream
/// JSON payload (full, untouched — shredded on demand into
/// messages/parts) paired with the surfaced
/// `OAConversationRow` metadata.
#[derive(Debug, Clone)]
pub struct ChatGPTConversation {
    pub conv: OAConversationRow,
    pub upstream_payload: Value,
    /// Every raw row this conversation reads — its row, its attachment
    /// edges and the `me` row every page's account column comes from.
    pub inputs: Inputs,
}

/// Shredded form of one conversation. Built by [`shred`] only for
/// conversations that have actually changed (or are being rendered for
/// the first time).
#[derive(Debug, Clone)]
pub struct ShreddedConversation {
    pub conv: OAConversationRow,
    pub messages: Vec<OAMessageRow>,
    pub content_parts: Vec<OAContentPartRow>,
}

/// Result of the dolt_diff scan. Returned with the parsed conversations
/// so render can advance the cursor and log timing without a second
/// round-trip.
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    /// `Some(set)` → render only conversations whose id is in `set`:
    /// the ones the driver found stale through their declared inputs,
    /// plus the ones the diff named. `None` → render every
    /// conversation (first run, a non-doltlite db, or
    /// `dolt_diff_<table>` unavailable).
    pub render: Option<HashSet<String>>,
    /// Render unit keys the driver found stale whose conversation row is
    /// gone — declared with nothing so their pages go.
    pub gone: Vec<String>,
    /// The HEAD commit hash at scan time, ready to stamp into the
    /// render cursor on success. `None` if `dolt_log()` was
    /// unavailable; cursor stays unwritten.
    pub new_head: Option<String>,
    /// Wall-clock time spent in the union query. `None` on cold start.
    pub scan_elapsed: Option<Duration>,
}

#[derive(Clone, Default)]
pub struct ParsedChatGPTApi {
    pub accounts: Vec<OAAccountRow>,
    pub conversations: Vec<ChatGPTConversation>,
    /// Count of conversations `dolt_diff` reported as unchanged.
    pub docs_skipped: usize,
    /// Scan diagnostics propagated up to render so it can write the
    /// cursor + log elapsed_ms.
    pub scan: ScanResult,
    /// Conversations whose stored payload would not read, or would
    /// not build a conversation, dropped — reported by the processor
    /// rather than skipped in silence.
    pub unparsed: Vec<Unparsed>,
    /// Where render reads the conversations' attachment bytes, a batch
    /// at a time. `None` for the legacy JSON tree, which has none.
    pub blobs_at: Option<BlobsAt>,
    /// Every project or custom GPT a stored conversation was held in,
    /// whichever conversations this pass renders.
    pub gizmos: Vec<String>,
}

/// Each `gizmo_id` the conversations' payloads name, found by a seek past
/// the one before it in `conversations_by_gizmo`, which reads no payload.
const GIZMOS_SQL: datalib_sql::Sql = sql!(
    "chatgpt_render.list_gizmos",
    "WITH RECURSIVE g(id) AS (
        SELECT min(json_extract(payload, '$.gizmo_id'))
          FROM conversations INDEXED BY conversations_by_gizmo
        UNION ALL
        SELECT (SELECT min(json_extract(payload, '$.gizmo_id'))
                  FROM conversations INDEXED BY conversations_by_gizmo
                 WHERE json_extract(payload, '$.gizmo_id') > g.id)
          FROM g WHERE g.id IS NOT NULL)
     SELECT id FROM g WHERE id IS NOT NULL"
);

impl ParsedChatGPTApi {
    /// What the grid's Account column shows for one `me.id`: the email
    /// off the `me` row, else its name, else the id itself.
    pub fn account_label(&self, account_id: &str) -> Option<String> {
        let row = self.accounts.iter().find(|a| a.account_id == account_id);
        datalib_etl_chat_common::account_label(
            account_id,
            row.and_then(|a| a.email.as_deref()),
            row.and_then(|a| a.name.as_deref()),
        )
    }
}

fn epoch_to_iso(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => {
            let secs = n.as_f64()?;
            let micros = (secs * 1_000_000.0).round() as i64;
            let dt: DateTime<Utc> = DateTime::from_timestamp_micros(micros)?;
            Some(dt.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string())
        }
        _ => None,
    }
}

fn synthesize_text(content: Option<&Value>) -> String {
    let Some(content) = content.and_then(Value::as_object) else {
        return String::new();
    };
    let ct = content.get("content_type").and_then(Value::as_str);
    match ct {
        Some("text") => {
            let mut out: Vec<String> = Vec::new();
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for p in parts {
                    if let Some(s) = p.as_str() {
                        out.push(s.to_string());
                    } else if let Some(obj) = p.as_object() {
                        if let Some(t) = obj.get("text").and_then(Value::as_str) {
                            out.push(t.to_string());
                        }
                    }
                }
            }
            clean_text(&out.join("\n"))
        }
        Some("code") | Some("execution_output") => content
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Some("thoughts") => {
            let mut out: Vec<String> = Vec::new();
            if let Some(thoughts) = content.get("thoughts").and_then(Value::as_array) {
                for t in thoughts {
                    let Some(t) = t.as_object() else { continue };
                    if let Some(s) = t.get("summary") {
                        if !s.is_null() {
                            out.push(value_as_string_loose(s));
                        }
                    }
                    if let Some(b) = t.get("content") {
                        if !b.is_null() {
                            out.push(value_as_string_loose(b));
                        }
                    }
                }
            }
            clean_text(&out.join("\n\n"))
        }
        Some("reasoning_recap") => {
            clean_text(content.get("content").and_then(Value::as_str).unwrap_or(""))
        }
        Some("model_editable_context") => clean_text(
            content
                .get("model_set_context")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ),
        _ => String::new(),
    }
}

fn collect_attachments(m: &Map<String, Value>) -> Vec<OAAttachmentRef> {
    let mut out: Vec<OAAttachmentRef> = Vec::new();
    if let Some(arr) = m
        .get("metadata")
        .and_then(Value::as_object)
        .and_then(|md| md.get("attachments"))
        .and_then(Value::as_array)
    {
        for a in arr {
            let Some(id) = a.get("id").and_then(Value::as_str) else {
                continue;
            };
            let mime = a
                .get("mime_type")
                .or_else(|| a.get("mimeType"))
                .and_then(Value::as_str)
                .map(String::from);
            let is_image = mime.as_deref().is_some_and(|s| s.starts_with("image/"));
            out.push(OAAttachmentRef {
                file_id: id.to_string(),
                name: a.get("name").and_then(Value::as_str).map(String::from),
                mime_type: mime,
                is_image,
            });
        }
    }
    if let Some(parts) = m
        .get("content")
        .and_then(Value::as_object)
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for id in parts.iter().filter_map(image_asset_file_id) {
            if out.iter().any(|a| a.file_id == id) {
                continue;
            }
            out.push(OAAttachmentRef {
                file_id: id.to_string(),
                name: None,
                mime_type: None,
                is_image: true,
            });
        }
    }
    out
}

fn value_as_string_loose(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn content_parts(message_id: &str, content: Option<&Value>) -> Vec<OAContentPartRow> {
    let mut rows = Vec::new();
    let Some(content) = content.and_then(Value::as_object) else {
        return rows;
    };
    let ct = content.get("content_type").and_then(Value::as_str);
    match ct {
        Some("text") => {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for (i, p) in parts.iter().enumerate() {
                    if let Some(s) = p.as_str() {
                        let mut raw = Map::new();
                        raw.insert("content_type".into(), Value::from("text"));
                        raw.insert("value".into(), Value::from(s));
                        rows.push(OAContentPartRow {
                            message_id: message_id.into(),
                            part_index: i,
                            kind: "text".into(),
                            language: None,
                            text: Some(clean_text(s)),
                            raw_json: Value::Object(raw),
                        });
                    } else {
                        let txt = p
                            .as_object()
                            .and_then(|o| o.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let raw = if p.is_object() {
                            p.clone()
                        } else {
                            let mut m = Map::new();
                            m.insert("value".into(), p.clone());
                            Value::Object(m)
                        };
                        rows.push(OAContentPartRow {
                            message_id: message_id.into(),
                            part_index: i,
                            kind: "text".into(),
                            language: None,
                            text: Some(clean_text(&txt)),
                            raw_json: raw,
                        });
                    }
                }
            }
        }
        Some("code") => {
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: "code".into(),
                language: content
                    .get("language")
                    .and_then(Value::as_str)
                    .map(String::from),
                text: Some(
                    content
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
                raw_json: Value::Object(content.clone()),
            });
        }
        Some("execution_output") => {
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: "execution_output".into(),
                language: None,
                text: Some(
                    content
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
                raw_json: Value::Object(content.clone()),
            });
        }
        Some("thoughts") => {
            if let Some(ts) = content.get("thoughts").and_then(Value::as_array) {
                for (i, t) in ts.iter().enumerate() {
                    let Some(obj) = t.as_object() else { continue };
                    let mut bits: Vec<String> = Vec::new();
                    for k in ["summary", "content"] {
                        if let Some(v) = obj.get(k) {
                            if !v.is_null() {
                                let s = value_as_string_loose(v);
                                if !s.is_empty() {
                                    bits.push(s);
                                }
                            }
                        }
                    }
                    rows.push(OAContentPartRow {
                        message_id: message_id.into(),
                        part_index: i,
                        kind: "thoughts".into(),
                        language: None,
                        text: Some(clean_text(&bits.join("\n\n"))),
                        raw_json: t.clone(),
                    });
                }
            }
        }
        Some("reasoning_recap") => {
            let text = content.get("content").and_then(Value::as_str).unwrap_or("");
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: "reasoning_recap".into(),
                language: None,
                text: Some(clean_text(text)),
                raw_json: Value::Object(content.clone()),
            });
        }
        Some("multimodal_text") => {
            // Images and audio among the parts are attachments
            // (`collect_attachments`); the words beside them are here.
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for (i, p) in parts.iter().enumerate() {
                    let text = p.as_str().or_else(|| p.get("text").and_then(Value::as_str));
                    let Some(text) = text else { continue };
                    rows.push(OAContentPartRow {
                        message_id: message_id.into(),
                        part_index: i,
                        kind: "text".into(),
                        language: None,
                        text: Some(clean_text(text)),
                        raw_json: p.clone(),
                    });
                }
            }
        }
        Some("tether_quote") => {
            let quote = clean_text(content.get("text").and_then(Value::as_str).unwrap_or(""));
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: "tether_quote".into(),
                language: None,
                text: Some(quote.trim().to_string()),
                raw_json: Value::Object(content.clone()),
            });
        }
        Some("tether_browsing_display") => {
            let text = ["summary", "result"]
                .iter()
                .filter_map(|k| content.get(*k).and_then(Value::as_str))
                .map(clean_text)
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: "text".into(),
                language: None,
                text: Some(text),
                raw_json: Value::Object(content.clone()),
            });
        }
        Some("model_editable_context") => {
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: "model_editable_context".into(),
                language: None,
                text: Some(clean_text(
                    content
                        .get("model_set_context")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )),
                raw_json: Value::Object(content.clone()),
            });
        }
        other => {
            rows.push(OAContentPartRow {
                message_id: message_id.into(),
                part_index: 0,
                kind: other.unwrap_or("unknown").to_string(),
                language: None,
                text: None,
                raw_json: Value::Object(content.clone()),
            });
        }
    }
    rows
}

pub fn parse_api_dir(path: &Path, source_id: &str) -> Result<ParsedChatGPTApi> {
    parse(path, source_id, RawRange::cold())
}

pub fn parse(path: &Path, source_id: &str, range: RawRange<'_>) -> Result<ParsedChatGPTApi> {
    let db_path = db_path_for(path);
    if db_path.exists() {
        return parse_doltlite(&db_path, source_id, range);
    }
    if path.is_dir() {
        return parse_api_json_dir(path);
    }
    // No store and no legacy tree: this source has never been
    // downloaded. That is the normal state of every source in a
    // freshly scaffolded config, not an error — render nothing and
    // succeed. A store that exists but can't be read still fails
    // above. See docs/dev/step_protocol.md, "Rendering a source with
    // no data".
    Ok(ParsedChatGPTApi::default())
}

fn parse_doltlite(
    db_path: &Path,
    source_id: &str,
    range: RawRange<'_>,
) -> Result<ParsedChatGPTApi> {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(async move { parse_doltlite_async(db_path, source_id, range).await })
    })
}

async fn parse_doltlite_async(
    db_path: &Path,
    source_id: &str,
    range: RawRange<'_>,
) -> Result<ParsedChatGPTApi> {
    // Opened at the driver's commit, else HEAD. No commit means nothing
    // has been committed here to render: emptiness, not a reason to read
    // the working set.
    let Some(reader) = datalib_etl::doltlite_raw::open_reader(db_path, range.pin)
        .await
        .with_context(|| format!("open chatgpt doltlite for render {}", db_path.display()))?
    else {
        return Ok(ParsedChatGPTApi::default());
    };
    let reader_commit = reader.pin().commit().to_string();
    let parsed = parse_open(&reader, source_id, range).await;
    // Closed, not dropped: render opens this store again for the bytes.
    reader.close().await;
    let mut parsed = parsed?;
    parsed.blobs_at = Some(BlobsAt {
        db_path: db_path.to_path_buf(),
        commit: reader_commit,
    });
    Ok(parsed)
}

async fn parse_open(
    reader: &datalib_etl::doltlite_raw::Reader,
    source_id: &str,
    range: RawRange<'_>,
) -> Result<ParsedChatGPTApi> {
    let pool = reader.pool().clone();
    let pin = reader.pin().clone();

    // Load `me` + `conversations` payloads (filtered if Phase 1
    // narrowed the set).
    let (me_row_id, me) = load_me_payload(&pool).await?;
    let mut unparsed: Vec<Unparsed> = Vec::new();
    let all_convs = load_conversations(&pool, &mut unparsed).await?;
    let total_convs = all_convs.len();
    let scan = scan_diff(&pool, source_id, range, &pin, &all_convs).await?;

    let (filtered, docs_skipped): (Vec<LoadedConversation>, usize) = match &scan.render {
        None => (all_convs, 0usize),
        Some(changed) => {
            let kept: Vec<LoadedConversation> = all_convs
                .into_iter()
                .filter(|c| changed.contains(&c.id))
                .collect();
            let skipped = total_convs.saturating_sub(kept.len());
            (kept, skipped)
        }
    };

    let raw = LoadedRaw {
        me,
        conversations: filtered,
    };

    let mut parsed = parse_loaded(raw);
    parsed.gizmos = GIZMOS_SQL
        .query_scalar()
        .fetch_all(&pool)
        .await
        .context("list the projects and custom GPTs")?;
    parsed.docs_skipped = docs_skipped;
    parsed.scan = scan;
    parsed.unparsed.append(&mut unparsed);

    // Each conversation declares the attachment edges its payload names;
    // render reads their bytes a batch at a time.
    let refs_by_conv: Vec<Vec<String>> = parsed
        .conversations
        .iter()
        .map(|conv| collect_attachment_ref_ids(&conv.upstream_payload))
        .collect();
    for (conv, refs) in parsed.conversations.iter_mut().zip(&refs_by_conv) {
        // Every page's account column comes off the one `me` row.
        if let Some(me_id) = &me_row_id {
            conv.inputs.read("me", me_id);
        }
        for file_id in refs {
            conv.inputs.read(
                "chatgpt_attachments",
                &ConversationAttachmentRow::pk_recipe(&conv.conv.conversation_id, file_id),
            );
        }
    }
    Ok(parsed)
}

/// Walk one conversation's mapping to enumerate every attachment
/// `file_id` it references: the attachment edges it declares it read.
/// Same walk shape that `fetch_attachments_for` does at download time
/// (and that the legacy `collect_attachments` does inside `shred`),
/// just without name/mime: we only care about the ref ids here.
fn collect_attachment_ref_ids(payload: &Value) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let Some(mapping) = payload
        .as_object()
        .and_then(|o| o.get("mapping"))
        .and_then(Value::as_object)
    else {
        return out;
    };
    for node in mapping.values() {
        let Some(msg) = node.get("message").and_then(Value::as_object) else {
            continue;
        };
        if let Some(atts) = msg
            .get("metadata")
            .and_then(|m| m.get("attachments"))
            .and_then(Value::as_array)
        {
            for att in atts {
                if let Some(id) = att.get("id").and_then(Value::as_str) {
                    if seen.insert(id.to_string()) {
                        out.push(id.to_string());
                    }
                }
            }
        }
        if let Some(parts) = msg
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
        {
            for id in parts.iter().filter_map(image_asset_file_id) {
                if seen.insert(id.to_string()) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

/// The `me` row's primary key and payload, or neither.
async fn load_me_payload(pool: &SqlitePool) -> Result<(Option<String>, Option<Value>)> {
    let row = sql!(
        "chatgpt_render.read_me",
        "SELECT id, json(payload) AS payload FROM me ORDER BY id LIMIT 1"
    )
    .query()
    .fetch_optional(pool)
    .await
    .context("select me")?;
    let Some(row) = row else {
        return Ok((None, None));
    };
    let id: Option<String> = row.try_get("id").context("me id")?;
    let s: Option<String> = row.try_get("payload").context("me payload")?;
    Ok((id, s.and_then(|t| serde_json::from_str::<Value>(&t).ok())))
}

async fn load_conversations(
    pool: &SqlitePool,
    unparsed: &mut Vec<Unparsed>,
) -> Result<Vec<LoadedConversation>> {
    let rows = sql!(
        "chatgpt_render.load_conversations",
        "SELECT c.id, json(c.payload) AS payload, b.fetched_at_utc
           FROM conversations c
           LEFT JOIN conversations_bookkeeping b ON b.id = c.id
          WHERE c.payload IS NOT NULL
          ORDER BY c.id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select conversations")?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: String = r.try_get("id").unwrap_or_default();
        let payload_str = match r.try_get::<String, _>("payload") {
            Ok(s) => s,
            Err(e) => {
                unparsed.push(Unparsed::new("conversations", &id, &e.to_string()));
                continue;
            }
        };
        let Ok(payload) = serde_json::from_str::<Value>(&payload_str) else {
            unparsed.push(Unparsed::new("conversations", &id, &payload_str));
            continue;
        };
        let fetched_at_utc: Option<String> = r
            .try_get("fetched_at_utc")
            .context("conversations fetched_at_utc")?;
        out.push(LoadedConversation {
            id,
            payload,
            fetched_at_utc,
        });
    }
    Ok(out)
}

/// Phase 1: union over the per-table dolt_diff vtabs to project
/// touched conversation ids. A renamed account reaches every page
/// through the `me` row each one declared, so the scan needs no
/// `fanout_query`.
async fn scan_diff(
    pool: &SqlitePool,
    source_id: &str,
    range: RawRange<'_>,
    pin: &datalib_etl::pin::Pin,
    conversations: &[LoadedConversation],
) -> Result<ScanResult> {
    let scan = datalib_etl::doltlite_raw::scan_render_units(
        pool,
        range.cursor,
        pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            fanout_query: None,
            render_unit_query: "
                SELECT DISTINCT conversation_id FROM (
                    SELECT coalesce(to_id, from_id) AS conversation_id
                      FROM dolt_diff_conversations
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_conversation_id, from_conversation_id)
                      FROM dolt_diff_chatgpt_attachments
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                )
                WHERE conversation_id IS NOT NULL
            ",
        },
    )
    .await?;
    // The driver names render units by the minted page uuid; the load wants
    // the upstream id.
    let by_key: HashMap<String, &str> = conversations
        .iter()
        .map(|c| {
            (
                super::ids::conversation(source_id, &c.id).uuid,
                c.id.as_str(),
            )
        })
        .collect();
    let narrowed = range.narrow_by(scan.render.as_ref(), |key| {
        by_key.get(key).map(|id| id.to_string())
    });
    Ok(ScanResult {
        render: narrowed.render,
        gone: narrowed.gone,
        new_head: scan.new_head,
        scan_elapsed: scan.scan_elapsed,
    })
}

/// Build a [`ParsedChatGPTApi`] from a snapshot already loaded out of
/// the doltlite DB.
pub fn parse_loaded(raw: LoadedRaw) -> ParsedChatGPTApi {
    let mut out = ParsedChatGPTApi::default();
    let account_id = if let Some(me) = raw.me.as_ref() {
        let id_opt = me.get("id").and_then(Value::as_str).map(String::from);
        if let Some(id) = id_opt.clone() {
            out.accounts.push(OAAccountRow {
                account_id: id,
                email: me.get("email").and_then(Value::as_str).map(String::from),
                name: me.get("name").and_then(Value::as_str).map(String::from),
                raw_json: me.clone(),
            });
        }
        id_opt
    } else {
        None
    };
    for LoadedConversation { id, payload, .. } in raw.conversations {
        let Some(conv) = build_conv_row(&payload, None, &account_id) else {
            // Valid JSON that is not a conversation we can read: the
            // same loss as unreadable JSON, recorded the same way.
            out.unparsed
                .push(Unparsed::new("conversations", &id, &payload.to_string()));
            continue;
        };
        let inputs = Inputs::default();
        inputs.read("conversations", &id);
        out.conversations.push(ChatGPTConversation {
            conv,
            upstream_payload: payload,
            inputs,
        });
    }
    out
}

/// Legacy fallback: walk a `me.json` / `conversations.json` /
/// `conversations/<id>.json` tree. Kept for the in-crate TNG fixture
/// used by the render golden test, which we'd rather not regenerate as
/// a binary doltlite_db every time the source data changes.
pub fn parse_api_json_dir(api_dir: &Path) -> Result<ParsedChatGPTApi> {
    let mut out = ParsedChatGPTApi::default();

    let me_path = api_dir.join("me.json");
    let mut account_id: Option<String> = None;
    if me_path.exists() {
        let me: Value = serde_json::from_str(&fs::read_to_string(&me_path)?)
            .with_context(|| format!("parsing {}", me_path.display()))?;
        if let Some(id) = me.get("id").and_then(Value::as_str) {
            account_id = Some(id.to_string());
            out.accounts.push(OAAccountRow {
                account_id: id.to_string(),
                email: me.get("email").and_then(Value::as_str).map(String::from),
                name: me.get("name").and_then(Value::as_str).map(String::from),
                raw_json: me,
            });
        }
    }

    let listing_path = api_dir.join("conversations.json");
    let mut listing_by_id: HashMap<String, Value> = HashMap::new();
    if listing_path.exists() {
        let v: Value = serde_json::from_str(&fs::read_to_string(&listing_path)?)
            .with_context(|| format!("parsing {}", listing_path.display()))?;
        if let Value::Array(items) = v {
            for item in items {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    listing_by_id.insert(id.to_string(), item);
                }
            }
        }
    }

    let convs_dir = api_dir.join("conversations");
    if !convs_dir.is_dir() {
        return Ok(out);
    }
    let mut files: Vec<_> = fs::read_dir(&convs_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    for f in files {
        let Ok(body) = fs::read_to_string(&f) else {
            continue;
        };
        let Ok(d): Result<Value, _> = serde_json::from_str(&body) else {
            continue;
        };
        let Some(d_obj) = d.as_object() else { continue };
        let cid = d_obj
            .get("conversation_id")
            .and_then(Value::as_str)
            .or_else(|| d_obj.get("id").and_then(Value::as_str))
            .map(String::from)
            .unwrap_or_else(|| {
                f.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string()
            });
        let listing_row = listing_by_id.get(&cid).cloned();
        let Some(mut conv) = build_conv_row(&d, listing_row.as_ref(), &account_id) else {
            continue;
        };
        // The legacy reader keys off the file name when the JSON
        // didn't carry an `id`/`conversation_id` — preserve that shape.
        if conv.conversation_id.is_empty() {
            conv.conversation_id = cid;
        }
        out.conversations.push(ChatGPTConversation {
            conv,
            upstream_payload: d,
            inputs: Inputs::default(),
        });
    }
    // The tree holds every conversation, so its projects are theirs.
    let gizmos: std::collections::BTreeSet<String> = out
        .conversations
        .iter()
        .filter_map(|c| c.conv.gizmo_id.clone())
        .collect();
    out.gizmos = gizmos.into_iter().collect();

    Ok(out)
}

/// Build the `OAConversationRow` metadata for one upstream payload.
/// Returns `None` if `payload` isn't a JSON object. The conversation's
/// `mapping` (containing every message + content part) is *not* walked
/// here — that work is deferred to [`shred`] so unchanged conversations
/// never pay it.
pub fn build_conv_row(
    payload: &Value,
    listing_row: Option<&Value>,
    account_id: &Option<String>,
) -> Option<OAConversationRow> {
    let d_obj = payload.as_object()?;
    let cid = d_obj
        .get("conversation_id")
        .and_then(Value::as_str)
        .or_else(|| d_obj.get("id").and_then(Value::as_str))
        .map(String::from)
        .unwrap_or_default();

    let empty = Value::Object(Map::new());
    let listing = listing_row.unwrap_or(&empty);

    let create_time = epoch_to_iso(d_obj.get("create_time").unwrap_or(&Value::Null))
        .or_else(|| epoch_to_iso(listing.get("create_time").unwrap_or(&Value::Null)));
    let update_time = epoch_to_iso(d_obj.get("update_time").unwrap_or(&Value::Null))
        .or_else(|| epoch_to_iso(listing.get("update_time").unwrap_or(&Value::Null)));

    let title = d_obj
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| listing.get("title").and_then(Value::as_str))
        .map(String::from);

    let mut conv_raw = d_obj.clone();
    conv_raw.remove("mapping");

    Some(OAConversationRow {
        account_id: account_id.clone(),
        conversation_id: cid,
        title,
        create_time,
        update_time,
        current_node: d_obj
            .get("current_node")
            .and_then(Value::as_str)
            .map(String::from),
        default_model_slug: d_obj
            .get("default_model_slug")
            .and_then(Value::as_str)
            .map(String::from),
        gizmo_id: d_obj
            .get("gizmo_id")
            .and_then(Value::as_str)
            .map(String::from),
        gizmo_type: d_obj
            .get("gizmo_type")
            .and_then(Value::as_str)
            .map(String::from),
        is_archived: d_obj.get("is_archived").and_then(Value::as_bool),
        is_starred: d_obj.get("is_starred").and_then(Value::as_bool),
        raw_json: Value::Object(conv_raw),
    })
}

/// Walk a conversation's `mapping` and emit its messages and content
/// parts. Only called for conversations the renderer is actually going
/// to re-render — an unchanged conversation never reaches render, so
/// its mapping is never visited.
pub fn shred(c: &ChatGPTConversation) -> ShreddedConversation {
    let mut messages = Vec::new();
    let mut content_parts_out = Vec::new();
    let cid = c.conv.conversation_id.as_str();

    if let Some(mapping) = c
        .upstream_payload
        .as_object()
        .and_then(|o| o.get("mapping"))
        .and_then(Value::as_object)
    {
        for (node_id, node) in mapping {
            let Some(node_obj) = node.as_object() else {
                continue;
            };
            let Some(m) = node_obj.get("message").and_then(Value::as_object) else {
                continue;
            };
            let mid = m
                .get("id")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| node_id.clone());
            let content = m.get("content");
            let author = m.get("author").and_then(Value::as_object);
            let meta = m.get("metadata").and_then(Value::as_object);

            let content_type = content
                .and_then(Value::as_object)
                .and_then(|c| c.get("content_type"))
                .and_then(Value::as_str)
                .map(String::from);

            let text = synthesize_text(content);

            let mut msg_raw = m.clone();
            msg_raw.remove("content");

            let attachments = collect_attachments(m);

            messages.push(OAMessageRow {
                conversation_id: cid.to_string(),
                message_id: mid.clone(),
                parent_id: node_obj
                    .get("parent")
                    .and_then(Value::as_str)
                    .map(String::from),
                role: author
                    .and_then(|a| a.get("role"))
                    .and_then(Value::as_str)
                    .map(String::from),
                recipient: m.get("recipient").and_then(Value::as_str).map(String::from),
                channel: m.get("channel").and_then(Value::as_str).map(String::from),
                content_type,
                text,
                status: m.get("status").and_then(Value::as_str).map(String::from),
                end_turn: m.get("end_turn").and_then(Value::as_bool),
                weight: m.get("weight").and_then(Value::as_f64),
                model_slug: meta
                    .and_then(|x| x.get("model_slug"))
                    .and_then(Value::as_str)
                    .map(String::from),
                create_time: epoch_to_iso(m.get("create_time").unwrap_or(&Value::Null)),
                update_time: epoch_to_iso(m.get("update_time").unwrap_or(&Value::Null)),
                raw_json: Value::Object(msg_raw),
                attachments,
            });

            content_parts_out.extend(content_parts(&mid, content));
        }
    }

    ShreddedConversation {
        conv: c.conv.clone(),
        messages,
        content_parts: content_parts_out,
    }
}

#[cfg(test)]
mod no_data_tests {
    use super::*;

    /// A source that has never been downloaded renders as empty, not
    /// as a failure: that is the normal state of every source in a
    /// freshly scaffolded config. See docs/dev/step_protocol.md,
    /// "Rendering a source with no data".
    #[test]
    fn parse_missing_source_returns_empty_silently() {
        let parsed = parse(Path::new("/this/does/not/exist"), "src", RawRange::cold()).unwrap();
        assert!(parsed.conversations.is_empty());
        assert!(parsed.accounts.is_empty());
    }
}

#[cfg(test)]
mod content_tests {
    use super::*;
    use serde_json::json;

    fn texts(content: Value) -> Vec<(String, Option<String>)> {
        content_parts("m1", Some(&content))
            .into_iter()
            .map(|r| (r.kind, r.text))
            .collect()
    }

    /// The words sent beside an image were dropped with the image's
    /// content type, leaving only the picture on the page.
    #[test]
    fn the_words_beside_an_image_are_kept() {
        let got = texts(json!({
            "content_type": "multimodal_text",
            "parts": [
                {"content_type": "image_asset_pointer", "asset_pointer": "sediment://file_viewscreen"},
                "What is on the viewscreen?"
            ]
        }));
        assert_eq!(
            got,
            [("text".into(), Some("What is on the viewscreen?".into()))]
        );
    }

    /// A quote of an uploaded file rendered as an empty tool step.
    #[test]
    fn a_file_quote_keeps_its_text() {
        let got = texts(json!({
            "content_type": "tether_quote",
            "title": "Captain's Log.pdf",
            "text": "\u{e200}filecite\u{e202}turn0file0\u{e201}\n\nStardate 41153.7",
        }));
        assert_eq!(
            got,
            [("tether_quote".into(), Some("Stardate 41153.7".into()))]
        );
    }

    #[test]
    fn a_browsing_step_keeps_what_it_showed() {
        let got = texts(json!({
            "content_type": "tether_browsing_display",
            "result": "Memory Alpha: Risa",
            "summary": ""
        }));
        assert_eq!(got, [("text".into(), Some("Memory Alpha: Risa".into()))]);
    }

    #[test]
    fn an_unknown_content_type_has_no_text() {
        let got = texts(json!({"content_type": "holo_program", "program": 47}));
        assert_eq!(got, [("holo_program".into(), None)]);
    }
}
