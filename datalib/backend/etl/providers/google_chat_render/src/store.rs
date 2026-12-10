//! The raw store open for one render: what every space looks up, read
//! whole, and the spaces' messages a page of spaces at a time, their
//! files' bytes a batch at a time.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{self, BlobBundle, CasEdgeRow};
use datalib_etl::doltlite_raw::Reader;
use datalib_etl_chat_common::Page;
use datalib_etl_google_chat::ingest::db::{db_path_for, uploaded_files};
use datalib_etl_google_chat::ingest::schema_raw::{
    split_message_key, GoogleChatAttachmentRow, ATTACHMENTS, MEMBERS, MESSAGES, SPACES, USERS,
};
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_etl_render::pages::{block_on, KeyColumn, RenderUnitPages};
use datalib_etl_render::processor::Unparsed;
use serde_json::Value;
use sqlx::SqlitePool;

use datalib_sql::{sql, sql_id, Sql};

/// Maps a file's resource name to its bytes in the CAS, for a batch of
/// spaces.
pub const ATTACHMENTS_PROJECTION_SQL: &str = "
    SELECT name AS ref_id, MAX(blake3) AS blake3,
           NULL AS content_type, NULL AS upstream_name
      FROM google_chat_attachments INDEXED BY google_chat_attachments_by_name
     WHERE name IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL
     GROUP BY name";

const UNIT_KEY: KeyColumn = KeyColumn {
    table: MESSAGES,
    column: "space",
    index: "messages_by_space",
};

#[derive(Debug, Clone, Default)]
pub struct Space {
    pub name: String,
    /// A named space's own name; a direct message and a group chat have
    /// none.
    pub display: Option<String>,
    pub direct: bool,
}

/// A space's member, as its membership names them.
#[derive(Debug, Clone)]
pub struct Member {
    /// Its row in `members`.
    pub id: String,
    pub user: String,
    pub display: Option<String>,
    pub email: Option<String>,
}

/// Who is signed in, as Google's OpenID userinfo answered.
#[derive(Debug, Clone)]
pub struct Account {
    /// `users/<id>`, as the account's memberships name it.
    pub user: String,
    pub email: Option<String>,
    pub name: Option<String>,
}

/// What every space looks up.
#[derive(Debug, Default)]
pub struct Shared {
    /// `None` before a download has stored one.
    pub account: Option<Account>,
    pub spaces: BTreeMap<String, Space>,
    /// Each space's members, by space.
    pub members: BTreeMap<String, Vec<Member>>,
    /// The name Google gave each sender, by user name (`users/<id>`).
    pub users: BTreeMap<String, String>,
    /// One membership of each person, from any space: who a sender is
    /// in a space that does not list them.
    pub anywhere: BTreeMap<String, Member>,
}

impl Shared {
    pub fn index_people(&mut self) {
        for member in self.members.values().flatten() {
            self.anywhere
                .entry(member.user.clone())
                .or_insert_with(|| member.clone());
        }
    }
}

#[derive(Debug, Clone)]
pub struct Message {
    pub key: String,
    /// When it was made, in microseconds since 1970.
    pub created: u64,
    pub raw: Value,
}

impl Message {
    pub fn name(&self) -> &str {
        self.raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&self.key)
    }
}

#[derive(Debug, Clone)]
pub struct Conversation {
    pub space: String,
    /// Oldest first.
    pub messages: Vec<Message>,
    pub blobs: BlobBundle,
    pub inputs: Inputs,
}

impl Conversation {
    pub fn attachment_bytes(&self) -> u64 {
        // Google names no file's size; count each as a small one.
        let files = self.messages.iter().flat_map(|m| uploaded_files(&m.raw));
        files.count() as u64 * 64 * 1024
    }
}

pub struct Store {
    reader: Reader,
    cas: Option<blob_cas::BlobCas>,
    /// The step whose tree this store is in, which holds its files.
    pub blob_step: String,
    pub shared: Shared,
    /// The spaces to render, or `None` for every one.
    pub render: Option<HashSet<String>>,
    pub new_head: Option<String>,
    pub conversations: usize,
    pub unparsed: Vec<Unparsed>,
}

/// The store under `path`, open at the driver's commit. `None` when there
/// is none, or nothing is committed in it.
pub fn open(path: &Path, range: RawRange<'_>) -> Result<Option<Store>> {
    let db_path = db_path_for(path);
    if !db_path.exists() {
        return Ok(None);
    }
    block_on(open_async(&db_path, range))
}

