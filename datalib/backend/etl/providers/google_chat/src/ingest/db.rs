//! The doltlite raw store, and the one way each kind of record is
//! written into it.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::bulk::{bulk_upsert_first_seen_in_tx, bulk_upsert_in_tx, BulkUpsertable};
use datalib_etl::doltlite_raw::{self as dr, WirePayload};
use datalib_etl::key_range::prefix_end;
use datalib_etl::sweep::Sweeps;
use datalib_time::IsoOffsetTimestamp;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use super::schema_raw::*;
use super::times;
use datalib_sql::sql;

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

type Tx<'a> = Transaction<'a, Sqlite>;

pub fn name_of(record: &Value) -> Option<&str> {
    record.get("name")?.as_str().filter(|s| !s.is_empty())
}

/// How a write stamps the sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stamp {
    /// Read for the first time: stamp the fetch.
    Fetched,
    /// A record the answer carries whether or not it changed: stamp the
    /// first time only, so an unchanged one commits nothing.
    FirstSeen,
}

struct Split {
    id: String,
    payload: String,
    volatile: Option<Value>,
}

fn split(id: String, record: &Value, by: fn(&Value) -> (Value, Option<Value>)) -> Result<Split> {
    let (base, volatile) = by(record);
    let payload = serde_json::to_string(&base).with_context(|| format!("serialize {id}"))?;
    Ok(Split {
        id,
        payload,
        volatile,
    })
}

/// The content of `rows`, then what each gave up to its sidecar, merged
/// onto what is there.
async fn write<T: BulkUpsertable>(
    tx: &mut Tx<'_>,
    rows: &[T],
    volatile: &[(String, Value)],
    stamp: Stamp,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    match stamp {
        Stamp::Fetched => bulk_upsert_in_tx(tx, rows, now).await?,
        Stamp::FirstSeen => bulk_upsert_first_seen_in_tx(tx, rows, now).await?,
    }
    let pairs: Vec<(&str, &Value)> = volatile.iter().map(|(id, v)| (id.as_str(), v)).collect();
    dr::merge_volatile_payloads_in_tx(tx, T::TABLE, &pairs).await
}

pub async fn write_spaces(
    tx: &mut Tx<'_>,
    spaces: &[&Value],
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    let mut rows = Vec::with_capacity(spaces.len());
    let mut volatile = Vec::new();
    for space in spaces {
        let Some(name) = name_of(space) else { continue };
        let s = split(name.to_string(), space, split_space)?;
        volatile.extend(s.volatile.map(|v| (s.id.clone(), v)));
        rows.push(SpaceRow {
            id_and_payload: WirePayload {
                id: s.id,
                payload: s.payload,
            },
        });
    }
    write(tx, &rows, &volatile, Stamp::FirstSeen, now).await
}

/// The latchkey account the download signs in as, by its name: the
/// address that signed in, for a browser sign-in.
pub async fn write_account(tx: &mut Tx<'_>, name: &str, now: &IsoOffsetTimestamp) -> Result<()> {
    let payload = serde_json::json!({ "latchkey_account": name });
    datalib_etl::account::write(tx, name, &payload, None, now).await
}

/// Everyone `messages` name as their sender.
pub async fn write_users(
    tx: &mut Tx<'_>,
    people: &[&Value],
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    let mut rows = Vec::with_capacity(people.len());
    let mut volatile = Vec::new();
    for person in people {
        let Some(name) = name_of(person) else {
            continue;
        };
        let s = split(name.to_string(), person, split_user)?;
        volatile.extend(s.volatile.map(|v| (s.id.clone(), v)));
        rows.push(UserRow {
            id_and_payload: WirePayload {
                id: s.id,
                payload: s.payload,
            },
        });
    }
    write(tx, &rows, &volatile, Stamp::FirstSeen, now).await
}

