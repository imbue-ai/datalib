//! Whether two commits of doltlite stores hold the same content: the
//! tables whose rows are what a step made, compared row by row by
//! doltlite's own diff, with the bookkeeping a sync keeps about itself
//! left out. The two commits may be of one store or of two (README.md).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_sql::{sql, sql_id, Sql};
use datalib_store_dump::cell_value;

use crate::volatile::COMMIT_COLUMNS;
use serde_json::Value;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::{Column, Row, TypeInfo, ValueRef};

use datalib_dirtree_diff::store::{self as scratch, Commit};

/// Whole tables of bookkeeping that legitimately differ between two
/// syncs of the same data, so they are not content: the store's record
/// of itself, of its runs and cursors, of the spans a walk has looked at
/// (whose newest end is the run's clock) and when it last found nothing
/// newer, of the token each listed message was last named under (Gmail's
/// is account-wide, so any new mail restamps every row a re-list names),
/// of the files or scans a file-backed ingest has already been through,
/// and of the raw commit a store was rendered from. A store's
/// `problems` are compared on their own ([`keys_moved`], [`table_drift`]).
pub const NON_CONTENT_TABLES: &[&str] = &[
    "_datalib_meta",
    "sync_runs",
    "sync_scope_state",
    "coverage",
    "coverage_checked",
    "listed_messages",
    "problems",
    "ingested_files",
    "scan_meta",
    "media_scan_meta",
    "pdf_scan_meta",
    "gpx_scan_meta",
    "markdown_scan_meta",
    "render_cursor",
];

/// Stamps a store mints inside a content row, each a known leak: the
/// row reads as modified on every re-fetch, so a render that diffs the
/// raw store re-renders it every run. A `payload.<key>` entry names a
/// key inside the JSON payload. An entry is deleted when its stamp
/// moves to a bookkeeping sidecar or out of the payload; the check
/// then holds that table to the byte. Empty is the goal.
pub const KNOWN_STAMP_LEAKS: &[(&str, &str)] = &[];

/// Rows an upstream names in one answer and leaves out of the next with
/// nothing changed, as `(store, table, how the row's id ends)`. Google
/// Drive leaves a file's first revision out of some listings
/// (`etl/providers/google_drive/INGEST.md`). A
/// comparison of two downloads asks [`left_out_upstream`]; one of two
/// builds' stores of the same download never does.
pub const UPSTREAM_LEAVES_OUT: &[(&str, &str, &str)] = &[(
    "google_drive/ingest/entities.doltlite_db",
    "revisions",
    "#1",
)];

/// The rows behind `drift`, when every one of them is there on one side
/// and missing on the other as [`UPSTREAM_LEAVES_OUT`] allows; `None`
/// when any other row moved, or one changed.
pub async fn left_out_upstream(
    drift: &Drift,
    before: &StoreAt,
    after: &StoreAt,
) -> Result<Option<Vec<String>>> {
    let Drift::Rows { store, table, .. } = drift else {
        return Ok(None);
    };
    let Some((_, _, ending)) = UPSTREAM_LEAVES_OUT
        .iter()
        .find(|(s, t, _)| s == store && t == table)
    else {
        return Ok(None);
    };
    let moved = keys_moved(before, after, table, "id").await?;
    let allowed = moved
        .iter()
        .all(|m| !m.starts_with("modified ") && m.ends_with(ending));
    Ok(allowed.then_some(moved))
}

/// A table whose rows are content: neither a `*_bookkeeping` sidecar nor
/// one of [`NON_CONTENT_TABLES`].
pub fn is_content(table: &str) -> bool {
    !table.ends_with("_bookkeeping") && !NON_CONTENT_TABLES.contains(&table)
}

/// One store at one commit, and the tables it held there.
#[derive(Debug, Clone)]
pub struct StoreAt {
    /// What a finding calls it: its path under the data root, say.
    pub name: String,
    pub path: PathBuf,
    pub commit: Commit,
    pub tables: Vec<String>,
}