/// The spaces whose row, members, messages or files changed. A file's
/// edge is keyed by its message's key, which starts with the space.
const CHANGED_SQL: &str = "
    SELECT DISTINCT space FROM (
        SELECT coalesce(to_space, from_space) AS space
          FROM dolt_diff_messages
         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
        UNION
        SELECT coalesce(to_space, from_space) AS space
          FROM dolt_diff_members
         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
        UNION
        SELECT coalesce(to_id, from_id) AS space
          FROM dolt_diff_spaces
         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
        UNION
        SELECT substr(k, 1, instr(k, '#') - 1) AS space
          FROM (SELECT coalesce(to_owner_id, from_owner_id) AS k
                  FROM dolt_diff_google_chat_attachments
                 WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'))
     WHERE space IS NOT NULL AND space != ''";

async fn open_async(db_path: &Path, range: RawRange<'_>) -> Result<Option<Store>> {
    let Some(reader) = datalib_etl::doltlite_raw::open_reader(db_path, range.pin)
        .await
        .with_context(|| format!("open google_chat doltlite for render {}", db_path.display()))?
    else {
        return Ok(None);
    };
    let pool = reader.pool().clone();
    let pin = reader.pin().clone();
    let scan = datalib_etl::doltlite_raw::scan_render_units(
        &pool,
        range.cursor,
        &pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            fanout_query: None,
            render_unit_query: CHANGED_SQL,
        },
    )
    .await?;
    let forward = match (scan.render, scan.changed_render_units) {
        (Some(render), _) => Some(render),
        (None, Some(changed)) => Some(changed),
        (None, None) => None,
    };
    let render = range.narrow(forward.as_ref());
    let mut unparsed = Vec::new();
    let shared = shared(&pool, &mut unparsed).await?;
    let cas = blob_cas::open_cas_for_render(db_path)
        .await
        .with_context(|| format!("open the blob store beside {}", db_path.display()))?;
    let conversations = match &render {
        Some(r) => r.len(),
        None => count_spaces(&pool).await?,
    };
    Ok(Some(Store {
        reader,
        cas,
        blob_step: blob_cas::step_of_store(db_path),
        shared,
        render,
        new_head: scan.new_head,
        conversations,
        unparsed,
    }))
}

/// Each space a message is held of, found by a seek past the one before
/// it: there are few beside the messages.
const COUNT_SPACES_SQL: Sql = sql!(
    "google_chat_render.count_spaces",
    "
    WITH RECURSIVE c(id) AS (
        SELECT min(space) FROM messages INDEXED BY messages_by_space
        UNION ALL
        SELECT (SELECT min(space) FROM messages INDEXED BY messages_by_space
                 WHERE space > c.id)
          FROM c WHERE c.id IS NOT NULL)
    SELECT count(*) FROM c WHERE id IS NOT NULL"
);

async fn count_spaces(pool: &SqlitePool) -> Result<usize> {
    let n: i64 = COUNT_SPACES_SQL
        .query_scalar()
        .fetch_one(pool)
        .await
        .context("count spaces")?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Every `(id, payload)` of one table.
async fn rows(
    pool: &SqlitePool,
    table: &'static str,
    unparsed: &mut Vec<Unparsed>,
) -> Result<Vec<(String, Value)>> {
    // Audited: `table` is one of the store's own names.
    let sql = Sql::dynamic(
        sql_id!("google_chat_render.list_payloads"),
        format!("SELECT id, json(payload) FROM {table} WHERE payload IS NOT NULL ORDER BY id"),
    );
    let raw: Vec<(String, String)> = sql
        .query_as()
        .fetch_all(pool)
        .await
        .with_context(|| format!("read {table}"))?;
    let mut out = Vec::with_capacity(raw.len());
    for (id, payload) in raw {
        match serde_json::from_str::<Value>(&payload) {
            Ok(v) => out.push((id, v)),
            Err(_) => unparsed.push(Unparsed::new(table, &id, &payload)),
        }
    }
    Ok(out)
}

pub fn text(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

async fn shared(pool: &SqlitePool, unparsed: &mut Vec<Unparsed>) -> Result<Shared> {
    let account = datalib_etl::account::load(pool)
        .await?
        .map(|(user, v)| Account {
            user,
            email: text(&v, "/email"),
            name: text(&v, "/name"),
        });
    let mut out = Shared {
        account,
        ..Shared::default()
    };
    for (id, v) in rows(pool, SPACES, unparsed).await? {
        let direct = text(&v, "/spaceType").as_deref() == Some("DIRECT_MESSAGE")
            || text(&v, "/type").as_deref() == Some("DM");
        let space = Space {
            name: id.clone(),
            display: text(&v, "/displayName"),
            direct,
        };
        out.spaces.insert(id, space);
    }
    for (id, v) in rows(pool, MEMBERS, unparsed).await? {
        let Some(space) = id.split("/members/").next().filter(|s| *s != id) else {
            continue;
        };
        let Some(user) = text(&v, "/member/name") else {
            continue;
        };
        let member = Member {
            id: id.clone(),
            user,
            display: text(&v, "/member/displayName"),
            email: text(&v, "/member/email"),
        };
        out.members
            .entry(space.to_string())
            .or_default()
            .push(member);
    }
    for (id, v) in rows(pool, USERS, unparsed).await? {
        out.users.extend(text(&v, "/displayName").map(|n| (id, n)));
    }
    out.index_people();
    Ok(out)
}

impl Store {
    /// The spaces to render, `page` at a time.
    pub fn pages(&self, page: usize) -> RenderUnitPages {
        match &self.render {
            None => RenderUnitPages::walk(UNIT_KEY, page),
            Some(ids) => RenderUnitPages::listed(ids.iter().cloned(), page),
        }
    }

    /// The next page's spaces, and, on a narrowed run, every one it looked
    /// at.
    pub fn next_page(&self, pages: &mut RenderUnitPages) -> Result<Option<Page<Conversation>>> {
        block_on(async {
            let pool = self.reader.pool();
            let Some(keys) = pages.next(pool).await? else {
                return Ok(None);
            };
            let mut unparsed = Vec::new();
            let conversations = load(pool, &keys, &mut unparsed).await?;
            Ok(Some(Page {
                conversations,
                looked_at: match self.render {
                    None => Vec::new(),
                    Some(_) => keys,
                },
                unparsed,
            }))
        })
    }

    /// Copies of `batch` with their files' blobs loaded.
    pub fn load_blobs(&self, batch: &[&Conversation]) -> Result<Vec<Conversation>> {
        block_on(async {
            let mut out: Vec<Conversation> = batch.iter().map(|c| (*c).clone()).collect();
            let refs = out.iter().enumerate().map(|(i, c)| {
                let files: Vec<String> = c
                    .messages
                    .iter()
                    .flat_map(|m| uploaded_files(&m.raw))
                    .map(String::from)
                    .collect();
                (i, files)
            });
            let mut blobs = BlobBundle::load_many(
                self.reader.pool(),
                self.cas.as_ref(),
                ATTACHMENTS_PROJECTION_SQL,
                refs,
            )
            .await?;
            for (i, c) in out.iter_mut().enumerate() {
                if let Some(b) = blobs.remove(&i) {
                    c.blobs = b;
                }
            }
            Ok(out)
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

async fn load(
    pool: &SqlitePool,
    keys: &[String],
    unparsed: &mut Vec<Unparsed>,
) -> Result<Vec<Conversation>> {
    let rows: Vec<(String, String, String)> = sql!(
        "google_chat_render.list_messages_of_spaces",
        "SELECT id, space, json(payload) FROM messages INDEXED BY messages_by_space \
         WHERE space IN (SELECT value FROM json_each(?)) AND payload IS NOT NULL \
         ORDER BY space, id"
    )
    .query_as()
    .bind(serde_json::to_string(keys)?)
    .fetch_all(pool)
    .await
    .context("read a page of spaces")?;
    let mut out: BTreeMap<String, (Vec<Message>, Inputs)> = BTreeMap::new();
    for (key, space, payload) in rows {
        let Ok(raw) = serde_json::from_str::<Value>(&payload) else {
            unparsed.push(Unparsed::new(MESSAGES, &key, &payload));
            continue;
        };
        let Some((_, created, _)) = split_message_key(&key) else {
            continue;
        };
        let (messages, inputs) = out.entry(space).or_default();
        inputs.read(MESSAGES, &key);
        for file in uploaded_files(&raw) {
            inputs.read(ATTACHMENTS, &GoogleChatAttachmentRow::pk_recipe(&key, file));
        }
        messages.push(Message { key, created, raw });
    }
    Ok(out
        .into_iter()
        .map(|(space, (messages, inputs))| Conversation {
            space,
            messages,
            blobs: BlobBundle::default(),
            inputs,
        })
        .collect())
}