/// A space's members, as one whole listing: the ones it no longer lists
/// are deleted.
pub async fn replace_members(
    tx: &mut Tx<'_>,
    space: &str,
    members: &[Value],
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    let mut rows = Vec::with_capacity(members.len());
    let mut volatile = Vec::new();
    for member in members {
        let Some(name) = name_of(member) else {
            continue;
        };
        let s = split(name.to_string(), member, split_member)?;
        volatile.extend(s.volatile.map(|v| (s.id.clone(), v)));
        let user = member
            .pointer("/member/name")
            .and_then(Value::as_str)
            .map(String::from);
        rows.push(MemberRow {
            id_and_payload: WirePayload {
                id: s.id,
                payload: s.payload,
            },
            space: space.to_string(),
            user,
        });
    }
    let listed: Vec<&str> = rows.iter().map(|r| r.id_and_payload.id.as_str()).collect();
    let listed = serde_json::to_string(&listed)?;
    for sql in [
        sql!(
            "google_chat.replace_members.delete_members_bookkeeping",
            "DELETE FROM members_bookkeeping WHERE id IN (SELECT id FROM members INDEXED BY members_by_space \
             WHERE space = ?1 AND id NOT IN (SELECT value FROM json_each(?2)))"
        ),
        sql!(
            "google_chat.replace_members.delete_members",
            "DELETE FROM members INDEXED BY members_by_space WHERE space = ?1 AND id NOT IN (SELECT value FROM json_each(?2))"
        ),
    ] {
        sql.query()
            .bind(space)
            .bind(&listed)
            .execute(&mut **tx)
            .await
            .context("drop the members a space no longer has")?;
    }
    write(tx, &rows, &volatile, Stamp::FirstSeen, now).await
}

/// The key a stored message has, from what Google says of it.
pub fn key_of(message: &Value) -> Option<String> {
    let name = name_of(message)?;
    let space = space_of(name)?;
    let id = message_id(name)?;
    Some(message_key(space, times::create_time(message)?, id))
}

/// Messages, with an edge for each file a person uploaded to them, and
/// their senders.
pub async fn write_messages(
    tx: &mut Tx<'_>,
    messages: &[&Value],
    stamp: Stamp,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    let mut rows = Vec::with_capacity(messages.len());
    let mut volatile = Vec::new();
    let mut edges: Vec<(String, String, String)> = Vec::new();
    let mut senders: BTreeMap<&str, &Value> = BTreeMap::new();
    for message in messages {
        let (Some(key), Some(name)) = (key_of(message), name_of(message)) else {
            continue;
        };
        let space = space_of(name).unwrap_or_default().to_string();
        let s = split(key, message, split_message)?;
        for resource in uploaded_files(message) {
            edges.push((
                GoogleChatAttachmentRow::pk_recipe(&s.id, resource),
                s.id.clone(),
                resource.to_string(),
            ));
        }
        if let Some(sender) = message.get("sender") {
            senders.extend(name_of(sender).map(|n| (n, sender)));
        }
        volatile.extend(s.volatile.map(|v| (s.id.clone(), v)));
        rows.push(MessageRow {
            id_and_payload: WirePayload {
                id: s.id,
                payload: s.payload,
            },
            space,
            name: name.to_string(),
        });
    }
    let senders: Vec<&Value> = senders.into_values().collect();
    write_users(tx, &senders, now).await?;
    write(tx, &rows, &volatile, stamp, now).await?;
    for (id, owner, resource) in &edges {
        sql!(
            "google_chat.insert_attachment_edge",
            "INSERT INTO google_chat_attachments (id, owner_id, name) \
             VALUES (?, ?, ?) ON CONFLICT(id) DO NOTHING"
        )
        .query()
        .bind(id)
        .bind(owner)
        .bind(resource)
        .execute(&mut **tx)
        .await
        .context("write a file's edge")?;
    }
    Ok(())
}

/// The `attachmentDataRef.resourceName` of each file a person uploaded
/// to `message`; a Drive file it links has none.
pub fn uploaded_files(message: &Value) -> Vec<&str> {
    message
        .get("attachment")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| a.pointer("/attachmentDataRef/resourceName")?.as_str())
        .filter(|r| !r.is_empty())
        .collect()
}

