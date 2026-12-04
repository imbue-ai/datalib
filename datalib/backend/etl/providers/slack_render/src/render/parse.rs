//! Doltlite-aware parse: the shared rows up front, then the threads a
//! page at a time, their attachment bytes a batch at a time.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{self, BlobBundle, CasEdgeRow};
use datalib_etl::doltlite_raw::Reader;
use datalib_etl::read_marks::{self, ReadMark};
use datalib_etl_chat_common::Page;
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_etl_render::pages::{block_on, KeyColumn, RenderUnitPages};
use datalib_etl_render::processor::Unparsed;
use serde_json::Value;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_etl_slack::ingest::db::db_path_for;
use datalib_etl_slack::ingest::schema_raw::{
    is_thread_mark, slack_thread_key, split_key, SlackAttachmentRow,
};
use datalib_etl_slack::ingest::shapes::{
    M_AUTH_TEST, M_BOT_INFO, M_CHANNELS, M_HISTORY, M_REPLIES, M_USERS,
};

use super::{ts_to_iso, Channel, Message, User, Workspace};
use datalib_sql::{sql, Sql};

/// SQL projection that maps a Slack `file_id` to its CAS blake3.
/// Used by [`BlobBundle::load_many`] for a batch of threads.
const ATTACHMENTS_PROJECTION_SQL: &str = "
    SELECT file_id AS ref_id, MAX(blake3) AS blake3,
           NULL AS content_type, NULL AS upstream_name
      FROM slack_attachments
     WHERE file_id IN ({placeholders}) AND blake3 IS NOT NULL
     GROUP BY file_id";

/// Each channel, found by a seek past the one before it, with the team
/// its first message names: a run walks one workspace, so every message of
/// a channel names the same one.
const CONVERSATIONS_SQL: Sql = sql!(
    "slack_render.list_conversations",
    "
    WITH RECURSIVE c(id) AS (
        SELECT min(channel_id) FROM messages INDEXED BY messages_by_channel_ts
        UNION ALL
        SELECT (SELECT min(channel_id) FROM messages INDEXED BY messages_by_channel_ts
                 WHERE channel_id > c.id)
          FROM c WHERE c.id IS NOT NULL)
    SELECT (SELECT team_id FROM messages INDEXED BY messages_by_channel_ts
             WHERE channel_id = c.id LIMIT 1),
           id
      FROM c WHERE id IS NOT NULL"
);

const THREAD_KEY: KeyColumn = KeyColumn {
    table: "messages",
    column: "thread_root_uuid",
};

/// Result of the dolt_diff scan.
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    /// `Some(set)` → render only threads whose `thread_root_uuid` is
    /// in `set`: the ones the driver found stale through their declared
    /// inputs, plus the ones the diff named. `None` → render everything.
    pub render: Option<HashSet<String>>,
    /// HEAD commit hash at scan time, ready to stamp into the render
    /// cursor on success.
    pub new_head: Option<String>,
    /// Wall-clock time spent in the union query. `None` on cold start.
    pub scan_elapsed: Option<Duration>,
}

/// One thread as it sits between parse and render: the messages
/// belonging to this thread plus the attachment bytes they reference.
#[derive(Debug, Clone)]
pub struct SlackThreadRenderUnit {
    /// The raw store's `thread_root_uuid`: `{team}#{channel}#{thread_ts}`,
    /// the render unit key. The thread's entity id is minted from its parts.
    pub thread_key: String,
    pub messages: Vec<Message>,
    pub blobs: BlobBundle,
    /// Every raw row this thread reads — its messages and attachment
    /// edges from the load here, its users and channel as render looks
    /// them up.
    pub inputs: Inputs,
}

impl SlackThreadRenderUnit {
    /// The bytes its attachments take, as each message's `files[]` gives
    /// them: what loading its blobs costs.
    pub fn attachment_bytes(&self) -> u64 {
        self.messages
            .iter()
            .flat_map(|m| m.raw_json.get("files").and_then(Value::as_array))
            .flatten()
            .filter_map(|f| f.get("size").and_then(Value::as_u64))
            .sum()
    }
}

/// How far the account has read, as the last download saw it: per
/// conversation for its top-level messages, and per followed thread for
/// its replies, both from `read_marks` (the ingest's `is_thread_mark`
/// tells them apart). No thread declares a mark as an input: a moved
/// mark reaches the render through [`scan_diff`], which names only the
/// threads it crossed.
#[derive(Debug, Clone, Default)]
pub struct ReadMarks {
    /// Conversation id → its mark.
    pub channels: BTreeMap<String, ReadMark>,
    /// Thread key → the thread's mark.
    pub threads: BTreeMap<String, ReadMark>,
}