impl StoreAt {
    /// The store at `path` as its `main` stands now.
    pub async fn head(name: &str, path: &Path) -> Result<Self> {
        let pool = datalib_pin::open_reader_on_main(path)
            .await
            .with_context(|| format!("open {} read-only", path.display()))?;
        let commit = scratch::resolve_ref(&pool, "HEAD").await;
        let tables = tables(&pool).await;
        pool.close().await;
        Ok(StoreAt {
            name: name.to_string(),
            path: path.to_path_buf(),
            commit: commit?,
            tables: tables?,
        })
    }
}

async fn tables(pool: &SqlitePool) -> Result<Vec<String>> {
    sql!(
        "store_diff.list_tables",
        "SELECT name FROM sqlite_master \
         WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
    )
    .query_scalar()
    .fetch_all(pool)
    .await
    .context("list tables")
}

/// A pool on which both commits resolve: the one store when they are of
/// one, else a scratch store in `tmp` both are fetched into.
async fn pool_for(before: &StoreAt, after: &StoreAt, tmp: &Path) -> Result<SqlitePool> {
    match before.path == after.path {
        true => datalib_pin::open_reader_on_main(&before.path)
            .await
            .with_context(|| format!("open {} read-only", before.path.display())),
        false => scratch::unify(&tmp.join("scratch.doltlite_db"), &before.path, &after.path).await,
    }
}

/// The rows of `table` that differ between the two commits, each as its
/// diff type and its `key` column, sorted; empty when none does, or when
/// neither side has the table. A table one side has and the other does
/// not is one line.
pub async fn keys_moved(
    before: &StoreAt,
    after: &StoreAt,
    table: &str,
    key: &str,
) -> Result<Vec<String>> {
    match (
        before.tables.iter().any(|t| t == table),
        after.tables.iter().any(|t| t == table),
    ) {
        (false, false) => return Ok(Vec::new()),
        (true, false) => return Ok(vec![format!("{table} gone")]),
        (false, true) => return Ok(vec![format!("{table} new")]),
        (true, true) => {}
    }
    let tmp = tempfile::tempdir().context("a scratch dir")?;
    let pool = pool_for(before, after, tmp.path()).await?;
    // Audited: the commits are hex (`Commit`), and the table and column
    // names are the caller's constants.
    let rows = Sql::dynamic(
        sql_id!("store_diff.list_keys_moved"),
        format!(
            "SELECT diff_type, COALESCE(\"to_{key}\", \"from_{key}\") AS k \
               FROM \"dolt_diff_{table}\"('{}', '{}') ORDER BY k",
            before.commit, after.commit
        ),
    )
    .query()
    .fetch_all(&pool)
    .await
    .with_context(|| format!("{}#{table}: dolt_diff_{table}", after.name));
    pool.close().await;
    Ok(rows?
        .iter()
        .map(|r| {
            let kind: String = r.get("diff_type");
            let k: Option<String> = r.get("k");
            format!("{kind} {}", k.unwrap_or_default())
        })
        .collect())
}

/// How one content table differs between two commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    /// Only the first commit has the table.
    Gone { store: String, table: String },
    /// Only the second commit has the table.
    New { store: String, table: String },
    Rows {
        store: String,
        table: String,
        added: i64,
        removed: i64,
        modified: i64,
        /// Of the modified rows, those that differ only in columns passed
        /// over: known stamp leaks, commit hashes, what the caller names.
        leaked_only: usize,
        /// Each column that differs, and in how many rows.
        columns: BTreeMap<String, usize>,
        /// One row's differences, as `column: before → after`.
        example: String,
    },
}

impl std::fmt::Display for Drift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Drift::Gone { store, table } => write!(f, "{store}#{table}: gone"),
            Drift::New { store, table } => write!(f, "{store}#{table}: new"),
            Drift::Rows {
                store,
                table,
                added,
                removed,
                modified,
                leaked_only,
                columns,
                example,
            } => write!(
                f,
                "{store}#{table}: added={added} removed={removed} modified={modified} \
                 (of which {leaked_only} only in columns passed over); columns differing: {}; \
                 e.g. {example}",
                columns
                    .iter()
                    .map(|(c, n)| format!("{c}×{n}"))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        }
    }
}

