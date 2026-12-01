//! The raw store open for one render: the account, read whole, and the
//! meetings a page at a time, each page's meetings and transcripts in one
//! query apiece.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::step_of_store as blob_step_of;
use datalib_etl::doltlite_raw::{scan_render_units, DiffScanSpec};
use datalib_etl_chat_common::Page;
use datalib_etl_granola::ingest::schema_raw::{ACCOUNT, ACCOUNT_ROW, MEETINGS, TRANSCRIPTS};
use datalib_etl_granola::ingest::{db_path_for, RawDb};
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::pages::{block_on, KeyColumn, RenderUnitPages};
use datalib_etl_render::processor::Unparsed;
use datalib_sql::{sql, Sql};
use serde_json::Value;
use sqlx::SqlitePool;

use crate::ids;

const UNIT_KEY: KeyColumn = KeyColumn {
    table: MEETINGS.table,
    column: "id",
};

/// The meetings whose row or transcript changed. A meeting and its
/// transcript share the meeting's id.
const CHANGED_SQL: &str = "
    SELECT DISTINCT id FROM (
        SELECT coalesce(to_id, from_id) AS id
          FROM dolt_diff_meetings
         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
        UNION
        SELECT coalesce(to_id, from_id) AS id
          FROM dolt_diff_transcripts
         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged')
     WHERE id IS NOT NULL";

/// Every document names the account it was copied as.
const ACCOUNT_CHANGED_SQL: &str = "
    SELECT 1 FROM dolt_diff_account
     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' LIMIT 1";

const MEETING_IDS_SQL: Sql = sql!(
    "granola_render.list_meeting_ids",
    "SELECT id FROM meetings ORDER BY id"
);

/// One meeting as the store holds it.
#[derive(Debug, Clone)]
pub struct Held {
    pub id: String,
    pub meeting: Value,
    pub transcript: Option<Value>,
}

pub struct Store {
    db: RawDb,
    /// The step whose tree this store is in.
    pub blob_step: String,
    /// The address the account signs in as, from `get_account_info`.
    pub account: Option<String>,
    /// The meetings to render, by id, or `None` for every one.
    pub render: Option<HashSet<String>>,
    pub new_head: Option<String>,
    pub meetings: usize,
    pub unparsed: Vec<Unparsed>,
}

/// The store under `path`, open at the driver's commit. `None` when there
/// is none, or nothing is committed in it.
pub fn open(path: &Path, source_id: &str, range: RawRange<'_>) -> Result<Option<Store>> {
    let db_path = db_path_for(path);
    if !db_path.exists() {
        return Ok(None);
    }
    block_on(open_async(&db_path, source_id, range))
}

async fn open_async(db_path: &Path, source_id: &str, range: RawRange<'_>) -> Result<Option<Store>> {
    let Some(db) = RawDb::open_reader(db_path, range.pin)
        .await
        .with_context(|| format!("open granola doltlite for render {}", db_path.display()))?
    else {
        return Ok(None);
    };
    match prepare(&db, source_id, range).await {
        Ok(parts) => Ok(Some(parts.into_store(db, blob_step_of(db_path)))),
        Err(e) => {
            db.close().await;
            Err(e)
        }
    }
}

struct Parts {
    account: Option<String>,
    render: Option<HashSet<String>>,
    new_head: Option<String>,
    meetings: usize,
    unparsed: Vec<Unparsed>,
}

impl Parts {
    fn into_store(self, db: RawDb, blob_step: String) -> Store {
        Store {
            db,
            blob_step,
            account: self.account,
            render: self.render,
            new_head: self.new_head,
            meetings: self.meetings,
            unparsed: self.unparsed,
        }
    }
}

async fn prepare(db: &RawDb, source_id: &str, range: RawRange<'_>) -> Result<Parts> {
    let pool = db.pool();
    let pin = db
        .pin()
        .expect("open_reader returns a pinned handle")
        .clone();
    let scan = scan_render_units(
        pool,
        range.cursor,
        &pin,
        &DiffScanSpec {
            fanout_query: Some(ACCOUNT_CHANGED_SQL),
            render_unit_query: CHANGED_SQL,
        },
    )
    .await?;
    let all: Vec<String> = MEETING_IDS_SQL
        .query_scalar()
        .fetch_all(pool)
        .await
        .context("list meetings")?;
    // Every one there is, and those there no longer are: each has to be
    // looked at for its document to go.
    let forward = match (scan.render, scan.changed_render_units) {
        (Some(render), _) => Some(render),
        (None, Some(changed)) => Some(all.iter().cloned().chain(changed).collect()),
        (None, None) => None,
    };
    // The driver names a stale meeting by its document's id.
    let by_uuid: BTreeMap<String, String> = match (&range.stale, &forward) {
        (Some(_), Some(_)) => all
            .iter()
            .map(|id| (ids::meeting(source_id, id).uuid, id.clone()))
            .collect(),
        _ => BTreeMap::new(),
    };
    let narrowed = range.narrow_by(forward.as_ref(), |uuid| by_uuid.get(uuid).cloned());
    let mut unparsed = Vec::new();
    let account = account(pool, &mut unparsed).await?;
    let meetings = narrowed.render.as_ref().map_or(all.len(), HashSet::len);
    Ok(Parts {
        account,
        render: narrowed.render,
        new_head: scan.new_head,
        meetings,
        unparsed,
    })
}

async fn account(pool: &SqlitePool, unparsed: &mut Vec<Unparsed>) -> Result<Option<String>> {
    let payload: Option<Option<String>> = sql!(
        "granola_render.read_account_payload",
        "SELECT json(payload) FROM account WHERE id = ?"
    )
    .query_scalar()
    .bind(ACCOUNT_ROW)
    .fetch_optional(pool)
    .await
    .context("read the account")?;
    let Some(payload) = payload.flatten() else {
        return Ok(None);
    };
    match serde_json::from_str::<Value>(&payload) {
        Ok(v) => Ok(v.get("email").and_then(Value::as_str).map(String::from)),
        Err(_) => {
            unparsed.push(Unparsed::new(ACCOUNT.table, ACCOUNT_ROW, &payload));
            Ok(None)
        }
    }
}

impl Store {
    /// The meetings to render, `page` at a time.
    pub fn pages(&self, page: usize) -> RenderUnitPages {
        match &self.render {
            None => RenderUnitPages::walk(UNIT_KEY, page),
            Some(ids) => RenderUnitPages::listed(ids.iter().cloned(), page),
        }
    }

    /// The next page's meetings, and, on a narrowed run, every one it
    /// looked at, by meeting id.
    pub fn next_page(&self, pages: &mut RenderUnitPages) -> Result<Option<Page<Held>>> {
        block_on(async {
            let pool = self.db.pool();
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

    pub fn close(self) {
        block_on(self.db.close())
    }
}

/// `keys`' meetings, each with its transcript where the store holds one.
/// A key no meeting row holds any more comes back as nothing.
async fn load(
    pool: &SqlitePool,
    keys: &[String],
    unparsed: &mut Vec<Unparsed>,
) -> Result<Vec<Held>> {
    let keys_json = serde_json::to_string(keys)?;
    let meetings: Vec<(String, String)> = sql!(
        "granola_render.list_meetings_of_page",
        "SELECT id, json(payload) FROM meetings \
         WHERE id IN (SELECT value FROM json_each(?)) AND payload IS NOT NULL ORDER BY id"
    )
    .query_as()
    .bind(&keys_json)
    .fetch_all(pool)
    .await
    .context("read a page of meetings")?;
    let transcripts: Vec<(String, String)> = sql!(
        "granola_render.list_transcripts_of_page",
        "SELECT id, json(payload) FROM transcripts \
         WHERE id IN (SELECT value FROM json_each(?)) AND payload IS NOT NULL ORDER BY id"
    )
    .query_as()
    .bind(&keys_json)
    .fetch_all(pool)
    .await
    .context("read a page of transcripts")?;
    let mut transcripts: BTreeMap<String, Value> = transcripts
        .into_iter()
        .filter_map(|(id, payload)| match serde_json::from_str(&payload) {
            Ok(v) => Some((id, v)),
            Err(_) => {
                unparsed.push(Unparsed::new(TRANSCRIPTS.table, &id, &payload));
                None
            }
        })
        .collect();
    let mut out = Vec::with_capacity(meetings.len());
    for (id, payload) in meetings {
        let Ok(meeting) = serde_json::from_str::<Value>(&payload) else {
            unparsed.push(Unparsed::new(MEETINGS.table, &id, &payload));
            continue;
        };
        let transcript = transcripts.remove(&id);
        out.push(Held {
            id,
            meeting,
            transcript,
        });
    }
    Ok(out)
}
