//! What the person has read or muted, in the one shape every source with
//! read state shares: a narrow `read_marks` table in its raw store. Narrow
//! because a mark changes often and on its own, and a row is stored whole
//! (docs/dev/doltlite.md §"What a write costs"). A table of its own and
//! not a sidecar, because a mark is something a reader must see: a change
//! to it moves the store's version (`doltlite_raw::moves_version`).
//!
//! A source whose raw store is a straight copy of an app's database
//! (Apple Messages, WhatsApp) keeps its marks where the app keeps them.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use datalib_etl_macros::RawTable;
use datalib_sql::sql;
use sqlx::{Sqlite, SqlitePool, Transaction};

pub const TABLE: &str = "read_marks";

/// One mark: on a conversation or thread, the last item read
/// (`read_through`); on one item, whether it was read (`read`). Exactly
/// one of the two is set. `muted` says whether the person muted the item,
/// NULL where the source has not said.
#[derive(Debug, Clone, PartialEq, Eq, RawTable)]
#[raw_table(
    table = "read_marks",
    check = "(read_through IS NULL) <> (read IS NULL)"
)]
pub struct ReadMarkRow {
    /// What the mark is on, in the source's own key space.
    pub id: String,
    pub read_through: Option<String>,
    pub read: Option<i64>,
    pub muted: Option<i64>,
}

impl ReadMarkRow {
    pub fn through(id: impl Into<String>, last_read: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            read_through: Some(last_read.into()),
            read: None,
            muted: None,
        }
    }

    pub fn read(id: impl Into<String>, read: bool) -> Self {
        Self {
            id: id.into(),
            read_through: None,
            read: Some(i64::from(read)),
            muted: None,
        }
    }

    pub fn with_muted(self, muted: Option<bool>) -> Self {
        Self {
            muted: muted.map(i64::from),
            ..self
        }
    }

    pub fn mark(&self) -> Option<ReadMark> {
        match (&self.read_through, self.read) {
            (Some(through), _) => Some(ReadMark::Through(through.clone())),
            (None, Some(read)) => Some(ReadMark::Read(read != 0)),
            (None, None) => None,
        }
    }
}

/// What a [`ReadMarkRow`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadMark {
    /// Everything up to and including this item has been read.
    Through(String),
    /// This one item has, or has not, been read.
    Read(bool),
}

/// Write `rows`, each replacing the mark stored for its id.
pub async fn write(tx: &mut Transaction<'_, Sqlite>, rows: &[ReadMarkRow]) -> Result<()> {
    crate::bulk::bulk_upsert_entity_in_tx(tx, rows)
        .await
        .context("write read_marks")
}

/// Delete the marks on `ids`: what they were on is gone, or upstream no
/// longer says.
pub async fn delete(tx: &mut Transaction<'_, Sqlite>, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let ids = serde_json::to_string(ids).context("serialize read mark ids")?;
    sql!(
        "etl.read_marks.delete_marks_by_ids",
        "DELETE FROM read_marks WHERE id IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(ids)
    .execute(&mut **tx)
    .await
    .context("delete read_marks")?;
    Ok(())
}

/// Every mark the store holds, by id.
pub async fn load(pool: &SqlitePool) -> Result<BTreeMap<String, ReadMark>> {
    let rows: Vec<(String, Option<String>, Option<i64>)> = sql!(
        "etl.read_marks.list_marks",
        "SELECT id, read_through, read FROM read_marks"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .context("load read_marks")?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, read_through, read)| {
            ReadMarkRow {
                id: id.clone(),
                read_through,
                read,
                muted: None,
            }
            .mark()
            .map(|m| (id, m))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doltlite_raw::open;

    #[tokio::test]
    async fn a_mark_is_the_last_written_until_it_is_deleted() {
        let td = tempfile::tempdir().unwrap();
        let ddl = ReadMarkRow::all_ddl();
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let path = td.path().join("entities.doltlite_db");
        let pool = open(&path, &ddl).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let first = [
            ReadMarkRow::through("C1", "1735689600.000100"),
            ReadMarkRow::read("m1", false),
            ReadMarkRow::read("m2", true),
        ];
        write(&mut tx, &first).await.unwrap();
        let then = [
            ReadMarkRow::through("C1", "1735689600.000200"),
            ReadMarkRow::read("m1", true),
        ];
        write(&mut tx, &then).await.unwrap();
        delete(&mut tx, &["m2".to_string()]).await.unwrap();
        tx.commit().await.unwrap();
        let through = ReadMark::Through("1735689600.000200".into());
        let held = [("C1", through), ("m1", ReadMark::Read(true))];
        let held = held.map(|(id, mark)| (id.to_string(), mark));
        assert_eq!(load(&pool).await.unwrap(), BTreeMap::from(held));
        pool.close().await;
    }
}
