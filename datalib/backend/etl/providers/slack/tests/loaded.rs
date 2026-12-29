//! What a test reads of a Slack store: every message, user and channel in
//! it, and each conversation's read state put back together.

use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw as dr;
use datalib_etl_slack::ingest::RawDb;
use datalib_sql::test_sql;
use serde_json::Value;
use sqlx::Row;

pub struct LoadedMessage {
    pub channel_id: String,
    pub ts: String,
    pub payload: Value,
}

pub struct LoadedRaw {
    pub workspaces: Vec<Value>,
    pub users: Vec<Value>,
    pub channels: Vec<Value>,
    /// By conversation, then `ts`.
    pub messages: Vec<LoadedMessage>,
}

pub fn block_on_load_all(db_path: &Path) -> Result<LoadedRaw> {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(load_all(db_path)))
}

async fn load_all(db_path: &Path) -> Result<LoadedRaw> {
    let db = RawDb::open(db_path).await?;
    let rows: Vec<(String, String, String)> = test_sql!(
        "SELECT channel_id, ts, json(payload) FROM messages \
          WHERE payload IS NOT NULL ORDER BY channel_id, ts"
    )
    .query_as()
    .fetch_all(db.pool())
    .await?;
    let messages = rows.into_iter().map(|(channel_id, ts, payload)| {
        Ok(LoadedMessage {
            channel_id,
            ts,
            payload: serde_json::from_str(&payload)?,
        })
    });
    let loaded = LoadedRaw {
        workspaces: db.load_payloads("workspaces").await?,
        users: db.load_payloads("users").await?,
        channels: db.load_payloads("channels").await?,
        messages: messages.collect::<Result<_>>()?,
    };
    db.close().await;
    Ok(loaded)
}

/// Each conversation's read state with its volatile half and its read
/// mark laid back over it: the whole `client.counts` entry, keyed by
/// conversation id.
pub async fn read_states(db: &RawDb) -> Result<Vec<Value>> {
    let rows = test_sql!(
        "SELECT json(r.payload) AS payload, json(b.volatile_payload) AS volatile, \
                m.read_through AS last_read \
         FROM channel_read_states r \
         LEFT JOIN channel_read_states_bookkeeping b ON b.id = r.id \
         LEFT JOIN read_marks m ON m.id = r.id \
         WHERE r.payload IS NOT NULL ORDER BY r.id"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("select channel_read_states")?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let parse = |col: &str| -> Result<Option<Value>> {
            r.try_get::<Option<String>, _>(col)?
                .map(|s| {
                    serde_json::from_str::<Value>(&s)
                        .with_context(|| format!("channel_read_states {col} does not parse"))
                })
                .transpose()
        };
        let Some(base) = parse("payload")? else {
            continue;
        };
        let mut entry = match parse("volatile")? {
            Some(v) => dr::overlay(&base, &v),
            None => base,
        };
        let last_read: Option<String> = r.try_get("last_read")?;
        if let (Some(fields), Some(mark)) = (entry.as_object_mut(), last_read) {
            fields.insert("last_read".into(), Value::String(mark));
        }
        out.push(entry);
    }
    Ok(out)
}