/// What every thread looks up, read whole up front.
#[derive(Debug, Clone, Default)]
pub struct Shared {
    pub workspace: Option<Workspace>,
    pub users: BTreeMap<String, User>,
    /// Bot id → the name `bots.info` gave it.
    pub bots: BTreeMap<String, String>,
    pub channels: BTreeMap<String, Channel>,
    pub read_marks: ReadMarks,
}

impl Shared {
    /// The team a message that names none is in: the login's.
    pub fn team_id(&self) -> &str {
        self.workspace
            .as_ref()
            .map_or("unknown", |w| w.team_id.as_str())
    }

    /// What the grid's Account column shows: the login `auth.test`
    /// named, resolved through its own `users` row — email, else real
    /// name, else handle, else the bare user id. `None` when the store
    /// has no workspace row at all.
    pub fn account_label(&self) -> Option<String> {
        let ws = self.workspace.as_ref()?;
        let self_id = ws.self_user_id.as_deref()?;
        let user = self.users.get(self_id);
        datalib_etl_chat_common::account_label(
            self_id,
            user.and_then(|u| u.email.as_deref()),
            user.map(|u| u.label()).as_deref(),
        )
    }
}

/// A source read whole, from the legacy JSON tree: what every thread
/// shares and every thread, attachments loaded.
#[derive(Default)]
pub struct ParsedSlack {
    pub shared: Shared,
    pub threads: Vec<SlackThreadRenderUnit>,
}

/// The raw store and its blob CAS, open for one render: what every
/// thread shares, what the diff said, and the threads themselves read a
/// page at a time ([`SlackStore::next_page`]) with their attachment
/// bytes read later still, a batch at a time ([`SlackStore::load_blobs`]).
pub struct SlackStore {
    reader: Reader,
    cas: Option<blob_cas::BlobCas>,
    /// The step whose tree this store is in, which holds its files.
    pub blob_step: String,
    pub shared: Shared,
    pub scan: ScanResult,
    /// Threads this run will look at: every one on a full walk, the
    /// narrowed set otherwise.
    pub threads: usize,
    /// `users` rows whose stored payload would not read as JSON.
    pub unparsed: Vec<Unparsed>,
}

impl SlackStore {
    /// The thread keys to render, a page of `page` at a time.
    pub fn pages(&self, page: usize) -> RenderUnitPages {
        match &self.scan.render {
            None => RenderUnitPages::walk(THREAD_KEY, page),
            Some(keys) => RenderUnitPages::listed(keys.iter().cloned(), page),
        }
    }

    /// The next page's threads and, on a narrowed run, the key of every one
    /// it looked at; `None` once every page is read.
    pub fn next_page(
        &self,
        pages: &mut RenderUnitPages,
    ) -> Result<Option<Page<SlackThreadRenderUnit>>> {
        block_on(async {
            let pool = self.reader.pool();
            let Some(keys) = pages.next(pool).await? else {
                return Ok(None);
            };
            let mut unparsed = Vec::new();
            let messages = load_messages_for_threads(pool, &keys, &mut unparsed).await?;
            let threads = self.group(messages);
            let looked_at = match self.scan.render {
                None => Vec::new(),
                Some(_) => keys,
            };
            Ok(Some(Page {
                conversations: threads,
                looked_at,
                unparsed,
            }))
        })
    }

    /// Each `(team, channel)` a stored message is in, the team as a
    /// thread's messages name it.
    pub fn conversations(&self) -> Result<BTreeSet<(String, String)>> {
        let rows: Vec<(String, String)> =
            block_on(CONVERSATIONS_SQL.query_as().fetch_all(self.reader.pool()))
                .context("list the channels messages are in")?;
        let team_id = self.shared.team_id();
        Ok(rows
            .into_iter()
            .map(|(team, channel)| {
                let team = if team.is_empty() {
                    team_id.to_string()
                } else {
                    team
                };
                (team, channel)
            })
            .collect())
    }

    /// Messages, in thread order, grouped into their threads.
    fn group(&self, messages: Vec<LoadedMessageWithThread>) -> Vec<SlackThreadRenderUnit> {
        let workspace = self.shared.workspace.as_ref();
        let team_id = self.shared.team_id();
        let mut by_thread: BTreeMap<String, (Vec<Message>, Inputs)> = BTreeMap::new();
        for m in messages {
            let (msgs, inputs) = by_thread.entry(m.thread_root_uuid.clone()).or_default();
            let id = m.id.clone();
            inputs.read("messages", &id);
            let msg = loaded_to_message(m, team_id);
            for file_id in attachment_ref_ids(&msg) {
                inputs.read(
                    "slack_attachments",
                    &SlackAttachmentRow::pk_recipe(&id, &file_id),
                );
            }
            msgs.push(msg);
        }
        by_thread
            .into_iter()
            .map(|(thread_key, (mut msgs, inputs))| {
                msgs.sort_by(|a, b| {
                    (a.ts_iso.as_deref(), a.ts.as_str()).cmp(&(b.ts_iso.as_deref(), b.ts.as_str()))
                });
                // The login and its workspace name every document's header.
                if let Some(ws) = workspace {
                    inputs.read("workspaces", &ws.row_id);
                    if let Some(me) = &ws.self_user_id {
                        inputs.read("users", me);
                    }
                }
                SlackThreadRenderUnit {
                    thread_key,
                    messages: msgs,
                    blobs: BlobBundle::default(),
                    inputs,
                }
            })
            .collect()
    }

