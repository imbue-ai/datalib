//! How far a store made from a raw store has followed it: the commit it is
//! for, and all else it was made by. While those are what they were, only
//! what changed between two commits has to be looked at.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{bail, Context, Result};
use datalib_etl::doltlite_raw::{self, Reader as RawStore};
use datalib_sql::sql;
use datalib_store_meta::step_of;
use serde_json::Value;
use sqlx::SqliteConnection;

use crate::table::{Lacks, Table};

/// Of each raw table, its columns, each with its place in the key. Not their
/// types or their order, which a migrated table may declare otherwise.
pub type Shapes = BTreeMap<String, BTreeMap<String, i64>>;

/// The one row of `organize_raw_cursor`, for the raw store as it is now.
#[derive(Debug, Clone)]
pub struct Cursor {
    /// The raw store's file, by the step that writes it.
    raw_store: String,
    pub commit: String,
    /// All that decides what is made besides the raw rows.
    stamp: String,
}

impl Cursor {
    /// `params` are the settings, as JSON. The raw tables' shapes count too,
    /// since a row diff across a change to one is not to be relied on.
    pub fn at(
        raw: &RawStore,
        raw_db: &Path,
        version: u32,
        params: &str,
        shapes: &Shapes,
    ) -> Result<Self> {
        let file = raw_db.file_name().and_then(|f| f.to_str());
        let (step, file) = step_of(raw_db)
            .zip(file)
            .with_context(|| format!("{} is in no step's tree", raw_db.display()))?;
        let stamp = serde_json::json!({ "version": version, "params": params, "raw": shapes });
        Ok(Cursor {
            raw_store: format!("{step}/{file}"),
            commit: raw.pin().commit().to_string(),
            stamp: stamp.to_string(),
        })
    }

    /// The commit to look for changes since, or why everything is to be made.
    pub async fn goes_on_from(
        &self,
        conn: &mut SqliteConnection,
        raw: &RawStore,
    ) -> Result<std::result::Result<String, String>> {
        let last: Option<(String, String, String, String)> = sql!(
            "etl.organize.read_cursor",
            "SELECT raw_store, raw_commit, stamp, raw_tree FROM organize_raw_cursor"
        )
        .query_as()
        .fetch_optional(conn)
        .await?;
        let Some((raw_store, commit, stamp, tree)) = last else {
            return Ok(Err("there is no run to go on from".to_string()));
        };
        let last = Cursor {
            raw_store,
            commit,
            stamp,
        };
        if let Err(why) = self.follows(&last) {
            return Ok(Err(why));
        }
        let commit = last.commit;
        let found = doltlite_raw::resolve_commit(raw.pool(), &commit, Some(&tree)).await?;
        Ok(found.ok_or_else(|| format!("the raw store no longer has the commit {commit}")))
    }

    fn follows(&self, last: &Cursor) -> std::result::Result<(), String> {
        if last.raw_store != self.raw_store {
            return Err(format!("it was made from {}", last.raw_store));
        }
        if last.stamp != self.stamp {
            let differing = what_differs(&last.stamp, &self.stamp);
            return Err(format!("these changed: {differing}"));
        }
        Ok(())
    }

    /// In the transaction that writes, or owes, what the move changes.
    pub async fn write(&self, conn: &mut SqliteConnection, raw: &RawStore) -> Result<()> {
        sql!(
            "etl.organize.write_cursor",
            "INSERT OR REPLACE INTO organize_raw_cursor \
             (id, raw_store, raw_commit, raw_tree, stamp) VALUES (1, ?, ?, ?, ?)"
        )
        .query()
        .bind(&self.raw_store)
        .bind(&self.commit)
        .bind(doltlite_raw::tree_of(raw.pool(), &self.commit).await?)
        .bind(&self.stamp)
        .execute(conn)
        .await?;
        Ok(())
    }
}

/// The names of the facts two stamps give differently, those of the
/// settings among them; never a value, which may be private.
fn what_differs(was: &str, is: &str) -> String {
    let parse = |stamp: &str| serde_json::from_str::<Value>(stamp).unwrap_or_default();
    let (was, is) = (parse(was), parse(is));
    let differing = |was: &Value, is: &Value| -> Vec<String> {
        let keys = [was, is].into_iter().filter_map(Value::as_object);
        let keys: BTreeSet<&String> = keys.flat_map(|facts| facts.keys()).collect();
        let keys = keys.into_iter().filter(|k| was.get(k) != is.get(k));
        keys.cloned().collect()
    };
    let mut names = differing(&was, &is);
    if let Some(at) = names.iter().position(|name| name == "params") {
        let settings = |stamp: &Value| parse(stamp["params"].as_str().unwrap_or_default());
        names.splice(at..=at, differing(&settings(&was), &settings(&is)));
    }
    names.join(", ")
}

/// The columns of each of `raw` the store has, and which tables and columns
/// it is without.
pub async fn raw_shapes(
    store: &RawStore,
    raw: &[&'static Table],
    optional: &[&'static Table],
) -> Result<(Shapes, Lacks)> {
    let names: Vec<&str> = raw.iter().map(|t| t.name).collect();
    let found: Vec<(String, String, i64)> = sql!(
        "etl.organize.list_raw_columns",
        "SELECT t.value, c.name, c.pk FROM json_each(?) t, pragma_table_info(t.value) c"
    )
    .query_as()
    .bind(serde_json::to_string(&names)?)
    .fetch_all(store.pool())
    .await?;
    let mut shapes = Shapes::new();
    for (table, column, in_key) in found {
        shapes.entry(table).or_default().insert(column, in_key);
    }
    let optional: Vec<&str> = optional.iter().map(|t| t.name).collect();
    // One the download has never filled has none of them, and holds nothing.
    let mut needed = raw.iter().filter(|t| !optional.contains(&t.name));
    let never_filled = needed.all(|t| !shapes.contains_key(t.name));
    let mut lacks = Lacks::default();
    for Table {
        name,
        columns: used,
        ..
    } in raw
    {
        let Some(has) = shapes.get(*name) else {
            if !optional.contains(name) && !never_filled {
                bail!("the raw store has no table {name}");
            }
            lacks.tables.insert(name);
            continue;
        };
        for column in *used {
            let mut from = column.raw().into_iter();
            let Some(missing) = from.find(|c| !has.contains_key(*c)) else {
                continue;
            };
            if !column.optional {
                bail!("the raw store's {name} has no column {missing}");
            }
            lacks.columns.insert((name, column.name));
        }
    }
    Ok((shapes, lacks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_that_changed_is_named_and_its_value_is_not() {
        let stamp = |version: u32, params: &str| {
            serde_json::json!({ "version": version, "params": params, "raw": {} }).to_string()
        };
        let was = stamp(1, r#"{"only_labels":["Holodeck"],"layout":3}"#);
        let is = stamp(2, r#"{"only_labels":["Ten Forward"],"layout":3}"#);
        let went_on = |stamp: &str| {
            let of = |commit: &str, stamp: &str| Cursor {
                raw_store: "a/ingest/x".into(),
                commit: commit.into(),
                stamp: stamp.into(),
            };
            of("c2", stamp).follows(&of("c1", &was))
        };
        assert_eq!(went_on(&was), Ok(()));
        assert_eq!(
            went_on(&is),
            Err("these changed: only_labels, version".to_string())
        );
    }
}
