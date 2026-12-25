//! Render what the export holds: through the shared chat renderer, a
//! document per Google Chat space, Google Voice conversation and activity
//! feed (Gemini, YouTube, Maps photos: [`crate::feeds`]), and per My Maps
//! map and Play Books book ([`crate::pages`]); as documents of their own
//! shape, the Maps reviews, starred places and lists ([`crate::maps`]) and
//! what `export_records` holds ([`crate::exports`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::changed_chats;
use datalib_etl_chat_common::render::{ChatRenderer, RenderProfile, RenderUnits};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem, NormalizedDoc, Recipient, UpstreamRef,
};
use datalib_etl_chat_common::{render_batched, ChatBlobs};
use datalib_etl_render::blocks::{self, strong, text, Block};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{changed_rows, keys_reading, Inputs, RawRange, RenderUnit};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::problems::Problem;
use serde_json::Value;

use crate::exports::{self, Held};
use crate::feeds::{self, FileRow, Row};
use crate::maps::{self, MapsRows};
use crate::{chat, gemini, ids, maps_photos, pages, youtube};

use datalib_etl_google_takeout::ingest::google_voice::schema_raw::VoiceAttachmentRow;
use datalib_etl_google_takeout::ingest::{db_path_for, RawDb};
use datalib_schema::providers::Provider;
use datalib_sql::{sql_id, Sql};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 24;

fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::GoogleTakeout,
        source_label: "Google Chat".to_string(),
        chat_kind: crate::kinds::GOOGLE_CHAT,
        message_kind: crate::kinds::GOOGLE_CHAT_MESSAGE,
        reaction_kind: crate::kinds::GOOGLE_CHAT_REACTION,
        chat_entity_kind: ids::KIND_SPACE,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

fn voice_profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::GoogleTakeout,
        source_label: "Google Voice".to_string(),
        chat_kind: crate::kinds::GOOGLE_VOICE_CONVERSATION,
        message_kind: crate::kinds::GOOGLE_VOICE_MESSAGE,
        reaction_kind: crate::kinds::GOOGLE_VOICE_REACTION,
        chat_entity_kind: ids::KIND_VOICE_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// A Chat attachment edge's row id is the bundle key; its name is its
/// name less the message it is under.
const CHAT_BLOB_PROJECTION: &str = "SELECT id AS ref_id, blake3, \
            NULL AS content_type, \
            substr(name, length(owner_id) + 2) AS upstream_name \
     FROM chat_attachments \
     WHERE id IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL";

/// The Gemini attachment edge's row id is the bundle key; its name is
/// its name less the activity it is under.
const GEMINI_BLOB_PROJECTION: &str = "SELECT id AS ref_id, blake3, \
            NULL AS content_type, \
            substr(name, length(owner_id) + 2) AS upstream_name \
     FROM gemini_attachments \
     WHERE id IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL";

/// A Maps photo's media is its edge's; the photo's id is the bundle key.
const MAPS_PHOTO_BLOB_PROJECTION: &str = "SELECT owner_id AS ref_id, blake3, \
            NULL AS content_type, name AS upstream_name \
     FROM maps_photo_files INDEXED BY maps_photo_files_by_owner_id \
     WHERE owner_id IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL";

/// Every row one pass reads off the store. Attachment bytes are not
/// among them: render reads those a batch of chats at a time.
struct Loaded {
    messages: Vec<(String, Value)>,
    groups: Vec<(String, Value)>,
    users: Vec<(String, Value)>,
    voice_messages: Vec<(String, Value)>,
    gemini: Vec<Row>,
    watches: Vec<Row>,
    subscriptions: Vec<Row>,
    reviews: Vec<Row>,
    starred: Vec<Row>,
    photos: Vec<Row>,
    saved_lists: Vec<FileRow>,
    placemarks: Vec<FileRow>,
    book_entries: Vec<FileRow>,
    scan: datalib_etl::doltlite_raw::DiffScan,
    exports: Vec<FileRow>,
    keep_files: Vec<Held>,
    /// The rows of [`maps::TABLES`] and [`exports::TABLES`] that changed
    /// since the cursor; `None` when nothing can say.
    changed: Option<HashMap<String, HashSet<String>>>,
}

/// What one render pass did: the render units to declare and the commit read.
#[derive(Debug, Default)]
pub struct RenderOutcome {
    /// Every conversation this run looked at, named first with nothing
    /// and then, for the rendered ones, with what they read.
    pub render_units: RenderUnits,
    pub new_head: Option<String>,
    /// Every product a stored conversation or feed is in, once.
    pub products: Vec<DataNodeRow>,
}

/// What a product's own row is labelled with in the grid.
pub const SOURCE_LABEL: &str = "Google Takeout";

/// The render unit the products are emitted under, and every table a
/// conversation or a feed is read from.
pub const PRODUCTS_RENDER_UNIT: &str = "products";
pub const PRODUCTS_READ: &[&str] = &[
    "chat_messages",
    "voice_messages",
    "gemini_activity",
    "youtube_watch_history",
    "youtube_subscriptions",
    "maps_reviews",
    "maps_saved_places",
    "maps_photos",
    "maps_saved_lists",
    "my_maps_placemarks",
    "play_books_annotations",
    "export_records",
];