    /// Copies of `batch` with their attachment bytes loaded.
    pub fn load_blobs(
        &self,
        batch: &[&SlackThreadRenderUnit],
    ) -> Result<Vec<SlackThreadRenderUnit>> {
        block_on(async {
            let mut threads: Vec<SlackThreadRenderUnit> =
                batch.iter().map(|b| (*b).clone()).collect();
            let refs = threads
                .iter()
                .enumerate()
                .map(|(i, render_unit)| (i, collect_attachment_ref_ids(&render_unit.messages)));
            let mut blobs = BlobBundle::load_many(
                self.reader.pool(),
                self.cas.as_ref(),
                ATTACHMENTS_PROJECTION_SQL,
                refs,
            )
            .await?;
            for (i, render_unit) in threads.iter_mut().enumerate() {
                if let Some(b) = blobs.remove(&i) {
                    render_unit.blobs = b;
                }
            }
            Ok(threads)
        })
    }

    pub fn close(self) {
        block_on(async {
            self.reader.close().await;
            if let Some(cas) = self.cas {
                cas.close().await;
            }
        })
    }
}

/// The store under `path`, open at the driver's commit. `first_read`
/// names, for each render unit the driver found stale, the first
/// `messages` row it read when it last rendered
/// ([`RenderCtx::first_row_each_stale_unit_read`]). `None` when there is
/// no store, or nothing committed in it, to read.
///
/// [`RenderCtx::first_row_each_stale_unit_read`]: datalib_etl_render::processor::RenderCtx::first_row_each_stale_unit_read
pub fn open(
    path: &Path,
    source_id: &str,
    range: RawRange<'_>,
    first_read: &HashMap<String, String>,
) -> Result<Option<SlackStore>> {
    let db_path = db_path_for(path);
    if !db_path.exists() {
        return Ok(None);
    }
    block_on(open_async(&db_path, source_id, range, first_read))
}

async fn open_async(
    db_path: &Path,
    source_id: &str,
    range: RawRange<'_>,
    first_read: &HashMap<String, String>,
) -> Result<Option<SlackStore>> {
    // Opened at the driver's commit, else HEAD. No commit means nothing
    // has been committed here to render: emptiness, not a reason to read
    // the working set.
    let Some(reader) = datalib_etl::doltlite_raw::open_reader(db_path, range.pin)
        .await
        .with_context(|| format!("open slack doltlite for render {}", db_path.display()))?
    else {
        return Ok(None);
    };
    let pool = reader.pool().clone();
    let pin = reader.pin().clone();

    let scan = scan_diff(&pool, source_id, range, first_read, &pin).await?;
    let read_marks = load_read_marks(&pool).await?;

    let mut unparsed: Vec<Unparsed> = Vec::new();
    let workspace = load_workspace(&pool).await?;
    let users = load_users(&pool, &mut unparsed).await?;
    let bots = load_bots(&pool).await?;
    let channels = load_channels(&pool).await?;
    let threads = match &scan.render {
        None => thread_count(&pool).await?,
        Some(keys) => keys.len(),
    };
    let cas = blob_cas::open_cas_for_render(db_path)
        .await
        .with_context(|| format!("open the blob store beside {}", db_path.display()))?;

    Ok(Some(SlackStore {
        reader,
        cas,
        blob_step: blob_cas::step_of_store(db_path),
        shared: Shared {
            workspace,
            users,
            bots,
            channels,
            read_marks,
        },
        scan,
        threads,
        unparsed,
    }))
}

/// Threads with a message or an attachment edge that changed.
const CHANGED_MESSAGES_SQL: &str = "
    SELECT coalesce(to_thread_root_uuid, from_thread_root_uuid) AS thread_root_uuid
      FROM dolt_diff_messages
     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
    UNION
    SELECT m.thread_root_uuid
      FROM dolt_diff_slack_attachments d
      JOIN messages m ON m.id = coalesce(d.to_message_uuid, d.from_message_uuid)
     WHERE d.from_ref = ?1 AND d.to_ref = ?2 AND d.diff_type != 'unchanged'";