/// Deletes the stored messages of `space` made from `lo` up to, not
/// including, `below` whose keys are not among `seen`; their edges go
/// with them. How many went.
pub async fn prune_messages(
    tx: &mut Tx<'_>,
    space: &str,
    lo: u64,
    below: Option<u64>,
    seen: &[String],
) -> Result<usize> {
    let lo = message_key_floor(space, lo);
    let end = match below {
        Some(b) => message_key_floor(space, b),
        None => prefix_end(&format!("{space}#")).context("a space's key range")?,
    };
    let gone: Vec<String> = sql!(
        "google_chat.list_messages_gone_upstream",
        "SELECT id FROM messages WHERE id >= ? AND id < ? \
         AND id NOT IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(&lo)
    .bind(&end)
    .bind(serde_json::to_string(seen)?)
    .fetch_all(&mut **tx)
    .await
    .context("find the messages deleted upstream")?;
    delete_messages(tx, &gone).await?;
    Ok(gone.len())
}

/// Deletes the stored message named `name` (`spaces/…/messages/…`), its
/// edges with it. Whether there was one.
pub async fn delete_message_named(tx: &mut Tx<'_>, name: &str) -> Result<bool> {
    let keys: Vec<String> = sql!(
        "google_chat.find_message_by_name",
        "SELECT id FROM messages INDEXED BY messages_by_name WHERE name = ?"
    )
    .query_scalar()
    .bind(name)
    .fetch_all(&mut **tx)
    .await
    .context("find a deleted message")?;
    delete_messages(tx, &keys).await?;
    Ok(!keys.is_empty())
}

async fn delete_messages(tx: &mut Tx<'_>, keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let json = serde_json::to_string(keys)?;
    for sql in [
        sql!(
            "google_chat.delete_messages.delete_attachments_bookkeeping",
            "DELETE FROM google_chat_attachments_bookkeeping WHERE id IN (SELECT id FROM \
             google_chat_attachments WHERE owner_id IN (SELECT value FROM json_each(?)))"
        ),
        sql!(
            "google_chat.delete_messages.delete_attachments",
            "DELETE FROM google_chat_attachments \
             WHERE owner_id IN (SELECT value FROM json_each(?))"
        ),
        sql!(
            "google_chat.delete_messages.delete_messages_bookkeeping",
            "DELETE FROM messages_bookkeeping WHERE id IN (SELECT value FROM json_each(?))"
        ),
        sql!(
            "google_chat.delete_messages.delete_messages",
            "DELETE FROM messages WHERE id IN (SELECT value FROM json_each(?))"
        ),
    ] {
        sql.query()
            .bind(&json)
            .execute(&mut **tx)
            .await
            .context("delete what was deleted upstream")?;
    }
    datalib_etl::download_problems::delete_record_problems(tx, MESSAGES, keys).await?;
    Ok(())
}

/// A file owed: the message that carries it, and its resource name.
#[derive(Debug, Clone)]
pub struct OwedFile {
    pub resource_name: String,
    /// The attachment as its message has it.
    pub attachment: Value,
}

#[derive(sqlx::FromRow)]
struct OwedRow {
    id: String,
    name: String,
    payload: Option<String>,
}

/// The edges with no bytes: those of `message_keys`, or every one.
pub async fn owed_files(
    tx: &mut Tx<'_>,
    message_keys: Option<&[String]>,
) -> Result<BTreeMap<String, OwedFile>> {
    let rows: Vec<OwedRow> = match message_keys {
        None => {
            sql!(
                "google_chat.list_owed_files",
                "SELECT a.id, a.name, json(m.payload) AS payload \
                 FROM google_chat_attachments a INDEXED BY google_chat_attachments_owed \
                 LEFT JOIN messages m ON m.id = a.owner_id \
                 WHERE a.blake3 IS NULL"
            )
            .query_as()
            .fetch_all(&mut **tx)
            .await
        }
        Some(keys) => {
            sql!(
                "google_chat.list_owed_files_of_messages",
                "SELECT a.id, a.name, json(m.payload) AS payload \
                 FROM google_chat_attachments a INDEXED BY google_chat_attachments_owed \
                 LEFT JOIN messages m ON m.id = a.owner_id \
                 WHERE a.blake3 IS NULL AND a.owner_id IN (SELECT value FROM json_each(?1))"
            )
            .query_as()
            .bind(serde_json::to_string(keys)?)
            .fetch_all(&mut **tx)
            .await
        }
    }
    .context("list the files with no bytes")?;
    let mut out = BTreeMap::new();
    for row in rows {
        let message: Value = row
            .payload
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or(Value::Null);
        let attachment = message
            .get("attachment")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|a| {
                a.pointer("/attachmentDataRef/resourceName")
                    .and_then(Value::as_str)
                    == Some(row.name.as_str())
            })
            .cloned()
            .unwrap_or(Value::Null);
        out.insert(
            row.id,
            OwedFile {
                resource_name: row.name,
                attachment,
            },
        );
    }
    Ok(out)
}

/// `resource name → blake3` of every file held, under any message.
pub async fn held_files(tx: &mut Tx<'_>) -> Result<HashMap<String, String>> {
    let rows: Vec<(String, String)> = sql!(
        "google_chat.list_held_files",
        "SELECT name, MAX(blake3) FROM google_chat_attachments \
         WHERE blake3 IS NOT NULL GROUP BY name"
    )
    .query_as()
    .fetch_all(&mut **tx)
    .await
    .context("list the files held")?;
    Ok(rows.into_iter().collect())
}

pub const SWEEPS: Sweeps = Sweeps::new("google_chat");
