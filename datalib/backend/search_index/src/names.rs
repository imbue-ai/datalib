//! The names the index was drawn with, for a library that asks for them
//! (`params.resolve_names` on the index's step): by source, whoever its
//! records name by handle alone, and what the step called them. Kept here
//! so whatever draws the same text again later (an embed, a quote) draws
//! it with the same names, wherever the step got them.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use datalib_sql::sql;
use sqlx::SqliteExecutor;

use crate::store::Index;

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS indexed_names (
        source_id TEXT NOT NULL,
        handle TEXT NOT NULL,
        name TEXT NOT NULL,
        PRIMARY KEY (source_id, handle)
    ) WITHOUT ROWID";

/// Handles (`Handle::as_str`), each with the name it is drawn under. Empty
/// draws everyone by what their record says alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Names(BTreeMap<String, String>);

impl FromIterator<(String, String)> for Names {
    fn from_iter<T: IntoIterator<Item = (String, String)>>(named: T) -> Self {
        Names(named.into_iter().collect())
    }
}

impl Names {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, handle: &str) -> Option<&String> {
        self.0.get(handle)
    }

    /// These names, each as `theirs` has it where it has one.
    pub fn or_as(mut self, theirs: &Names) -> Self {
        for (handle, name) in &mut self.0 {
            if let Some(known) = theirs.get(handle) {
                name.clone_from(known);
            }
        }
        self
    }

    /// `None` for no names.
    pub(crate) fn hash(&self) -> Option<blake3::Hash> {
        if self.is_empty() {
            return None;
        }
        let mut hash = blake3::Hasher::new();
        for part in self.0.iter().flat_map(|(handle, name)| [handle, name]) {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        Some(hash.finalize())
    }
}

/// The names `source_id` was drawn with.
pub async fn names_of(db: impl SqliteExecutor<'_>, source_id: &str) -> Result<Names> {
    let named: Vec<(String, String)> = sql!(
        "search_index.names.list_names_of_source",
        "SELECT handle, name FROM indexed_names WHERE source_id = ?"
    )
    .query_as()
    .bind(source_id)
    .fetch_all(db)
    .await
    .context("read the names a source was indexed with")?;
    Ok(named.into_iter().collect())
}

impl Index {
    pub async fn names(&self, source_id: &str) -> Result<Names> {
        names_of(&self.pool, source_id).await
    }

    /// Puts `names` in place of the ones `source_id` had.
    pub async fn set_names(&self, source_id: &str, names: &Names) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sql!(
            "search_index.names.delete_names_of_source",
            "DELETE FROM indexed_names WHERE source_id = ?"
        )
        .query()
        .bind(source_id)
        .execute(&mut *tx)
        .await
        .context("delete the names a source was indexed with")?;
        sql!(
            "search_index.names.insert_names_of_source",
            "INSERT INTO indexed_names (source_id, handle, name) \
             SELECT ?1, value ->> 0, value ->> 1 FROM json_each(?2)"
        )
        .query()
        .bind(source_id)
        .bind(serde_json::to_string(&names.0.iter().collect::<Vec<_>>())?)
        .execute(&mut *tx)
        .await
        .context("write the names a source is indexed with")?;
        tx.commit().await.context("commit a source's names")
    }
}