/// One of Google's products, as the export's folders are: a place a
/// person opens, emitted once ([`RenderOutcome::products`]).
pub fn product_node(source_id: &str, name: &str) -> DataNodeRow {
    let id = ids::product(source_id, name);
    DataNodeRow::new(id.uuid, source_id, crate::kinds::GOOGLE_PRODUCT)
        .named(Some(name.to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// Renders the store under `raw_dir`, its attachment bytes read a batch
/// of at most `blob_bytes` at a time.
pub fn render(
    raw_dir: &Path,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    range: RawRange<'_>,
    blob_bytes: u64,
) -> Result<RenderOutcome> {
    let db_path = db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(RenderOutcome::default());
    }
    // Pinned at open: the driver's pin when it made one, else HEAD. No
    // commit means nothing has been committed here to render, which is
    // emptiness rather than a reason to read the working set.
    let Some(db) = block_on(RawDb::open_reader(&db_path, range.pin))? else {
        return Ok(RenderOutcome::default());
    };
    let blob_step = datalib_etl::blob_cas::step_of_store(&db_path);
    let rendered = render_open(
        &db,
        source_id,
        &blob_step,
        progress,
        on_doc_complete,
        range,
        blob_bytes,
    );
    // Closed, not dropped: the next open of this store is a second
    // connection until this one is actually gone.
    block_on(db.close());
    rendered
}

#[allow(clippy::too_many_arguments)]
fn render_open(
    db: &RawDb,
    source_id: &str,
    blob_step: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    range: RawRange<'_>,
    blob_bytes: u64,
) -> Result<RenderOutcome> {
    let pin = db.pin().expect("a reader is pinned at open").clone();
    let (all_chats, maps_docs, export_docs, scan) = {
        let l = block_on(load(db, range, &pin))?;
        let mut all_chats = chat::build(source_id, &l.messages, &l.groups, &l.users);
        all_chats.extend(build_voice_chats(source_id, &l.voice_messages));
        all_chats.extend(gemini::build(source_id, &l.gemini));
        all_chats.extend(youtube::build_history(source_id, &l.watches));
        all_chats.extend(youtube::build_subscriptions(source_id, &l.subscriptions));
        all_chats.extend(maps_photos::build(source_id, &l.photos));
        all_chats.extend(pages::my_maps(source_id, &l.placemarks));
        all_chats.extend(pages::play_books(source_id, &l.book_entries));
        let maps_rows = MapsRows {
            reviews: &l.reviews,
            starred: &l.starred,
            list_entries: &l.saved_lists,
        };
        let render = range.narrow(l.scan.render.as_ref());
        // A list reads a review or a starred place by its Google id, so
        // which list a new one belongs in is known once the list is built.
        let wanted = |unit: &RenderUnit| match (&render, &l.changed) {
            (Some(keys), Some(changed)) => {
                keys.contains(&unit.key)
                    || !keys_reading(changed, [(unit.key.as_str(), unit.inputs.as_slice())])
                        .is_empty()
            }
            _ => true,
        };
        let maps_docs =
            (!maps_rows.is_empty()).then(|| maps::documents(source_id, maps_rows, &wanted));
        let held = exports::Files {
            step: blob_step,
            held: &l.keep_files,
        };
        let export_docs = exports::documents(source_id, &l.exports, held, &wanted);
        (all_chats, maps_docs, export_docs, l.scan)
    };
    let mut products: Vec<DataNodeRow> = all_chats
        .iter()
        .flat_map(|c| c.containers.iter().cloned())
        .chain(
            maps_docs
                .as_ref()
                .map(|_| product_node(source_id, maps::PRODUCT)),
        )
        .chain(
            export_docs
                .products
                .iter()
                .map(|product| product_node(source_id, product)),
        )
        .collect();
    products.sort_by(|a, b| a.uuid.cmp(&b.uuid));
    products.dedup_by(|a, b| a.uuid == b.uuid);
    let changed = changed_chats(all_chats, range, scan.render.as_ref());
    let mut outcome = RenderOutcome {
        render_units: changed.render_units,
        new_head: scan.new_head,
        products,
    };
    let (feed_chats, chats): (Vec<NormalizedChat>, Vec<NormalizedChat>) = changed
        .chats
        .into_iter()
        .partition(|c| feeds::is_feed(&c.id));
    let (voice_chats, chats): (Vec<NormalizedChat>, Vec<NormalizedChat>) =
        chats.into_iter().partition(|c| is_voice(&c.id));

    let blobs = ChatBlobs::new(db.pool(), Some(db.cas()), &blob_projection);
    let mut render_as = |profile: &RenderProfile, chats: &[NormalizedChat]| -> Result<()> {
        if chats.is_empty() {
            return Ok(());
        }
        let mut renderer = ChatRenderer::new(
            profile,
            source_id,
            blob_step,
            chats.iter().map(|c| c.render_units.len()).sum(),
            progress,
            &mut *on_doc_complete,
        );
        render_batched(&mut renderer, chats, &blobs, blob_bytes)?;
        outcome.render_units.extend(renderer.finish().render_units);
        Ok(())
    };
    render_as(&profile(), &chats)?;
    render_as(&voice_profile(), &voice_chats)?;
    for feed in feed_chats {
        render_as(&feeds::profile(&feed.id), std::slice::from_ref(&feed))?;
    }
    for (render_unit, document) in maps_docs.into_iter().flatten().chain(export_docs.rendered) {
        on_doc_complete(document)?;
        outcome.render_units.push(render_unit);
    }
    Ok(outcome)
}

/// The edge table a chat's attachments are named in.
fn blob_projection(chat: &NormalizedChat) -> &'static str {
    match chat.id.as_str() {
        feeds::GEMINI => GEMINI_BLOB_PROJECTION,
        feeds::MAPS => MAPS_PHOTO_BLOB_PROJECTION,
        id if is_voice(id) => VoiceAttachmentRow::BLOB_PROJECTION,
        _ => CHAT_BLOB_PROJECTION,
    }
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

async fn load(db: &RawDb, range: RawRange<'_>, pin: &datalib_etl::pin::Pin) -> Result<Loaded> {
    Ok(Loaded {
        messages: db.load_payloads_with_id("chat_messages").await?,
        // (dir name, group_info payload) — the directory name carries the
        // space id, which `group_info.json` itself does not.
        groups: db.load_payloads_with_id("chat_groups").await?,
        users: db.load_payloads_with_id("chat_users").await?,
        voice_messages: db.load_payloads_with_id("voice_messages").await?,
        gemini: load_rows(db, "gemini_activity", Dated::Yes).await?,
        watches: load_rows(db, "youtube_watch_history", Dated::Yes).await?,
        subscriptions: load_rows(db, "youtube_subscriptions", Dated::No).await?,
        reviews: load_rows(db, "maps_reviews", Dated::Yes).await?,
        starred: load_rows(db, "maps_saved_places", Dated::Yes).await?,
        photos: load_rows(db, "maps_photos", Dated::Yes).await?,
        saved_lists: load_file_rows(db, "maps_saved_lists", Dated::No).await?,
        placemarks: load_file_rows(db, "my_maps_placemarks", Dated::No).await?,
        book_entries: load_file_rows(db, "play_books_annotations", Dated::Yes).await?,
        scan: scan_diff(db.pool(), range.cursor, pin).await?,
        exports: load_file_rows(db, "export_records", Dated::Yes).await?,
        keep_files: exports::load_held(db).await?,
        changed: changed_rows(
            db.pool(),
            range,
            pin,
            &[maps::TABLES, exports::TABLES].concat(),
        )
        .await?,
    })
}

enum Dated {
    Yes,
    No,
}

async fn load_rows(db: &RawDb, table: &'static str, dated: Dated) -> Result<Vec<Row>> {
    let when = match dated {
        Dated::Yes => "occurred_at",
        Dated::No => "NULL",
    };
    // Audited: `table` is a literal at every call, `when` one of two.
    let sql = Sql::dynamic(
        sql_id!("google_takeout_render.list_rows"),
        format!("SELECT id, json(payload), {when} FROM {table} ORDER BY id"),
    );
    let rows: Vec<(String, Option<String>, Option<String>)> = sql
        .query_as()
        .fetch_all(db.pool())
        .await
        .with_context(|| format!("select {table}"))?;
    rows.into_iter()
        .map(|(id, payload, when)| {
            let payload = match payload {
                Some(p) => serde_json::from_str(&p).with_context(|| format!("{table} {id}"))?,
                None => Value::Null,
            };
            Ok(Row { id, payload, when })
        })
        .collect()
}

/// A table whose rows each name the export file they came from.
async fn load_file_rows(db: &RawDb, table: &'static str, dated: Dated) -> Result<Vec<FileRow>> {
    let when = match dated {
        Dated::Yes => "occurred_at",
        Dated::No => "NULL",
    };
    // Audited: `table` is a literal at every call, `when` one of two.
    let sql = Sql::dynamic(
        sql_id!("google_takeout_render.list_file_rows"),
        format!("SELECT id, json(payload), {when}, file FROM {table} ORDER BY id"),
    );
    let rows: Vec<(String, Option<String>, Option<String>, String)> = sql
        .query_as()
        .fetch_all(db.pool())
        .await
        .with_context(|| format!("select {table}"))?;
    rows.into_iter()
        .map(|(id, payload, when, file)| {
            let payload = match payload {
                Some(p) => serde_json::from_str(&p).with_context(|| format!("{table} {id}"))?,
                None => Value::Null,
            };
            Ok(FileRow {
                row: Row { id, payload, when },
                file,
            })
        })
        .collect()
}

fn is_voice(chat_id: &str) -> bool {
    chat_id.starts_with("voice:")
}

/// Which conversations a new or changed row maps to: a Google Chat
/// message names its space (the first segment of its id), a group's
/// members the spaces of the messages filed under it, a Google Voice
/// message or attachment its conversation, an activity row its feed.
/// Maps' reviews, starred places and lists and the export's records are
/// [`Loaded::changed`]'s.
/// Everything a rendered conversation read is declared, so this only has
/// to catch what the declarations cannot — rows that were not there to
/// declare.
async fn scan_diff(
    pool: &sqlx::SqlitePool,
    cursor: Option<&str>,
    pin: &datalib_etl::pin::Pin,
) -> Result<datalib_etl::doltlite_raw::DiffScan> {
    datalib_etl::doltlite_raw::scan_render_units(
        pool,
        cursor,
        pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            fanout_query: None,
            render_unit_query: "
                SELECT DISTINCT render_unit FROM (
                    SELECT CASE WHEN instr(m.id, '/') > 0
                                THEN substr(m.id, 1, instr(m.id, '/') - 1)
                                ELSE m.id END AS render_unit
                      FROM (SELECT coalesce(to_id, from_id) AS id
                              FROM dolt_diff_chat_messages
                             WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged') m
                    UNION
                    SELECT CASE WHEN instr(m.id, '/') > 0
                                THEN substr(m.id, 1, instr(m.id, '/') - 1)
                                ELSE m.id END
                      FROM dolt_diff_chat_groups g
                      JOIN chat_messages m INDEXED BY chat_messages_by_group ON m.group_id = coalesce(g.to_id, g.from_id)
                     WHERE g.from_ref = ?1 AND g.to_ref = ?2 AND g.diff_type != 'unchanged'
                    UNION
                    SELECT CASE WHEN instr(m.id, '/') > 0
                                THEN substr(m.id, 1, instr(m.id, '/') - 1)
                                ELSE m.id END
                      FROM dolt_diff_chat_attachments a
                      JOIN chat_messages m ON m.id = coalesce(a.to_owner_id, a.from_owner_id)
                     WHERE a.from_ref = ?1 AND a.to_ref = ?2 AND a.diff_type != 'unchanged'
                    UNION
                    SELECT CASE WHEN instr(m.id, '/') > 0
                                THEN substr(m.id, 1, instr(m.id, '/') - 1)
                                ELSE m.id END
                      FROM chat_messages m
                     WHERE EXISTS (SELECT 1 FROM dolt_diff_chat_users
                                    WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged')
                    UNION
                    SELECT 'voice:' || coalesce(to_conversation_key, from_conversation_key)
                      FROM dolt_diff_voice_messages
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'voice:' || m.conversation_key
                      FROM dolt_diff_voice_attachments d
                      JOIN voice_messages m ON m.id = coalesce(d.to_owner_id, d.from_owner_id)
                     WHERE d.from_ref = ?1 AND d.to_ref = ?2 AND d.diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:gemini' FROM dolt_diff_gemini_activity
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:gemini' FROM dolt_diff_gemini_attachments
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:youtube_history' FROM dolt_diff_youtube_watch_history
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:youtube_subscriptions' FROM dolt_diff_youtube_subscriptions
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:maps' FROM dolt_diff_maps_photos
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:maps' FROM dolt_diff_maps_photo_files
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:my_map:' || coalesce(to_file, from_file)
                      FROM dolt_diff_my_maps_placemarks
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT 'feed:play_book:' || coalesce(to_file, from_file)
                      FROM dolt_diff_play_books_annotations
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                )
                WHERE render_unit IS NOT NULL AND render_unit != '' AND render_unit != 'voice:'
            ",
        },
    )
    .await
}

// ── Google Voice ────────────────────────────────────────────────────

fn voice_chat_id(m: &Value) -> String {
    let key = m
        .get("conversation_key")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    format!("voice:{key}")
}

fn voice_attachment_refs(m: &Value) -> Vec<String> {
    let mut refs = Vec::new();
    if let Some(arr) = m.get("attachments").and_then(Value::as_array) {
        refs.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
    }
    if let Some(audio) = m.get("audio").and_then(Value::as_str) {
        refs.push(audio.to_string());
    }
    refs
}

/// One [`NormalizedChat`] per conversation (contact or participant set),
/// in one document. Conversations are keyed on the
/// phone number so name-labeled and number-labeled exports of the same
/// contact merge (see `google_voice::derive_channel`).
fn build_voice_chats(source_id: &str, messages: &[(String, Value)]) -> Vec<NormalizedChat> {
    let mut by_chat: BTreeMap<String, (Vec<&Value>, Inputs)> = BTreeMap::new();
    for (row_id, m) in messages {
        let (rows, inputs) = by_chat.entry(voice_chat_id(m)).or_default();
        inputs.read("voice_messages", row_id);
        for ref_name in voice_attachment_refs(m) {
            inputs.read(
                "voice_attachments",
                &VoiceAttachmentRow::pk_recipe(row_id, &ref_name),
            );
        }
        rows.push(m);
    }

    let mut chats = Vec::with_capacity(by_chat.len());
    for (chat_id, (msgs, inputs)) in by_chat {
        // Display: prefer a human contact name over a bare number.
        let display = msgs
            .iter()
            .filter_map(|m| m.get("conversation_display").and_then(Value::as_str))
            .find(|d| !d.is_empty() && !d.starts_with('+'))
            .or_else(|| {
                msgs.iter()
                    .filter_map(|m| m.get("conversation_display").and_then(Value::as_str))
                    .find(|d| !d.is_empty())
            })
            .unwrap_or(&chat_id)
            .to_string();
        let mut items: Vec<NormalizedChatItem> =
            msgs.iter().map(|m| voice_item(source_id, m)).collect();
        items.sort_by_key(|i| i.date_ms);

        let named_after = voice_named_after(&chat_id, &display, &msgs);
        let conversation = ids::voice_conversation(source_id, &chat_id);
        chats.push(NormalizedChat {
            named_after,
            account_handles: Vec::new(),
            inputs: inputs.declared(),
            id: chat_id.clone(),
            containers: vec![product_node(source_id, "Google Voice")],
            filed_under: Vec::new(),
            kind: None,
            chat_uuid: conversation.uuid.clone(),
            display,
            author: None,
            external_id: Some(conversation.natural_key),
            source_url: None,
            upstream_account: None,
            title: None,
            render_units: vec![NormalizedDoc {
                orphan_reactions: Vec::new(),
                document_uuid: conversation.uuid,
                source_ref: None,
                items,
            }],
        });
    }
    chats
}

fn voice_item(source_id: &str, m: &Value) -> NormalizedChatItem {
    let kind = m.get("kind").and_then(Value::as_str).unwrap_or("text");
    let mut problems = Vec::new();
    let date_ms = voice_date_ms(m, &mut problems);
    let id = ids::voice_message(
        source_id,
        m.get("id").and_then(Value::as_str).unwrap_or(""),
        date_ms,
    );
    let message_uuid = id.uuid.clone();
    let source_ref = Some(UpstreamRef::new(id.entity_kind, id.natural_key));

    let attachments: Vec<NormalizedAttachment> = voice_attachment_refs(m)
        .into_iter()
        .map(|ref_name| NormalizedAttachment {
            mime_type: mime_of(&ref_name),
            file_name: Some(ref_name.clone()),
            href: None,
            byte_len: None,
            source_url: None,
            key: Some(datalib_etl_chat_common::FileKey::of::<VoiceAttachmentRow>(
                &ref_name,
            )),
            ref_id: Some(ref_name),
        })
        .collect();

    match kind {
        "text" => {
            let is_me = m.get("is_me").and_then(Value::as_bool).unwrap_or(false);
            let sender = m.get("sender");
            let (author_display, author_kind) = if is_me {
                ("Me".to_string(), AuthorKind::Account)
            } else {
                shown(sender)
            };
            let author_handle = sender
                .and_then(|s| s.get("tel").and_then(Value::as_str))
                .filter(|_| !is_me)
                .and_then(Handle::phone);
            let body = crate::feeds::words(m.get("body").and_then(Value::as_str));
            NormalizedChatItem {
                carries: Vec::new(),
                place: None,
                reply_to: None,
                message_uuid,
                author_handle,
                author_kind,
                author_display,
                date_ms,
                date_offset_secs: None,
                text: body,
                kind: if attachments.is_empty() {
                    ItemKind::Text
                } else {
                    ItemKind::Attachment
                },
                attachments,
                reactions: Vec::new(),
                labels: Vec::new(),
                system_note: None,
                source_url: None,
                kind_label: None,
                source_ref: source_ref.clone(),
                is_aside: false,
                message_id_header: None,
                branch: Vec::new(),
                unread: false,
                read_with: None,
                replies: None,
                recipients: (!is_me).then(Recipient::the_account).into_iter().collect(),
                mentions: Vec::new(),
                problems: problems.clone(),
            }
        }
        "voicemail" | "recorded" => {
            let party = m.get("party");
            let (author_display, author_kind) = shown(party);
            let transcript = m.get("transcript").and_then(Value::as_str);
            let label = if kind == "voicemail" {
                "Voicemail"
            } else {
                "Recorded call"
            };
            let caption = match transcript {
                Some(t) if !t.trim().is_empty() => {
                    let mut said = vec![strong(format!("{label}:")), text(" ")];
                    said.extend(blocks::lines(t));
                    said
                }
                _ => vec![strong(label)],
            };
            NormalizedChatItem {
                carries: Vec::new(),
                place: None,
                reply_to: None,
                message_uuid,
                author_handle: party_handle(party),
                author_kind,
                author_display,
                date_ms,
                date_offset_secs: None,
                text: vec![Block::Para(caption)],
                // Attachment so the audio blob renders an inline player.
                kind: ItemKind::Attachment,
                attachments,
                reactions: Vec::new(),
                labels: Vec::new(),
                system_note: None,
                source_url: None,
                kind_label: None,
                source_ref: source_ref.clone(),
                is_aside: false,
                message_id_header: None,
                branch: Vec::new(),
                unread: false,
                read_with: None,
                replies: None,
                recipients: (kind == "voicemail")
                    .then(Recipient::the_account)
                    .into_iter()
                    .collect(),
                mentions: Vec::new(),
                problems: problems.clone(),
            }
        }
        // missed / placed / received — a call with no media: a system note.
        other => {
            let party = m.get("party");
            let note = match other {
                "missed" => "Missed call",
                "placed" => "Placed call",
                "received" => "Received call",
                _ => "Call",
            };
            let (author_display, author_kind) = shown(party);
            let author_handle = party_handle(party);
            let line = vec![
                text(format!("{note} — ")),
                blocks::person(&author_display, author_handle.as_ref()),
            ];
            NormalizedChatItem {
                carries: Vec::new(),
                place: None,
                reply_to: None,
                message_uuid,
                author_handle,
                author_kind,
                author_display,
                date_ms,
                date_offset_secs: None,
                text: vec![Block::Para(line)],
                kind: ItemKind::System,
                attachments: Vec::new(),
                reactions: Vec::new(),
                labels: Vec::new(),
                system_note: None,
                source_url: None,
                kind_label: None,
                source_ref: source_ref.clone(),
                is_aside: false,
                message_id_header: None,
                branch: Vec::new(),
                unread: false,
                read_with: None,
                replies: None,
                recipients: Vec::new(),
                mentions: Vec::new(),
                problems: problems.clone(),
            }
        }
    }
}

/// Who a Voice conversation is named after: the one number it is with,
/// or for a group with no title of its own (`Group (N people)`, as
/// `google_voice::derive_channel` writes it) everyone who wrote or called
/// in it, in the order they first did. A titled group is named by its
/// title, after nobody.
fn voice_named_after(chat_id: &str, display: &str, msgs: &[&Value]) -> Vec<NamedPerson> {
    let key = chat_id.strip_prefix("voice:").unwrap_or(chat_id);
    if let Some(handle) = Handle::phone(key) {
        return vec![NamedPerson {
            shown: display.to_string(),
            handle: Some(handle),
        }];
    }
    if !(key.starts_with("group:") && display.starts_with("Group (")) {
        return Vec::new();
    }
    let mut out: Vec<NamedPerson> = Vec::new();
    for m in msgs {
        if m.get("is_me").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let who = m.get("sender").or_else(|| m.get("party"));
        let Some(handle) = party_handle(who) else {
            continue;
        };
        if out.iter().any(|p| p.handle.as_ref() == Some(&handle)) {
            continue;
        }
        out.push(NamedPerson {
            shown: shown(who).0,
            handle: Some(handle),
        });
    }
    out
}

/// A Voice sender or call party as an item shows them: their name, else
/// their number, else an "Unknown" that names nobody.
fn shown(who: Option<&Value>) -> (String, AuthorKind) {
    let name = who
        .and_then(|w| w.get("name").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .or_else(|| who.and_then(|w| w.get("tel").and_then(Value::as_str)));
    match name {
        Some(name) => (name.to_string(), AuthorKind::Named),
        None => ("Unknown".to_string(), AuthorKind::Unknown),
    }
}

fn party_handle(party: Option<&Value>) -> Option<Handle> {
    party
        .and_then(|p| p.get("tel").and_then(Value::as_str))
        .and_then(Handle::phone)
}

/// Unix millis from the canonical `when` (RFC 3339), falling back to the
/// raw value, then to `None` — recorded when there was a value and it
/// would not parse.
fn voice_date_ms(m: &Value, problems: &mut Vec<Problem>) -> Option<i64> {
    let ts = m
        .get("when")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| m.get("when_raw").and_then(Value::as_str));
    own_stamp_ms(
        ts,
        "when",
        |s| {
            datalib_time::parse_strict(s)
                .ok()
                .map(|t| t.to_unix_millis())
        },
        problems,
    )
}

pub(crate) fn mime_of(name: &str) -> Option<String> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    let ct = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp3" => "audio/mpeg",
        "amr" => "audio/amr",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "3gp" | "3gpp" => "video/3gpp",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        _ => return None,
    };
    Some(ct.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_ids(rows: &[Value], id_key: &str) -> Vec<(String, Value)> {
        rows.iter()
            .map(|v| {
                (
                    v.get(id_key)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    v.clone(),
                )
            })
            .collect()
    }
    use serde_json::json;

    #[test]
    fn groups_by_space_and_renders_display() {
        // Real Takeout shape: message_id is "<space>/<topic>/<message>",
        // and group_info.json has only `members` (no `name`); the space
        // id lives in the takeout directory name ("DM AAA").
        let messages = vec![
            json!({"message_id":"AAA/T1/M2","created_date":"Tuesday, February 11, 2025 at 11:34:00\u{202f}AM UTC","creator":{"name":"William Riker","email":"r@e"},"text":"Aye, sir."}),
            json!({"message_id":"AAA/T1/M1","created_date":"Tuesday, February 11, 2025 at 11:33:35\u{202f}AM UTC","creator":{"name":"Jean-Luc Picard","email":"p@e"},"text":"Set a course."}),
        ];
        let groups = vec![(
            "DM AAA".to_string(),
            json!({"members":[{"name":"Jean-Luc Picard"},{"name":"William Riker"}]}),
        )];
        let chats = chat::build("gt", &with_ids(&messages, "message_id"), &groups, &[]);
        assert_eq!(chats.len(), 1, "two messages in one space => one chat");
        assert_eq!(chats[0].id, "AAA");
        assert_eq!(chats[0].display, "Jean-Luc Picard, William Riker");
        // Sorted oldest-first.
        assert_eq!(chats[0].render_units.len(), 1);
        assert_eq!(
            datalib_etl_render::blocks::draw(&chats[0].render_units[0].items[0].text).trim_end(),
            "Set a course."
        );
    }

    /// A space was a document per month, each under a uuid minted from
    /// the month; it is one document under the space's own uuid.
    #[test]
    fn a_space_spanning_two_months_is_one_document() {
        let messages = vec![
            json!({"message_id":"BBB/T1/M1","created_date":"Tuesday, February 11, 2025 at 11:33:35\u{202f}AM UTC","creator":{"name":"Picard","email":"p@e"},"text":"Feb."}),
            json!({"message_id":"BBB/T2/M2","created_date":"Wednesday, March 5, 2025 at 9:34:00\u{202f}PM UTC","creator":{"name":"Riker","email":"r@e"},"text":"March."}),
        ];
        let groups: Vec<(String, Value)> = vec![];
        let chats = chat::build("gt", &with_ids(&messages, "message_id"), &groups, &[]);
        let [chat] = chats.as_slice() else {
            panic!("one chat: {chats:?}")
        };
        let [doc] = chat.render_units.as_slice() else {
            panic!("one document: {:?}", chat.render_units)
        };
        assert_eq!(doc.document_uuid, chat.chat_uuid);
        assert!(doc.source_ref.is_none());
        let texts: Vec<_> = doc
            .items
            .iter()
            .map(|i| datalib_etl_render::blocks::words(&i.text).text)
            .collect();
        assert_eq!(texts, ["Feb.", "March."]);
        // Falls back to the bare space id when no group dir provided members.
        assert_eq!(chats[0].display, "BBB");
    }

    #[test]
    fn space_prefix() {
        // Real shape: first path segment is the space id.
        assert_eq!(chat::space_of("AAA/T1/M1"), "AAA");
        assert_eq!(chat::space_of("weird"), "weird");
        // Dir name carries the space id in its trailing token.
        assert_eq!(chat::space_of_dir("DM AAA"), "AAA");
        assert_eq!(chat::space_of_dir("Space FooBar"), "FooBar");
    }

    #[test]
    fn parse_date_ms_handles_narrow_no_break_space() {
        let feb = chat::parse_date_ms("Tuesday, February 11, 2025 at 11:33:35\u{202f}AM UTC");
        assert!(
            feb.is_some_and(|ms| ms > 0),
            "narrow no-break space must still parse"
        );
        assert_eq!(feb, Some(1_739_273_615_000));
    }

    /// A Chat message dated in a zone outside North America got its time
    /// from the ingest and none from the render, which read only `UTC`.
    #[test]
    fn a_chat_date_in_any_zone_the_ingest_reads_parses() {
        assert_eq!(
            chat::parse_date_ms("Tuesday, February 11, 2025 at 11:33:35 AM CET"),
            chat::parse_date_ms("Tuesday, February 11, 2025 at 10:33:35 AM UTC"),
        );
        assert!(
            chat::parse_date_ms("Tuesday, February 11, 2025 at 11:33:35 AM GMT+5:30").is_some()
        );
    }

    /// A shape we don't recognize must produce no timestamp, never the
    /// epoch: a row dated `0` sorts into the grid as a real 1970 record.
    #[test]
    fn unparseable_dates_yield_none_not_the_epoch() {
        for bad in [
            "",
            "not a date",
            // Right words, wrong shape (no weekday, no "at").
            "February 11, 2025 11:33:35 AM UTC",
            // A zone name two zones share — refusing is the point.
            "Tuesday, February 11, 2025 at 11:33:35 AM IST",
        ] {
            assert_eq!(
                chat::parse_date_ms(bad),
                None,
                "chat::parse_date_ms({bad:?}) fabricated a stamp"
            );
        }
    }

    #[test]
    fn voice_date_ms_yields_none_when_undated() {
        assert_eq!(voice_date_ms(&json!({}), &mut Vec::new()), None);
        assert_eq!(voice_date_ms(&json!({"when": ""}), &mut Vec::new()), None);
        assert_eq!(
            voice_date_ms(&json!({"when": "yesterday"}), &mut Vec::new()),
            None
        );
        assert_eq!(
            voice_date_ms(
                &json!({"when": "2364-03-01T09:00:00.742-08:00"}),
                &mut Vec::new()
            ),
            Some(12_438_637_200_742),
        );
    }

    #[test]
    fn voice_groups_by_contact_into_one_document() {
        let messages = vec![
            json!({"id":"u1","kind":"text","conversation_key":"+12025550102","conversation_display":"William Riker","when":"2364-03-01T09:00:00.742-08:00","sender":{"tel":"+12025550102","name":"William Riker"},"is_me":false,"body":"Hello","attachments":[]}),
            json!({"id":"u2","kind":"text","conversation_key":"+12025550102","conversation_display":"+12025550102","when":"2364-04-02T10:00:00.000-08:00","sender":{"tel":"+12025550100","name":null},"is_me":true,"body":"Hi back","attachments":[]}),
        ];
        let chats = build_voice_chats("gt", &with_ids(&messages, "id"));
        assert_eq!(chats.len(), 1);
        // Human name wins over the bare-number display.
        assert_eq!(chats[0].display, "William Riker");
        assert_eq!(chats[0].id, "voice:+12025550102");
        // Two months, one document under the conversation's own uuid.
        let [doc] = chats[0].render_units.as_slice() else {
            panic!("one document: {:?}", chats[0].render_units)
        };
        assert_eq!(doc.document_uuid, chats[0].chat_uuid);
        assert_eq!(doc.items.len(), 2);
        // is_me → "Me".
        assert_eq!(doc.items[1].author_display, "Me");
        assert_eq!(doc.items[1].author_kind, AuthorKind::Account);
        // Named after the person it is with, by their number, so the
        // search list titles it by their name, not a bare number.
        assert_eq!(
            chats[0].named_after,
            vec![NamedPerson {
                shown: "William Riker".into(),
                handle: Handle::tel("+12025550102"),
            }]
        );
    }

    /// An untitled group is named after the people in it, a titled one
    /// after nobody: its title is its name.
    #[test]
    fn a_voice_group_is_named_after_its_members_until_it_has_a_title() {
        let msg = |id: &str, key: &str, display: &str, tel: &str, name: &str| {
            json!({"id":id,"kind":"text","conversation_key":key,"conversation_display":display,
                   "when":"2364-03-01T09:00:00.000-08:00","sender":{"tel":tel,"name":name},
                   "is_me":false,"body":"Hi","attachments":[]})
        };
        let messages = vec![
            msg(
                "g1",
                "group:aaaa",
                "Group (2 people)",
                "+12025550102",
                "William Riker",
            ),
            msg(
                "g2",
                "group:aaaa",
                "Group (2 people)",
                "+12025550103",
                "Data",
            ),
            msg(
                "g3",
                "group:aaaa",
                "Group (2 people)",
                "+12025550102",
                "William Riker",
            ),
            msg(
                "t1",
                "group:bbbb",
                "Poker night",
                "+12025550102",
                "William Riker",
            ),
        ];
        let chats = build_voice_chats("gt", &with_ids(&messages, "id"));
        let untitled = chats.iter().find(|c| c.id == "voice:group:aaaa").unwrap();
        assert_eq!(
            untitled.named_after,
            vec![
                NamedPerson {
                    shown: "William Riker".into(),
                    handle: Handle::tel("+12025550102"),
                },
                NamedPerson {
                    shown: "Data".into(),
                    handle: Handle::tel("+12025550103"),
                },
            ]
        );
        let titled = chats.iter().find(|c| c.id == "voice:group:bbbb").unwrap();
        assert!(titled.named_after.is_empty());
    }

    /// A text and a transcript are what was said; the bold label around
    /// the transcript is ours.
    #[test]
    fn voice_text_in_markup_renders_escaped() {
        let messages = vec![
            json!({
                "id":"t1","kind":"text","conversation_key":"+1555","conversation_display":"Q",
                "when":"2364-02-18T16:10:05.000-08:00","sender":{"tel":"+1555","name":"Q"},
                "body":"<script>x</script> & co"
            }),
            json!({
                "id":"v1","kind":"voicemail","conversation_key":"+1555","conversation_display":"Q",
                "when":"2364-02-18T16:11:05.000-08:00","party":{"tel":"+1555","name":"Q"},
                "transcript":"<script>x</script> & co","audio":"vm.mp3"
            }),
        ];
        let chats = build_voice_chats("gt", &with_ids(&messages, "id"));
        let items = &chats[0].render_units[0].items;
        assert_eq!(
            datalib_etl_render::blocks::draw(&items[0].text).trim_end(),
            "&lt;script&gt;x&lt;/script&gt; &amp; co"
        );
        assert_eq!(
            datalib_etl_render::blocks::draw(&items[1].text).trim_end(),
            "**Voicemail:** &lt;script&gt;x&lt;/script&gt; &amp; co"
        );
    }

    #[test]
    fn voicemail_is_attachment_with_transcript_caption() {
        let messages = vec![json!({
            "id":"v1","kind":"voicemail","conversation_key":"+1555","conversation_display":"Jean-Luc Picard",
            "when":"2364-02-18T16:10:05.000-08:00","party":{"tel":"+1555","name":"Jean-Luc Picard"},
            "transcript":"Make it so.","duration":"PT13S","audio":"vm.mp3"
        })];
        let chats = build_voice_chats("gt", &with_ids(&messages, "id"));
        let item = &chats[0].render_units[0].items[0];
        assert_eq!(item.kind, ItemKind::Attachment);
        assert_eq!(
            datalib_etl_render::blocks::draw(&item.text).trim_end(),
            "**Voicemail:** Make it so."
        );
        assert_eq!(item.attachments.len(), 1);
        assert_eq!(item.attachments[0].ref_id.as_deref(), Some("vm.mp3"));
        assert_eq!(item.attachments[0].mime_type.as_deref(), Some("audio/mpeg"));
    }

    #[test]
    fn a_missed_call_names_the_caller_as_a_chip() {
        let messages = vec![json!({
            "id":"c1","kind":"missed","conversation_key":"+12025550199","conversation_display":"Q",
            "when":"2364-03-06T09:50:34.000-08:00","party":{"tel":"+12025550199","name":"Q"}
        })];
        let chats = build_voice_chats("gt", &with_ids(&messages, "id"));
        let item = &chats[0].render_units[0].items[0];
        assert_eq!(item.kind, ItemKind::System);
        assert_eq!(
            datalib_etl_render::blocks::draw(&item.text).trim_end(),
            "Missed call — [Q](tel:+12025550199 \"Q (+12025550199)\")"
        );
    }

    #[test]
    fn voice_mms_text_becomes_attachment_item() {
        let messages = vec![json!({
            "id":"t1","kind":"text","conversation_key":"+1202","conversation_display":"+1202",
            "when":"2364-03-02T09:06:01.024-08:00","sender":{"tel":"+1202","name":null},"is_me":false,
            "body":"pic","attachments":["+1202 - Text - x-1-1.jpg"]
        })];
        let chats = build_voice_chats("gt", &with_ids(&messages, "id"));
        let item = &chats[0].render_units[0].items[0];
        assert_eq!(item.kind, ItemKind::Attachment);
        assert_eq!(item.attachments[0].mime_type.as_deref(), Some("image/jpeg"));
    }
}