/// What differs in the content tables between the two commits, one entry
/// a table. Empty when the content is the same.
pub async fn content_drift(before: &StoreAt, after: &StoreAt) -> Result<Vec<Drift>> {
    let tmp = tempfile::tempdir().context("a scratch dir")?;
    let pool = pool_for(before, after, tmp.path()).await?;
    let found = drift_on(&pool, before, after).await;
    pool.close().await;
    found
}

async fn drift_on(pool: &SqlitePool, before: &StoreAt, after: &StoreAt) -> Result<Vec<Drift>> {
    let name = &after.name;
    let at = |t: &str| (name.clone(), t.to_string());
    let mut findings = Vec::new();
    let content = |s: &StoreAt| -> Vec<String> {
        s.tables.iter().filter(|t| is_content(t)).cloned().collect()
    };
    let (before_tables, after_tables) = (content(before), content(after));
    for t in &before_tables {
        if !after_tables.contains(t) {
            let (store, table) = at(t);
            findings.push(Drift::Gone { store, table });
        }
    }
    let (from, to) = (before.commit.as_str(), after.commit.as_str());
    for t in &after_tables {
        if !before_tables.contains(t) {
            let (store, table) = at(t);
            findings.push(Drift::New { store, table });
            continue;
        }
        if let Some(drift) = table_drift_on(pool, name, t, from, to, &[]).await? {
            findings.push(drift);
        }
    }
    Ok(findings)
}

/// One table at one commit, as a rename compares it: `row` is an SQL
/// expression over its columns that says what each row holds, and reads
/// the same before and after the rename.
#[derive(Clone, Copy)]
pub struct RowsOf<'a> {
    pub table: &'a str,
    pub row: &'a str,
}

/// What each row of `from` said at `before` and each of `to` says at
/// `after`, each sorted, rows whose `row` is NULL left out: equal when a
/// rung moved the rows to another table, or renamed their columns, and
/// kept what they say.
pub async fn rows_moved(
    before: &StoreAt,
    after: &StoreAt,
    from: RowsOf<'_>,
    to: RowsOf<'_>,
) -> Result<(Vec<String>, Vec<String>)> {
    let tmp = tempfile::tempdir().context("a scratch dir")?;
    let pool = pool_for(before, after, tmp.path()).await?;
    let mut read = Vec::new();
    for (side, commit) in [(&from, &before.commit), (&to, &after.commit)] {
        let RowsOf { table, row } = side;
        // Audited: the commit is hex (`Commit`), and the table and the
        // expression are the caller's constants.
        read.push(
            Sql::dynamic(
                sql_id!("store_diff.list_rows_at"),
                format!(
                    "SELECT {row} FROM \"dolt_at_{table}\"('{commit}') \
                     WHERE ({row}) IS NOT NULL ORDER BY 1"
                ),
            )
            .query_scalar()
            .fetch_all(&pool)
            .await
            .with_context(|| format!("{}#{table}: its rows at {commit}", after.name)),
        );
    }
    pool.close().await;
    let after_rows = read.pop().expect("two reads")?;
    let before_rows = read.pop().expect("two reads")?;
    Ok((before_rows, after_rows))
}

/// How `table` differs between the two commits, passing over the columns
/// named in `ignoring` as well as [`COMMIT_COLUMNS`] and known stamp
/// leaks; `None` when it does not. Both commits must have the table.
pub async fn table_drift(
    before: &StoreAt,
    after: &StoreAt,
    table: &str,
    ignoring: &[&str],
) -> Result<Option<Drift>> {
    let tmp = tempfile::tempdir().context("a scratch dir")?;
    let pool = pool_for(before, after, tmp.path()).await?;
    let found = table_drift_on(
        &pool,
        &after.name,
        table,
        before.commit.as_str(),
        after.commit.as_str(),
        ignoring,
    )
    .await;
    pool.close().await;
    found
}