/// Phase 1: union over the per-table dolt_diff vtabs to project
/// touched `thread_root_uuid`s — what a new or changed message or
/// attachment row maps to — and then the threads a moved read mark
/// crosses. A workspace, user or channel change reaches a thread through
/// the inputs it declared, so none of them fans out.
async fn scan_diff(
    pool: &SqlitePool,
    source_id: &str,
    range: RawRange<'_>,
    first_read: &HashMap<String, String>,
    pin: &datalib_etl::pin::Pin,
) -> Result<ScanResult> {
    let render_unit_query = format!(
        "SELECT DISTINCT thread_root_uuid FROM ({CHANGED_MESSAGES_SQL}) \
         WHERE thread_root_uuid IS NOT NULL"
    );
    let mut scan = datalib_etl::doltlite_raw::scan_render_units(
        pool,
        range.cursor,
        pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            fanout_query: None,
            render_unit_query: &render_unit_query,
        },
    )
    .await?;
    if let (Some(from), Some(render)) = (range.cursor, scan.render.as_mut()) {
        render.extend(threads_a_moved_mark_crossed(pool, from, pin.commit()).await?);
    }
    // The driver names stale render units by the thread's entity id; the load
    // wants the raw thread key the id was minted from.
    // Only a run that narrows maps them.
    let by_uuid: HashMap<String, String> = match scan.render {
        Some(_) => threads_named(pool, source_id, first_read).await?,
        None => HashMap::new(),
    };
    Ok(ScanResult {
        render: range
            .narrow_by(scan.render.as_ref(), |key| by_uuid.get(key).cloned())
            .render,
        new_head: scan.new_head,
        scan_elapsed: scan.scan_elapsed,
    })
}

/// The threads whose unread messages a read mark that moved between
/// `from` and `to` changes: a thread whose own mark moved, and each root
/// of a conversation between its old and new mark, inclusive at both
/// ends, so a thread rendered for nothing writes the same rows. A mark
/// that appeared or went, or will not parse, covers every root after the
/// one there is.
async fn threads_a_moved_mark_crossed(
    pool: &SqlitePool,
    from: &str,
    to: &str,
) -> Result<HashSet<String>> {
    let micros = |mark: &Option<ReadMark>| match mark {
        Some(ReadMark::Through(ts)) => super::ids::ts_micros(ts),
        _ => None,
    };
    let mut threads: Vec<String> = Vec::new();
    let mut out = HashSet::new();
    for moved in read_marks::moved(pool, from, to).await? {
        if is_thread_mark(&moved.id) {
            threads.push(moved.id);
            continue;
        }
        let (was, is) = (micros(&moved.was), micros(&moved.is));
        let (lo, hi) = match (was, is) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) => (a.min(b), Some(a.max(b))),
            (Some(a), None) | (None, Some(a)) => (a, None),
            (None, None) => continue,
        };
        // A second either side of the bounds as REAL, so rounding there
        // loses no root; the exact test is on the parsed `ts`.
        let seconds = |micros: i64| micros as f64 / 1e6;
        let roots: Vec<(String, String)> = sql!(
            "slack_render.list_roots_a_mark_crossed",
            "SELECT thread_root_uuid, ts FROM messages \
             WHERE channel_id = ? AND is_thread_root = 1 AND CAST(ts AS REAL) >= ? \
               AND (? IS NULL OR CAST(ts AS REAL) <= ?)"
        )
        .query_as()
        .bind(&moved.id)
        .bind(seconds(lo) - 1.0)
        .bind(hi.map(|h| seconds(h) + 1.0))
        .bind(hi.map(|h| seconds(h) + 1.0))
        .fetch_all(pool)
        .await
        .with_context(|| format!("the roots a moved read mark crossed in {}", moved.id))?;
        out.extend(roots.into_iter().filter_map(|(thread, ts)| {
            let t = super::ids::ts_micros(&ts)?;
            (t >= lo && hi.is_none_or(|h| t <= h)).then_some(thread)
        }));
    }
    if !threads.is_empty() {
        let held: Vec<String> = sql!(
            "slack_render.list_threads_whose_mark_moved",
            "SELECT DISTINCT thread_root_uuid FROM messages \
             WHERE thread_root_uuid IN (SELECT value FROM json_each(?))"
        )
        .query_scalar()
        .bind(serde_json::to_string(&threads)?)
        .fetch_all(pool)
        .await
        .context("the threads whose own read mark moved")?;
        out.extend(held);
    }
    Ok(out)
}

async fn load_read_marks(pool: &SqlitePool) -> Result<ReadMarks> {
    let mut marks = ReadMarks::default();
    for (id, mark) in read_marks::load(pool).await? {
        let into = if is_thread_mark(&id) {
            &mut marks.threads
        } else {
            &mut marks.channels
        };
        into.insert(id, mark);
    }
    Ok(marks)
}

