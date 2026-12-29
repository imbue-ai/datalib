//! For a source that keeps its rows by path: which files have gone from
//! the folder, and whether what was kept of each goes too or stays, marked.
//! `README.md` §"When a file is deleted".

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_source_common::WhenDeletedUpstream;
use datalib_sql::{sql_id, Sql};
use datalib_time::IsoOffsetTimestamp;
use sqlx::{Sqlite, SqlitePool, Transaction};

/// The path of each file, and the hash of its bytes.
pub type ByPath = BTreeMap<String, String>;

/// `table` has a row for each file that is gone and kept.
pub fn ddl(table: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {table} (
    id             TEXT PRIMARY KEY,
    blake3         TEXT NOT NULL,
    deleted_at_utc TEXT NOT NULL,
    tz_offset      TEXT NULL
)"
    )
}

/// What a scan does about the files that are gone.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settled {
    /// Gone since the last scan, and kept.
    pub mark: ByPath,
    /// In the folder again.
    pub unmark: Vec<String>,
    /// To take out of the store, whether marked before or not.
    pub delete: Vec<String>,
    /// How many are marked once this is done.
    pub kept: usize,
}

impl Settled {
    pub fn is_empty(&self) -> bool {
        self.mark.is_empty() && self.unmark.is_empty() && self.delete.is_empty()
    }
}

/// `marked` are the files kept so far, `there` those in the folder now, and
/// `gone` those a scan that saw all of it did not find: `None` for one that
/// did not, which can say only what has come back. Bytes that are in the
/// folder under another path were moved, not deleted.
pub fn settle(
    marked: ByPath,
    there: &HashMap<String, String>,
    gone: Option<ByPath>,
    when: WhenDeletedUpstream,
) -> Settled {
    let (back, still): (ByPath, ByPath) = marked
        .into_iter()
        .partition(|(path, _)| there.contains_key(path));
    let mut settled = Settled {
        unmark: back.into_keys().collect(),
        ..Settled::default()
    };
    let Some(gone) = gone else {
        settled.kept = still.len();
        return settled;
    };
    let in_folder: HashSet<&str> = there.values().map(String::as_str).collect();
    let stays = |hash: &str| when.keeps() && !in_folder.contains(hash);
    for (path, hash) in &still {
        match stays(hash) {
            true => settled.kept += 1,
            false => settled.delete.push(path.clone()),
        }
    }
    for (path, hash) in gone {
        if still.contains_key(&path) || there.contains_key(&path) {
            continue;
        }
        match stays(&hash) {
            true => {
                settled.kept += 1;
                settled.mark.insert(path, hash);
            }
            false => settled.delete.push(path),
        }
    }
    settled
}

// Audited, for both statements below: `table` is a literal at every caller,
// and each value is bound.

pub async fn load(pool: &SqlitePool, table: &'static str) -> Result<ByPath> {
    let rows: Vec<(String, String)> = Sql::dynamic(
        sql_id!("etl.files.deleted_files.list"),
        format!("SELECT id, blake3 FROM {table}"),
    )
    .query_as()
    .fetch_all(pool)
    .await
    .with_context(|| format!("load {table}"))?;
    Ok(rows.into_iter().collect())
}

/// Write the marks, in the transaction that deletes the rows of
/// `settled.delete`.
pub async fn write(
    tx: &mut Transaction<'_, Sqlite>,
    table: &'static str,
    settled: &Settled,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    let unmarked: Vec<&String> = settled.unmark.iter().chain(&settled.delete).collect();
    if !unmarked.is_empty() {
        Sql::dynamic(
            sql_id!("etl.files.deleted_files.delete"),
            format!("DELETE FROM {table} WHERE id IN (SELECT value FROM json_each(?))"),
        )
        .query()
        .bind(serde_json::to_string(&unmarked)?)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("unmark files in {table}"))?;
    }
    if !settled.mark.is_empty() {
        let (at, tz_offset) = now.to_utc_and_offset();
        Sql::dynamic(
            sql_id!("etl.files.deleted_files.write"),
            format!(
                "INSERT INTO {table} (id, blake3, deleted_at_utc, tz_offset)
                 SELECT key, value, ?, ? FROM json_each(?)"
            ),
        )
        .query()
        .bind(at)
        .bind(tz_offset)
        .bind(serde_json::to_string(&settled.mark)?)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("mark files in {table}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use WhenDeletedUpstream::{DeleteLocalCopy, KeepLocalCopy};

    fn by_path<T: FromIterator<(String, String)>>(files: &[(&str, &str)]) -> T {
        let files = files.iter();
        files.map(|(p, h)| (p.to_string(), h.to_string())).collect()
    }

    #[test]
    fn a_file_that_goes_is_deleted_or_kept_as_asked() {
        let there = by_path(&[("log.md", "a")]);
        let gone = || Some(by_path(&[("spot.md", "b")]));
        let deleted = settle(ByPath::new(), &there, gone(), DeleteLocalCopy);
        assert_eq!(deleted.delete, ["spot.md"]);
        assert_eq!((deleted.mark.len(), deleted.kept), (0, 0));

        let kept = settle(ByPath::new(), &there, gone(), KeepLocalCopy);
        assert_eq!(kept.mark, by_path(&[("spot.md", "b")]));
        assert_eq!((kept.delete.len(), kept.kept), (0, 1));
    }

    #[test]
    fn a_file_that_moved_is_not_a_deleted_one() {
        let there = by_path(&[("Crew/spot.md", "b")]);
        let gone = Some(by_path(&[("spot.md", "b")]));
        let settled = settle(ByPath::new(), &there, gone, KeepLocalCopy);
        assert_eq!(settled.delete, ["spot.md"]);
        assert!(settled.mark.is_empty());
        // Nor one put back under another name later.
        let marked = by_path(&[("spot.md", "b")]);
        let settled = settle(marked, &there, Some(ByPath::new()), KeepLocalCopy);
        assert_eq!((settled.delete, settled.kept), (vec!["spot.md".into()], 0));
    }

    /// A kept file is marked once, whatever the scans after it say, until it
    /// is back or the setting is.
    #[test]
    fn a_mark_stays_until_the_file_or_the_setting_is_back() {
        let marked = || by_path::<ByPath>(&[("spot.md", "b")]);
        let nothing = HashMap::new();
        let again = settle(marked(), &nothing, Some(marked()), KeepLocalCopy);
        assert!(again.is_empty(), "{again:?}");
        assert_eq!(again.kept, 1);

        let there = by_path(&[("spot.md", "rewritten")]);
        let back = settle(marked(), &there, Some(ByPath::new()), KeepLocalCopy);
        assert_eq!((back.unmark, back.kept), (vec!["spot.md".into()], 0));

        let off = settle(marked(), &nothing, Some(ByPath::new()), DeleteLocalCopy);
        assert_eq!(off.delete, ["spot.md"]);
    }

    #[test]
    fn a_scan_that_did_not_see_everything_deletes_nothing() {
        let marked = by_path(&[("spot.md", "b"), ("log.md", "a")]);
        let there = by_path(&[("log.md", "a")]);
        let settled = settle(marked, &there, None, DeleteLocalCopy);
        assert_eq!((settled.unmark, settled.kept), (vec!["log.md".into()], 1));
        assert!(settled.delete.is_empty());
    }
}