async fn table_drift_on(
    pool: &SqlitePool,
    name: &str,
    t: &str,
    from: &str,
    to: &str,
    ignoring: &[&str],
) -> Result<Option<Drift>> {
    let stat = sql!(
        "store_diff.read_diff_stat",
        "SELECT rows_added, rows_deleted, rows_modified FROM dolt_diff_stat(?, ?, ?)"
    )
    .query()
    .bind(from)
    .bind(to)
    .bind(t)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("{name}#{t}: dolt_diff_stat"))?;
    // No row at all is how an unchanged table answers.
    let Some(stat) = stat else {
        return Ok(None);
    };
    let (added, deleted, modified): (i64, i64, i64) = (stat.get(0), stat.get(1), stat.get(2));
    if added + deleted + modified == 0 {
        return Ok(None);
    }
    let rows = diff_rows(pool, t, from, to)
        .await
        .with_context(|| format!("{name}#{t}: dolt_diff_{t}"))?;
    let moved = moved_columns(t, &rows, ignoring);
    if added + deleted == 0 && moved.leaked_only as i64 == modified {
        return Ok(None);
    }
    Ok(Some(Drift::Rows {
        store: name.to_string(),
        table: t.to_string(),
        added,
        removed: deleted,
        modified,
        leaked_only: moved.leaked_only,
        columns: moved.columns,
        example: moved.example.unwrap_or_default(),
    }))
}

/// Every row of `dolt_diff_<t>` between the two commits, each column of
/// either side as `from_<c>` / `to_<c>`; `payload` is JSONB, so it is
/// read back through `json()`, which spells one value one way whichever
/// build wrote it.
async fn diff_rows(pool: &SqlitePool, t: &str, from: &str, to: &str) -> Result<Vec<SqliteRow>> {
    // Audited, here and below: `t` was read out of a store's own
    // `sqlite_master`, the commits are hex (`Commit`), and the columns are
    // the ones the diff itself names.
    let one = Sql::dynamic(
        sql_id!("store_diff.read_diff_columns"),
        format!("SELECT * FROM \"dolt_diff_{t}\"('{from}', '{to}') LIMIT 1"),
    )
    .query()
    .fetch_optional(pool)
    .await?;
    let Some(one) = one else {
        return Ok(Vec::new());
    };
    let select = one
        .columns()
        .iter()
        .map(|c| match c.name() {
            n @ ("from_payload" | "to_payload") => format!("json(\"{n}\") AS \"{n}\""),
            n => format!("\"{n}\""),
        })
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Sql::dynamic(
        sql_id!("store_diff.list_diff_rows"),
        format!("SELECT {select} FROM \"dolt_diff_{t}\"('{from}', '{to}')"),
    )
    .query()
    .fetch_all(pool)
    .await?)
}

struct Moved {
    columns: BTreeMap<String, usize>,
    leaked_only: usize,
    example: Option<String>,
}

/// Which columns moved, row by row. A modified row whose only differences
/// are in passed-over columns is not a finding.
fn moved_columns(t: &str, rows: &[SqliteRow], ignoring: &[&str]) -> Moved {
    let exempt = |c: &str| {
        KNOWN_STAMP_LEAKS.contains(&(t, c)) || COMMIT_COLUMNS.contains(&c) || ignoring.contains(&c)
    };
    let payload_leaks: Vec<&str> = KNOWN_STAMP_LEAKS
        .iter()
        .filter(|(table, _)| *table == t)
        .filter_map(|(_, path)| path.strip_prefix("payload."))
        .collect();
    let mut moved = Moved {
        columns: BTreeMap::new(),
        leaked_only: 0,
        example: None,
    };
    for row in rows {
        let kind: String = row.try_get("diff_type").expect("dolt_diff has diff_type");
        let mut here: Vec<String> = Vec::new();
        for col in row.columns() {
            let Some(c) = col.name().strip_prefix("to_") else {
                continue;
            };
            if c == "commit" || c == "commit_date" {
                continue;
            }
            let from = format!("from_{c}");
            if row.columns().iter().all(|k| k.name() != from) {
                continue;
            }
            let a = cell_for_diff(row, &from);
            let b = cell_for_diff(row, col.name());
            if a == b || exempt(c) {
                continue;
            }
            let (a, b) = match c == "payload" {
                true => (
                    without_keys(&a, &payload_leaks),
                    without_keys(&b, &payload_leaks),
                ),
                false => (a, b),
            };
            if a == b {
                continue;
            }
            *moved.columns.entry(c.to_string()).or_default() += 1;
            if here.len() < 4 {
                here.push(format!("{c}: {} → {}", short_cell(&a), short_cell(&b)));
            }
        }
        if kind == "modified" && here.is_empty() {
            moved.leaked_only += 1;
            continue;
        }
        if moved.example.is_none() {
            moved.example = Some(format!("{kind}: {}", here.join("; ")));
        }
    }
    moved
}

