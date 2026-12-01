//! What a render reads from the `granola` raw store at its pin: the
//! account and every meeting whole, which are small; a transcript only
//! for a meeting that renders.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result};
use datalib_etl_granola::ingest::schema_raw::{ACCOUNT, ACCOUNT_ROW, MEETINGS, TRANSCRIPTS};
use datalib_etl_granola::ingest::RawDb;
use datalib_etl_render::inputs::{changed_rows, RawRange};
use datalib_sql::{sql, sql_id, Sql};
use serde_json::Value;
use sqlx::Row as _;

/// Every table a meeting's document reads.
const TABLES: [&str; 3] = [MEETINGS.table, TRANSCRIPTS.table, ACCOUNT.table];

#[derive(Debug, Default)]
pub struct Store {
    pub account: Option<Value>,
    pub meetings: BTreeMap<String, Value>,
    /// The meetings to render; `None` renders every one.
    pub render: Option<HashSet<String>>,
}

impl Store {
    pub fn renders(&self, meeting: &str) -> bool {
        self.render.as_ref().is_none_or(|r| r.contains(meeting))
    }

    pub fn account_email(&self) -> Option<&str> {
        self.account
            .as_ref()
            .and_then(|a| a.get("email"))
            .and_then(Value::as_str)
    }
}

async fn read(db: &RawDb, table: &str) -> Result<BTreeMap<String, Value>> {
    // Audited: `table` is one of this crate's `&'static str` table names.
    let sql = Sql::dynamic(
        sql_id!("granola_render.list_table_payloads"),
        format!("SELECT id, json(payload) AS payload FROM \"{table}\""),
    );
    let mut out = BTreeMap::new();
    for row in sql
        .query()
        .fetch_all(db.pool())
        .await
        .with_context(|| format!("read {table}"))?
    {
        let id: String = row.try_get("id")?;
        let Some(payload) = row.try_get::<Option<String>, _>("payload")? else {
            continue;
        };
        let value: Value = serde_json::from_str(&payload)
            .with_context(|| format!("{table} row {id} is not JSON"))?;
        out.insert(id, value);
    }
    Ok(out)
}

/// One meeting's transcript, when the store holds one.
pub async fn transcript(db: &RawDb, meeting: &str) -> Result<Option<Value>> {
    let payload: Option<Option<String>> = sql!(
        "granola_render.read_transcript_payload",
        "SELECT json(payload) FROM transcripts WHERE id = ?"
    )
    .query_scalar()
    .bind(meeting)
    .fetch_optional(db.pool())
    .await
    .with_context(|| format!("read the transcript of {meeting}"))?;
    payload
        .flatten()
        .map(|p| serde_json::from_str(&p).context("a transcripts row is not JSON"))
        .transpose()
}

pub async fn load(db: &RawDb, range: RawRange<'_>) -> Result<Store> {
    let pin = db.pin().expect("open_reader returns a pinned handle");
    let mut store = Store {
        account: read(db, ACCOUNT.table).await?.remove(ACCOUNT_ROW),
        meetings: read(db, MEETINGS.table).await?,
        render: None,
    };
    let changed = changed_rows(db.pool(), range, pin, &TABLES).await?;
    // Every document names the account, so a changed account renders
    // them all; a meeting and its transcript share the meeting's id.
    let forward = changed
        .filter(|by_table| by_table.get(ACCOUNT.table).is_none_or(HashSet::is_empty))
        .map(|by_table| {
            by_table
                .into_values()
                .flatten()
                .collect::<HashSet<String>>()
        });
    store.render = range.narrow(forward.as_ref());
    Ok(store)
}