/// The thread key of each stale render unit, from the message it read
/// first (`first_read`, unit to message): a seek per unit. A unit whose
/// message is gone, or now in a thread with another id, is left out; the
/// diff names the thread that message was in.
async fn threads_named(
    pool: &SqlitePool,
    source_id: &str,
    first_read: &HashMap<String, String>,
) -> Result<HashMap<String, String>> {
    if first_read.is_empty() {
        return Ok(HashMap::new());
    }
    let messages: Vec<&str> = first_read.values().map(String::as_str).collect();
    let thread_of: HashMap<String, String> = sql!(
        "slack_render.list_threads_of_messages",
        "SELECT id, thread_root_uuid FROM messages \
         WHERE id IN (SELECT value FROM json_each(?)) AND payload IS NOT NULL"
    )
    .query_as::<(String, String)>()
    .bind(serde_json::to_string(&messages)?)
    .fetch_all(pool)
    .await
    .context("the threads of the messages the stale threads read")?
    .into_iter()
    .collect();
    Ok(first_read
        .iter()
        .filter_map(|(uuid, message)| {
            let key = thread_of.get(message)?;
            let (team, channel, ts) = split_key(key)?;
            (super::ids::thread(source_id, team, channel, ts).uuid == *uuid)
                .then(|| (uuid.clone(), key.clone()))
        })
        .collect())
}

async fn load_workspace(pool: &SqlitePool) -> Result<Option<Workspace>> {
    let row = sql!(
        "slack_render.load_workspace",
        "SELECT id, json(payload) AS payload FROM workspaces ORDER BY id LIMIT 1"
    )
    .query()
    .fetch_optional(pool)
    .await
    .context("select workspace")?;
    let Some(row) = row else { return Ok(None) };
    let Ok(s): Result<String, _> = row.try_get("payload") else {
        return Ok(None);
    };
    let Ok(v) = serde_json::from_str::<Value>(&s) else {
        return Ok(None);
    };
    let team_id = str_or(&v, "team_id");
    if team_id.is_empty() {
        return Ok(None);
    }
    Ok(Some(Workspace {
        row_id: row.try_get("id").unwrap_or_default(),
        team_id,
        team_name: opt_str(&v, "team"),
        team_url: opt_str(&v, "url"),
        self_user_id: opt_str(&v, "user_id"),
    }))
}