/// A cell for comparison: a BLOB that is text — a JSON payload — is
/// compared as text, and any other BLOB by its bytes.
fn cell_for_diff(row: &SqliteRow, name: &str) -> Value {
    let raw = row.try_get_raw(name).expect("try_get_raw");
    if !raw.is_null() && raw.type_info().into_owned().name() == "BLOB" {
        let bytes: Vec<u8> = row.try_get(name).expect("a BLOB cell reads as bytes");
        return match String::from_utf8(bytes) {
            Ok(text) => Value::String(text),
            Err(e) => {
                let bytes = e.into_bytes();
                Value::String(format!(
                    "<bytes {} blake3={}>",
                    bytes.len(),
                    blake3::hash(&bytes).to_hex()
                ))
            }
        };
    }
    cell_value(row, name, false)
}

/// The JSON text with the named top-level keys removed; anything that is
/// not a JSON object comes back as it was.
fn without_keys(v: &Value, keys: &[&str]) -> Value {
    let Value::String(text) = v else {
        return v.clone();
    };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(mut map)) => {
            for k in keys {
                map.remove(*k);
            }
            Value::Object(map)
        }
        _ => v.clone(),
    }
}

fn short_cell(v: &Value) -> String {
    let s = match v {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    };
    if s.chars().count() > 80 {
        let cut: String = s.chars().take(77).collect();
        format!("{cut}…")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::{test_sql, test_sql_id};

    async fn store(path: &Path, rows: &[(&str, &str)], stamp: &str) -> StoreAt {
        store_of(path, "messages", rows, stamp).await
    }

    /// A store at `path` whose `table` holds `rows` of content, with one
    /// bookkeeping row each stamped `stamp`, committed; its head.
    async fn store_of(path: &Path, table: &str, rows: &[(&str, &str)], stamp: &str) -> StoreAt {
        let pool = scratch::open_scratch(path).await.unwrap();
        for statement in [
            format!(
                "CREATE TABLE IF NOT EXISTS {table}(id TEXT PRIMARY KEY, payload BLOB NOT NULL)"
            ),
            format!(
                "CREATE TABLE IF NOT EXISTS {table}_bookkeeping(\
                 id TEXT PRIMARY KEY, fetched_at_utc TEXT NOT NULL)"
            ),
            format!("DELETE FROM {table}"),
        ] {
            Sql::dynamic(test_sql_id!(), statement)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        for (id, payload) in rows {
            Sql::dynamic(
                test_sql_id!(),
                format!("INSERT INTO {table} VALUES (?, jsonb(?))"),
            )
            .query()
            .bind(id)
            .bind(payload)
            .execute(&pool)
            .await
            .unwrap();
            Sql::dynamic(
                test_sql_id!(),
                format!("INSERT OR REPLACE INTO {table}_bookkeeping VALUES (?, ?)"),
            )
            .query()
            .bind(id)
            .bind(stamp)
            .execute(&pool)
            .await
            .unwrap();
        }
        test_sql!("SELECT dolt_commit('-Am', 'rows')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        StoreAt::head("entities", path).await.unwrap()
    }

    /// Two stores made apart, holding the same rows, read as the same
    /// content whatever their bookkeeping says; one changed row is a
    /// finding naming the column.
    #[tokio::test]
    async fn two_files_compare_by_content_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rows = [
            ("a", r#"{"text":"Make it so."}"#),
            ("b", r#"{"text":"Engage."}"#),
        ];
        let left = store(&dir.path().join("left.doltlite_db"), &rows, "2369-04-15").await;
        let right = store(&dir.path().join("right.doltlite_db"), &rows, "2370-01-01").await;
        assert_eq!(left.tables, ["messages", "messages_bookkeeping"]);
        assert!(content_drift(&left, &right).await.unwrap().is_empty());

        let changed = [
            ("a", r#"{"text":"Make it so."}"#),
            ("b", r#"{"text":"Belay that."}"#),
        ];
        let other = store(
            &dir.path().join("other.doltlite_db"),
            &changed,
            "2369-04-15",
        )
        .await;
        let found: Vec<String> = content_drift(&left, &other)
            .await
            .unwrap()
            .iter()
            .map(Drift::to_string)
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("messages: added=0 removed=0 modified=1")
                && found[0].contains("payload×1"),
            "{found:?}"
        );
    }

    /// The bake's re-download check failed on a revision Drive left out
    /// of one listing. Only a first revision, only there or not there,
    /// and only in that table, is passed over.
    #[tokio::test]
    async fn only_a_first_drive_revision_may_be_left_out() {
        const STORE: &str = "google_drive/ingest/entities.doltlite_db";
        const FIRST: (&str, &str) = ("1Picard#1", r#"{"id":"1"}"#);
        const LATER: (&str, &str) = ("1Picard#41", r#"{"id":"41"}"#);
        type Rows = &'static [(&'static str, &'static str)];
        let cases: [(&str, &str, Rows, Rows, Option<&str>); 6] = [
            (
                STORE,
                "revisions",
                &[FIRST, LATER],
                &[LATER],
                Some("removed 1Picard#1"),
            ),
            (
                STORE,
                "revisions",
                &[LATER],
                &[FIRST, LATER],
                Some("added 1Picard#1"),
            ),
            (STORE, "revisions", &[FIRST, LATER], &[FIRST], None),
            (
                STORE,
                "revisions",
                &[FIRST],
                &[("1Picard#1", r#"{"id":"2"}"#)],
                None,
            ),
            (STORE, "comments", &[FIRST, LATER], &[LATER], None),
            (
                "gmail/ingest/entities.doltlite_db",
                "revisions",
                &[FIRST, LATER],
                &[LATER],
                None,
            ),
        ];
        for (name, table, before, after, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("entities.doltlite_db");
            let named = |at: StoreAt| StoreAt {
                name: name.to_string(),
                ..at
            };
            let before = named(store_of(&path, table, before, "2369-04-15").await);
            let after = named(store_of(&path, table, after, "2369-04-16").await);
            let drifts = content_drift(&before, &after).await.unwrap();
            assert_eq!(drifts.len(), 1, "{name}#{table}: {drifts:?}");
            let got = left_out_upstream(&drifts[0], &before, &after)
                .await
                .unwrap();
            let want = want.map(|row| vec![row.to_string()]);
            assert_eq!(got, want, "{name}#{table}: {drifts:?}");
        }
    }

    /// Two commits of one store compare the same way, and a row's key is
    /// named when it moved.
    #[tokio::test]
    async fn two_commits_of_one_store_compare_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entities.doltlite_db");
        let before = store(&path, &[("a", r#"{"n":1}"#)], "2369-04-15").await;
        let after = store(
            &path,
            &[("a", r#"{"n":1}"#), ("b", r#"{"n":2}"#)],
            "2369-04-16",
        )
        .await;
        let found: Vec<String> = content_drift(&before, &after)
            .await
            .unwrap()
            .iter()
            .map(Drift::to_string)
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("added=1 removed=0 modified=0"),
            "{found:?}"
        );
        assert_eq!(
            keys_moved(&before, &after, "messages", "id").await.unwrap(),
            ["added b"]
        );
    }
}