async fn load_users(
    pool: &SqlitePool,
    unparsed: &mut Vec<Unparsed>,
) -> Result<BTreeMap<String, User>> {
    let rows = sql!(
        "slack_render.load_users",
        "SELECT id, team_id, json(payload) AS payload FROM users WHERE payload IS NOT NULL"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select users")?;
    let mut out: BTreeMap<String, User> = BTreeMap::new();
    for r in rows {
        let id: String = r.try_get("id").unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let team_id: String = r
            .try_get::<Option<String>, _>("team_id")
            .unwrap_or(None)
            .unwrap_or_default();
        let payload_str: String = match r.try_get("payload") {
            Ok(s) => s,
            Err(e) => {
                unparsed.push(Unparsed::new("users", &id, &e.to_string()));
                continue;
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&payload_str) else {
            unparsed.push(Unparsed::new("users", &id, &payload_str));
            continue;
        };
        let profile = v.get("profile");
        out.insert(
            id.clone(),
            User {
                user_id: id,
                team_id,
                name: opt_str(&v, "name"),
                real_name: opt_str(&v, "real_name")
                    .or_else(|| profile.and_then(|p| opt_str(p, "real_name"))),
                display_name: profile.and_then(|p| opt_str(p, "display_name")),
                email: profile.and_then(|p| opt_str(p, "email")),
                title: profile.and_then(|p| opt_str(p, "title")),
                avatar_url: profile.and_then(|p| opt_str(p, "image_192")),
                tz: opt_str(&v, "tz"),
            },
        );
    }
    Ok(out)
}

/// Each bot's name, as `bots.info` gave it.
async fn load_bots(pool: &SqlitePool) -> Result<BTreeMap<String, String>> {
    let rows: Vec<(String, String)> = sql!(
        "slack_render.load_bots",
        "SELECT id, name FROM bots WHERE name IS NOT NULL AND name != ''"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .context("select bots")?;
    Ok(rows.into_iter().collect())
}

async fn load_channels(pool: &SqlitePool) -> Result<BTreeMap<String, Channel>> {
    let rows = sql!(
        "slack_render.load_channels",
        "SELECT id, name, is_dm, dm_user_ids FROM channels"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("select channels")?;
    let mut out: BTreeMap<String, Channel> = BTreeMap::new();
    for r in rows {
        let id: String = r.try_get("id").unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let name: Option<String> = r.try_get("name").ok().flatten();
        out.insert(
            id.clone(),
            Channel {
                channel_id: id,
                name,
                is_dm: r.try_get::<Option<i64>, _>("is_dm").ok().flatten() == Some(1),
                dm_user_ids: datalib_etl_slack::ingest::schema_raw::parse_dm_user_ids(
                    r.try_get::<Option<String>, _>("dm_user_ids")
                        .ok()
                        .flatten()
                        .as_deref(),
                ),
            },
        );
    }
    Ok(out)
}

/// Internal loaded-message shape carrying the thread_root_uuid column
/// (which `LoadedMessage` doesn't surface).
struct LoadedMessageWithThread {
    id: String,
    team_id: String,
    channel_id: String,
    ts: String,
    thread_ts: Option<String>,
    is_thread_root: bool,
    user_id: Option<String>,
    payload: Value,
    thread_root_uuid: String,
}

async fn thread_count(pool: &SqlitePool) -> Result<usize> {
    let row = sql!(
        "slack_render.count_threads",
        "SELECT COUNT(DISTINCT thread_root_uuid) FROM messages WHERE payload IS NOT NULL"
    )
    .query_scalar::<i64>()
    .fetch_one(pool)
    .await
    .context("count threads")?;
    Ok(row as usize)
}

/// The messages of the threads under `keys`, in thread order.
async fn load_messages_for_threads(
    pool: &SqlitePool,
    keys: &[String],
    unparsed: &mut Vec<Unparsed>,
) -> Result<Vec<LoadedMessageWithThread>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sql!(
        "slack_render.load_messages_of_threads",
        "SELECT id, team_id, channel_id, ts, thread_ts, is_thread_root, user_id,
                json(payload) AS payload, thread_root_uuid
           FROM messages
          WHERE payload IS NOT NULL
            AND thread_root_uuid IN (SELECT value FROM json_each(?))
          ORDER BY thread_root_uuid, ts"
    )
    .query()
    .bind(serde_json::to_string(keys)?)
    .fetch_all(pool)
    .await
    .context("select messages for threads")?;
    Ok(rows_to_loaded(rows, unparsed))
}

fn rows_to_loaded(
    rows: Vec<sqlx::sqlite::SqliteRow>,
    unparsed: &mut Vec<Unparsed>,
) -> Vec<LoadedMessageWithThread> {
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: String = r.try_get("id").unwrap_or_default();
        let payload_str: String = match r.try_get("payload") {
            Ok(s) => s,
            Err(e) => {
                unparsed.push(Unparsed::new("messages", &id, &e.to_string()));
                continue;
            }
        };
        let Ok(payload) = serde_json::from_str::<Value>(&payload_str) else {
            unparsed.push(Unparsed::new("messages", &id, &payload_str));
            continue;
        };
        let is_root_int: Option<i64> = r.try_get("is_thread_root").unwrap_or(None);
        out.push(LoadedMessageWithThread {
            id: r.try_get("id").unwrap_or_default(),
            team_id: r.try_get("team_id").unwrap_or_default(),
            channel_id: r.try_get("channel_id").unwrap_or_default(),
            ts: r.try_get("ts").unwrap_or_default(),
            thread_ts: r.try_get::<Option<String>, _>("thread_ts").unwrap_or(None),
            is_thread_root: is_root_int.unwrap_or(0) != 0,
            user_id: r.try_get::<Option<String>, _>("user_id").unwrap_or(None),
            payload,
            thread_root_uuid: r.try_get("thread_root_uuid").unwrap_or_default(),
        });
    }
    out
}

fn loaded_to_message(m: LoadedMessageWithThread, default_team_id: &str) -> Message {
    let effective = m.thread_ts.clone().unwrap_or_else(|| m.ts.clone());
    Message {
        team_id: if m.team_id.is_empty() {
            default_team_id.to_string()
        } else {
            m.team_id
        },
        text: opt_str(&m.payload, "text").unwrap_or_default(),
        ts_iso: ts_to_iso(&m.ts),
        channel_id: m.channel_id,
        ts: m.ts,
        thread_ts: m.thread_ts,
        effective_thread_ts: effective,
        is_thread_root: m.is_thread_root,
        user_id: m.user_id,
        raw_json: m.payload,
    }
}

fn collect_attachment_ref_ids(msgs: &[Message]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for m in msgs {
        for id in attachment_ref_ids(m) {
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
    }
    out
}

fn attachment_ref_ids(m: &Message) -> Vec<String> {
    m.raw_json
        .get("files")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect()
}

// Legacy JSON-tree reader (kept for the in-crate TNG render fixture).

pub fn parse_raw_json_dir(out_dir: &Path) -> Result<ParsedSlack> {
    let raw_dir = out_dir.join("raw_api");
    let mut workspace: Option<Workspace> = None;
    let mut users: BTreeMap<String, User> = BTreeMap::new();
    let mut channels: BTreeMap<String, Channel> = BTreeMap::new();
    let mut messages_by_key: BTreeMap<(String, String), Message> = BTreeMap::new();

    for env in read_method_envelopes(&raw_dir, M_AUTH_TEST)? {
        let resp = env.get("response").cloned().unwrap_or(Value::Null);
        let team_id = str_or(&resp, "team_id");
        if team_id.is_empty() {
            continue;
        }
        workspace = Some(Workspace {
            row_id: team_id.clone(),
            team_id: team_id.clone(),
            team_name: opt_str(&resp, "team"),
            team_url: opt_str(&resp, "url"),
            self_user_id: opt_str(&resp, "user_id"),
        });
    }
    let team_id = workspace
        .as_ref()
        .map(|w| w.team_id.clone())
        .unwrap_or_else(|| "unknown".into());

    for env in read_method_envelopes(&raw_dir, M_USERS)? {
        let resp = env.get("response").cloned().unwrap_or(Value::Null);
        for u in array_field(&resp, "members") {
            ingest_user(u, &team_id, &mut users);
        }
    }
    let mut bots: BTreeMap<String, String> = BTreeMap::new();
    for env in read_method_envelopes(&raw_dir, M_BOT_INFO)? {
        let bot = env.pointer("/response/bot").cloned().unwrap_or(Value::Null);
        if let (Some(id), Some(name)) = (opt_str(&bot, "id"), opt_str(&bot, "name")) {
            bots.insert(id, name);
        }
    }
    for env in read_method_envelopes(&raw_dir, M_CHANNELS)? {
        let resp = env.get("response").cloned().unwrap_or(Value::Null);
        for c in array_field(&resp, "channels") {
            ingest_channel(c, &mut channels);
        }
    }
    for env in read_method_envelopes(&raw_dir, M_HISTORY)? {
        let params = env.get("params");
        let channel_id = params
            .and_then(|p| p.get("channel"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if channel_id.is_empty() {
            continue;
        }
        let resp = env.get("response").cloned().unwrap_or(Value::Null);
        for m in array_field(&resp, "messages") {
            let ts = str_or(m, "ts");
            if ts.is_empty() {
                continue;
            }
            let thread_ts = opt_str(m, "thread_ts");
            let effective = thread_ts.clone().unwrap_or_else(|| ts.clone());
            let is_root = match &thread_ts {
                None => true,
                Some(t_ts) => t_ts == &ts,
            };
            insert_message(
                &mut messages_by_key,
                &team_id,
                &channel_id,
                &ts,
                thread_ts,
                effective,
                is_root,
                m,
            );
        }
    }
    for env in read_method_envelopes(&raw_dir, M_REPLIES)? {
        let params = env.get("params");
        let channel_id = params
            .and_then(|p| p.get("channel"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let req_thread_ts = params
            .and_then(|p| p.get("ts"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if channel_id.is_empty() || req_thread_ts.is_empty() {
            continue;
        }
        let resp = env.get("response").cloned().unwrap_or(Value::Null);
        for m in array_field(&resp, "messages") {
            let ts = str_or(m, "ts");
            if ts.is_empty() {
                continue;
            }
            let thread_ts = opt_str(m, "thread_ts").or_else(|| Some(req_thread_ts.clone()));
            let effective = thread_ts.clone().unwrap_or_else(|| ts.clone());
            let is_root = ts == req_thread_ts;
            insert_message(
                &mut messages_by_key,
                &team_id,
                &channel_id,
                &ts,
                thread_ts,
                effective,
                is_root,
                m,
            );
        }
    }

    // Render unit by thread.
    let mut by_thread: BTreeMap<String, Vec<Message>> = BTreeMap::new();
    for (_, msg) in messages_by_key {
        let key = slack_thread_key(&msg.team_id, &msg.channel_id, &msg.effective_thread_ts);
        by_thread.entry(key).or_default().push(msg);
    }
    let mut threads: Vec<SlackThreadRenderUnit> = Vec::with_capacity(by_thread.len());
    for (thread_key, mut msgs) in by_thread {
        msgs.sort_by(|a, b| {
            (a.ts_iso.as_deref(), a.ts.as_str()).cmp(&(b.ts_iso.as_deref(), b.ts.as_str()))
        });
        threads.push(SlackThreadRenderUnit {
            thread_key,
            messages: msgs,
            blobs: BlobBundle::default(),
            inputs: Inputs::default(),
        });
    }

    Ok(ParsedSlack {
        shared: Shared {
            workspace,
            users,
            bots,
            channels,
            read_marks: ReadMarks::default(),
        },
        threads,
    })
}

fn ingest_user(u: &Value, default_team_id: &str, out: &mut BTreeMap<String, User>) {
    let id = str_or(u, "id");
    if id.is_empty() {
        return;
    }
    let profile = u.get("profile");
    out.insert(
        id.clone(),
        User {
            user_id: id,
            team_id: opt_str(u, "team_id").unwrap_or_else(|| default_team_id.to_string()),
            name: opt_str(u, "name"),
            real_name: opt_str(u, "real_name")
                .or_else(|| profile.and_then(|p| opt_str(p, "real_name"))),
            display_name: profile.and_then(|p| opt_str(p, "display_name")),
            email: profile.and_then(|p| opt_str(p, "email")),
            title: profile.and_then(|p| opt_str(p, "title")),
            avatar_url: profile.and_then(|p| opt_str(p, "image_192")),
            tz: opt_str(u, "tz"),
        },
    );
}

fn ingest_channel(c: &Value, out: &mut BTreeMap<String, Channel>) {
    let id = str_or(c, "id");
    if id.is_empty() {
        return;
    }
    let flag = |k: &str| c.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    let is_im = flag("is_im");
    let is_dm = is_im || flag("is_mpim");
    out.insert(
        id.clone(),
        Channel {
            channel_id: id,
            name: opt_str(c, "name"),
            is_dm,
            dm_user_ids: if is_dm {
                datalib_etl_slack::ingest::db::dm_participants(c, is_im)
            } else {
                Vec::new()
            },
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn insert_message(
    out: &mut BTreeMap<(String, String), Message>,
    team_id: &str,
    channel_id: &str,
    ts: &str,
    thread_ts: Option<String>,
    effective_thread_ts: String,
    is_thread_root: bool,
    raw: &Value,
) {
    let key = (channel_id.to_string(), ts.to_string());
    if out.contains_key(&key) {
        return;
    }
    let msg = Message {
        team_id: team_id.to_string(),
        channel_id: channel_id.to_string(),
        ts: ts.to_string(),
        thread_ts,
        effective_thread_ts,
        is_thread_root,
        user_id: opt_str(raw, "user"),
        text: opt_str(raw, "text").unwrap_or_default(),
        ts_iso: ts_to_iso(ts),
        raw_json: raw.clone(),
    };
    out.insert(key, msg);
}

fn read_method_envelopes(raw_dir: &Path, method: &str) -> Result<Vec<Value>> {
    let dir = raw_dir.join(method);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("read_dir {}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let f = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        for line in BufReader::new(f).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let v: Value =
                serde_json::from_str(&line).with_context(|| format!("parse {}", path.display()))?;
            out.push(v);
        }
    }
    Ok(out)
}

fn str_or(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}
fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(str::to_string)
}
fn array_field<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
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
        let store = open(
            Path::new("/this/does/not/exist"),
            "src",
            RawRange::cold(),
            &HashMap::new(),
        )
        .unwrap();
        assert!(store.is_none());
    }
}

#[cfg(test)]
mod narrowing_tests {
    use super::*;
    use datalib_etl::doltlite_raw::WirePayloadRow;
    use datalib_etl_slack::ingest::schema_raw::{MessageRow, MESSAGES_BY_THREAD_INDEX_DDL};
    use datalib_sql::{test_sql, test_sql_id, Sql};
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    /// Finding the thread of each stale render unit listed every thread in
    /// the store, reading every message, on every narrowed render. It
    /// reads one message per stale thread.
    #[tokio::test(flavor = "multi_thread")]
    async fn finding_stale_threads_reads_the_stale_threads_not_the_store() {
        const THREADS: i64 = 2_000;
        // Counting covers only connections opened after it starts.
        datalib_sql_work::budget::start_counting();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap())
            .await
            .unwrap();
        for ddl in [MessageRow::ddl(), MESSAGES_BY_THREAD_INDEX_DDL.to_string()] {
            Sql::dynamic(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        // Each thread a root and a reply, in #ten-forward.
        test_sql!(
            "WITH RECURSIVE s(value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM s WHERE value < ?1)
             INSERT INTO messages (id, team_id, channel_id, ts, thread_ts, thread_root_uuid,
                                   is_thread_root, payload)
             SELECT 'T1#C10#' || value || reply, 'T1', 'C10', value || reply, value || '.0',
                    'T1#C10#' || value || '.0', reply = '.0', '{}'
               FROM s, (SELECT '.0' AS reply UNION ALL SELECT '.1')"
        )
        .query()
        .bind(THREADS)
        .execute(&pool)
        .await
        .unwrap();
        let uuid = |ts: &str| super::super::ids::thread("src", "T1", "C10", ts).uuid;
        // What each stale unit last declared it read from `messages`: a
        // thread still held, and one whose messages are all gone.
        let read: HashMap<String, String> = [
            (uuid("7.0"), "T1#C10#7.1".to_string()),
            (uuid("1999.0"), "T1#C10#1999.0".to_string()),
            (uuid("4001.0"), "T1#C10#4001.0".to_string()),
        ]
        .into_iter()
        .collect();

        let (named, statements) = datalib_sql_work::Budget::rows_scanned(50)
            .check(
                "the threads of the stale render units",
                threads_named(&pool, "src", &read),
            )
            .await;

        let expected: HashMap<String, String> = [
            (uuid("7.0"), "T1#C10#7.0".to_string()),
            (uuid("1999.0"), "T1#C10#1999.0".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(named.unwrap(), expected);
        let ran = statements.get("slack_render.list_threads_of_messages");
        assert_eq!(ran.map(|w| w.runs), Some(1), "{statements:?}");
    }
}
