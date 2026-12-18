//! A doltlite store's commit history: `dolt_log` walked back from HEAD
//! along first parents, with what each commit did to each table.
//!
//! Read-only, and pinned: HEAD is resolved once and every count reads
//! `dolt_at_<table>` at that hash, never the working set a sync may be
//! writing into. The row counts come from one `COUNT(*)` per table at
//! that commit and are walked backwards through each commit's
//! `dolt_diff_stat`, so a commit costs time proportional to what it
//! changed rather than to the size of the store.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use datalib_pin::{head, is_missing_table, open_reader_on_main, Pin};
use datalib_sql::{sql, sql_id, Sql};
use serde::Serialize;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

#[derive(Debug, Clone, Serialize)]
pub struct StoreHistory {
    /// Newest first.
    pub commits: Vec<Commit>,
    /// The store has more commits than were walked.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Commit {
    pub hash: String,
    /// First parent; absent on the root commit.
    pub parent: Option<String>,
    pub committer: String,
    /// ISO-8601 with an explicit `+00:00`: doltlite stamps commits in UTC
    /// at second resolution and writes no offset.
    pub date: String,
    pub message: String,
    /// The invocation that made the commit, when the message ends in the
    /// ` invocation=<id>` stamp a step puts there
    /// (`doltlite_raw::stamp_invocation`): the key of its log in the run
    /// store.
    pub invocation: Option<String>,
    /// The run an older build's step made the commit in, when the message
    /// ends in the ` run=<id>` stamp those builds wrote instead.
    pub run: Option<String>,
    /// Every table the store has, as it stood after this commit, largest
    /// first. A table that did not exist yet and was not touched is left
    /// out.
    pub tables: Vec<TableState>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableState {
    pub table: String,
    /// [`holds_records`]: the source's data rather than Datalib's own
    /// bookkeeping. What the totals a person reads are summed over.
    pub records: bool,
    /// Rows after this commit.
    pub rows: i64,
    pub added: i64,
    pub deleted: i64,
    pub modified: i64,
}

/// The tables every raw store has that are Datalib's, not the source's:
/// `datalib_etl::doltlite_raw::SHARED_TABLES`, the file-scan cursor
/// `ingested_files`, the walked ranges of `datalib_etl_web::coverage` and
/// when they were last checked,
/// plus `sync_scope_config`, which no build writes but older commits
/// still hold. Listed here because this crate cannot link
/// the ingest framework; a test there keeps the two in step.
const DATALIB_TABLES: &[&str] = &[
    "_datalib_meta",
    "sync_runs",
    "sync_scope_state",
    "sync_scope_config",
    "problems",
    "ingested_files",
    "coverage",
    "coverage_checked",
];

/// Whether a table holds the source's records: every table but
/// [`DATALIB_TABLES`], the `<table>_bookkeeping` sidecars, which hold
/// one row of fetch stamps per record and so would count each change
/// twice, and SQLite's own `sqlite_*` tables (`sqlite_sequence` moves
/// with every `sync_runs` row).
pub fn holds_records(table: &str) -> bool {
    !table.ends_with("_bookkeeping")
        && !table.starts_with("sqlite_")
        && !DATALIB_TABLES.contains(&table)
}

pub async fn read(db_path: &Path, limit: usize) -> Result<StoreHistory> {
    let pool = open_reader_on_main(db_path)
        .await
        .with_context(|| format!("open {} read-only", db_path.display()))?;
    let result = read_from(&pool, limit).await;
    pool.close().await;
    result
}

async fn read_from(pool: &SqlitePool, limit: usize) -> Result<StoreHistory> {
    let Some(pin) = head(pool).await? else {
        return Ok(StoreHistory {
            commits: Vec::new(),
            truncated: false,
        });
    };

    let mut log: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for row in sql!(
        "history.list_commits",
        "SELECT commit_hash, committer, date, message FROM dolt_log()"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("dolt_log()")?
    {
        log.insert(
            row.get("commit_hash"),
            (row.get("committer"), row.get("date"), row.get("message")),
        );
    }
    let mut parents: BTreeMap<String, String> = BTreeMap::new();
    for row in sql!(
        "history.list_first_parents",
        "SELECT commit_hash, parent_hash FROM dolt_commit_ancestors WHERE parent_index = 0"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("dolt_commit_ancestors")?
    {
        let parent: String = row.get("parent_hash");
        if !parent.is_empty() {
            parents.insert(row.get("commit_hash"), parent);
        }
    }

    let mut sizes = table_sizes(pool, &pin).await?;
    let mut commits = Vec::new();
    let mut cursor = Some(pin.commit().to_string());
    while let Some(hash) = cursor {
        if commits.len() == limit {
            return Ok(StoreHistory {
                commits,
                truncated: true,
            });
        }
        let (committer, date, message) = log
            .get(&hash)
            .cloned()
            .with_context(|| format!("commit {hash} is HEAD's ancestor but not in dolt_log()"))?;
        let parent = parents.get(&hash).cloned();
        let changes = match &parent {
            Some(parent) => table_changes(pool, parent, &hash).await?,
            None => BTreeMap::new(),
        };
        let mut tables: Vec<TableState> = sizes
            .iter()
            .map(|(table, rows)| {
                let (added, deleted, modified) = changes.get(table).copied().unwrap_or((0, 0, 0));
                TableState {
                    table: table.clone(),
                    records: holds_records(table),
                    rows: *rows,
                    added,
                    deleted,
                    modified,
                }
            })
            .filter(|t| t.rows != 0 || t.added != 0 || t.deleted != 0 || t.modified != 0)
            .collect();
        tables.sort_by(|a, b| b.rows.cmp(&a.rows).then_with(|| a.table.cmp(&b.table)));
        for (table, (added, deleted, _)) in &changes {
            let rows = sizes.entry(table.clone()).or_insert(0);
            *rows = *rows - added + deleted;
        }
        commits.push(Commit {
            hash,
            parent: parent.clone(),
            committer,
            date: iso_utc(&date),
            invocation: stamped(&message, "invocation="),
            run: stamped(&message, "run="),
            message,
            tables,
        });
        cursor = parent;
    }
    Ok(StoreHistory {
        commits,
        truncated: false,
    })
}

/// Row count of every user table at the pinned commit. A table in
/// `sqlite_master` that the commit does not have holds nothing there.
async fn table_sizes(pool: &SqlitePool, pin: &Pin) -> Result<BTreeMap<String, i64>> {
    let names: Vec<String> = sql!("history.list_tables", "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite%' ORDER BY name").query_scalar()
    .fetch_all(pool)
    .await
    .context("sqlite_master")?;
    let mut sizes = BTreeMap::new();
    for name in names {
        // `Pin::table` quotes the name and splices a hash `Pin::at`
        // checked; there is nothing to bind in a table-valued function's
        // name.
        let sql = Sql::dynamic(
            sql_id!("history.count_table_rows"),
            format!("SELECT COUNT(*) FROM {}", pin.table(&name)),
        );
        let rows: i64 = match sql.query_scalar().fetch_one(pool).await {
            Ok(n) => n,
            Err(e) if is_missing_table(&e, &name) => 0,
            Err(e) => return Err(e).with_context(|| format!("count {name} at {}", pin.commit())),
        };
        sizes.insert(name, rows);
    }
    Ok(sizes)
}

/// `(added, deleted, modified)` per table with a data change between the
/// two commits. Per table rather than the two-argument `dolt_diff_stat`,
/// which aborts the whole result on `sqlite_sequence`.
async fn table_changes(
    pool: &SqlitePool,
    from: &str,
    to: &str,
) -> Result<BTreeMap<String, (i64, i64, i64)>> {
    let changed: Vec<String> = sql!(
        "history.list_changed_tables",
        "SELECT from_table_name, to_table_name FROM dolt_diff_summary \
          WHERE from_ref = ?1 AND to_ref = ?2 AND data_change = 1"
    )
    .query()
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .with_context(|| format!("dolt_diff_summary {from}..{to}"))?
    .into_iter()
    .map(|row| {
        let to_name: String = row.get("to_table_name");
        if to_name.is_empty() {
            row.get("from_table_name")
        } else {
            to_name
        }
    })
    .filter(|name| !name.starts_with("sqlite"))
    .collect();
    let mut changes = BTreeMap::new();
    for table in changed {
        let stat = sql!(
            "history.read_table_diff_stat",
            "SELECT rows_added, rows_deleted, rows_modified FROM dolt_diff_stat(?1, ?2, ?3)"
        )
        .query()
        .bind(from)
        .bind(to)
        .bind(&table)
        .fetch_optional(pool)
        .await
        .with_context(|| format!("dolt_diff_stat {from}..{to} {table}"))?;
        if let Some(row) = stat {
            changes.insert(
                table,
                (
                    row.get("rows_added"),
                    row.get("rows_deleted"),
                    row.get("rows_modified"),
                ),
            );
        }
    }
    Ok(changes)
}

/// The id in the message's last word when that word is `<key><id>`.
fn stamped(message: &str, key: &str) -> Option<String> {
    let (_, last) = message.trim_end().rsplit_once(char::is_whitespace)?;
    last.strip_prefix(key)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn iso_utc(dolt_date: &str) -> String {
    match dolt_date.split_once(' ') {
        Some((day, clock)) if !dolt_date.contains('T') => format!("{day}T{clock}+00:00"),
        _ => dolt_date.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    use datalib_sql::{test_sql, Sql};
    async fn writer(path: &Path) -> SqlitePool {
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .unwrap()
            .create_if_missing(true);
        SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap()
    }

    async fn is_doltlite(pool: &SqlitePool) -> bool {
        let n: i64 =
            test_sql!("SELECT count(*) FROM pragma_function_list WHERE name = 'dolt_commit'")
                .query_scalar()
                .fetch_one(pool)
                .await
                .unwrap();
        n > 0
    }

    async fn commit(pool: &SqlitePool, msg: &str) {
        test_sql!("SELECT dolt_commit('-Am', ?)")
            .query()
            .bind(msg)
            .execute(pool)
            .await
            .unwrap();
    }

    fn table<'a>(c: &'a Commit, name: &str) -> &'a TableState {
        c.tables
            .iter()
            .find(|t| t.table == name)
            .unwrap_or_else(|| panic!("{name} missing from {:?}", c.tables))
    }

    /// Row counts are measured once at HEAD and walked back through each
    /// commit's diff, so every commit's `rows` must equal what the table
    /// held right after it — including across a delete.
    #[tokio::test]
    async fn walks_row_counts_back_from_head() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.doltlite_db");
        let pool = writer(&path).await;
        if !is_doltlite(&pool).await {
            return;
        }
        test_sql!("CREATE TABLE big (id INTEGER PRIMARY KEY, v TEXT)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("CREATE TABLE small (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit(&pool, "schema").await;
        for i in 0..5 {
            test_sql!("INSERT INTO big (id, v) VALUES (?, 'a')")
                .query()
                .bind(i)
                .execute(&pool)
                .await
                .unwrap();
        }
        test_sql!("INSERT INTO small (id) VALUES (1)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit(&pool, "first load").await;
        test_sql!("DELETE FROM big WHERE id < 2")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("UPDATE big SET v = 'b' WHERE id = 4")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("INSERT INTO big (id, v) VALUES (9, 'c')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit(&pool, "churn run=job-9").await;
        pool.close().await;

        let h = read(&path, 100).await.unwrap();
        assert!(!h.truncated);
        let messages: Vec<&str> = h.commits.iter().map(|c| c.message.as_str()).collect();
        assert_eq!(messages[..3], ["churn run=job-9", "first load", "schema"]);
        assert_eq!(messages.len(), 4, "{messages:?}");
        assert!(
            messages[3].starts_with("Initialize data repository"),
            "{messages:?}"
        );
        assert_eq!(h.commits[0].run.as_deref(), Some("job-9"));
        assert_eq!(h.commits[0].invocation, None);
        assert_eq!(h.commits[1].run, None);
        assert!(
            h.commits[0].date.ends_with("+00:00"),
            "{}",
            h.commits[0].date
        );
        assert_eq!(
            h.commits[0].parent.as_deref(),
            Some(h.commits[1].hash.as_str())
        );
        assert_eq!(h.commits[3].parent, None);

        let churn = &h.commits[0];
        assert_eq!(
            churn.tables[0].table, "big",
            "largest first: {:?}",
            churn.tables
        );
        let big = table(churn, "big");
        assert_eq!(
            (big.rows, big.added, big.deleted, big.modified),
            (4, 1, 2, 1)
        );
        let small = table(churn, "small");
        assert_eq!((small.rows, small.added, small.deleted), (1, 0, 0));

        let first = &h.commits[1];
        let big = table(first, "big");
        assert_eq!(
            (big.rows, big.added, big.deleted, big.modified),
            (5, 5, 0, 0)
        );
        assert_eq!(table(first, "small").rows, 1);

        // Before any rows existed, nothing is worth listing.
        assert!(h.commits[2].tables.is_empty(), "{:?}", h.commits[2].tables);
        assert!(h.commits[3].tables.is_empty());
    }

    /// A plain `SELECT` on the writer's branch sees rows a sync has
    /// written and not yet committed. HEAD's counts must be HEAD's: what a sync is
    /// mid-writing is not history yet, and a count that included it
    /// would put the same rows into every older commit's total too.
    #[tokio::test]
    async fn counts_read_the_commit_not_the_working_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.doltlite_db");
        let pool = writer(&path).await;
        if !is_doltlite(&pool).await {
            return;
        }
        test_sql!("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("INSERT INTO t (id) VALUES (1), (2)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit(&pool, "two rows").await;
        // A sync in flight: three more rows and a new table, SQL-committed
        // but not doltlite-committed, with the writer still open.
        test_sql!("INSERT INTO t (id) VALUES (3), (4), (5)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("CREATE TABLE fresh (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("INSERT INTO fresh (id) VALUES (1)")
            .query()
            .execute(&pool)
            .await
            .unwrap();

        let h = read(&path, 100).await.unwrap();
        let top = &h.commits[0];
        assert_eq!(top.message, "two rows");
        assert_eq!(table(top, "t").rows, 2, "{:?}", top.tables);
        assert!(
            top.tables.iter().all(|t| t.table != "fresh"),
            "a table no commit holds is not in the history: {:?}",
            top.tables
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn limit_marks_the_walk_as_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.doltlite_db");
        let pool = writer(&path).await;
        if !is_doltlite(&pool).await {
            return;
        }
        test_sql!("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit(&pool, "one").await;
        test_sql!("INSERT INTO t (id) VALUES (1)")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        commit(&pool, "two").await;
        pool.close().await;

        let h = read(&path, 2).await.unwrap();
        assert!(h.truncated);
        assert_eq!(h.commits.len(), 2);
        assert_eq!(h.commits[0].message, "two");
        assert_eq!(table(&h.commits[0], "t").rows, 1);
    }

    async fn exec(pool: &SqlitePool, sql: Sql) {
        sql.query().execute(pool).await.unwrap();
    }

    /// Every table is listed, and each says whether it holds records:
    /// the History card sums only those.
    #[tokio::test]
    async fn each_table_says_whether_it_holds_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.doltlite_db");
        let pool = writer(&path).await;
        if !is_doltlite(&pool).await {
            return;
        }
        exec(
            &pool,
            test_sql!("CREATE TABLE contacts (id INTEGER PRIMARY KEY)"),
        )
        .await;
        exec(
            &pool,
            test_sql!("CREATE TABLE contacts_bookkeeping (id INTEGER PRIMARY KEY)"),
        )
        .await;
        exec(
            &pool,
            test_sql!("CREATE TABLE ingested_files (path TEXT PRIMARY KEY)"),
        )
        .await;
        exec(&pool, test_sql!("INSERT INTO contacts VALUES (1)")).await;
        exec(
            &pool,
            test_sql!("INSERT INTO contacts_bookkeeping VALUES (1)"),
        )
        .await;
        exec(
            &pool,
            test_sql!("INSERT INTO ingested_files VALUES ('x.vcf')"),
        )
        .await;
        commit(&pool, "load").await;
        pool.close().await;

        let h = read(&path, 100).await.unwrap();
        let top = &h.commits[0];
        assert!(table(top, "contacts").records);
        assert!(!table(top, "contacts_bookkeeping").records);
        assert!(!table(top, "ingested_files").records);
    }

    /// A mirrored SQLite file keeps upstream's table names — Lightroom's
    /// are `Adobe_AdditionalMetadata` and the like. The history read them
    /// through `dolt_at_` and once refused any name that was not
    /// lowercase, which failed the whole request.
    #[tokio::test]
    async fn upstream_table_names_are_read_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.doltlite_db");
        let pool = writer(&path).await;
        if !is_doltlite(&pool).await {
            return;
        }
        exec(
            &pool,
            test_sql!("CREATE TABLE Adobe_AdditionalMetadata (id INTEGER PRIMARY KEY)"),
        )
        .await;
        exec(
            &pool,
            test_sql!("CREATE TABLE \"odd \"\"name\"\"\" (id INTEGER PRIMARY KEY)"),
        )
        .await;
        commit(&pool, "schema").await;
        exec(
            &pool,
            test_sql!("INSERT INTO Adobe_AdditionalMetadata VALUES (1), (2)"),
        )
        .await;
        exec(
            &pool,
            test_sql!("INSERT INTO \"odd \"\"name\"\"\" VALUES (1)"),
        )
        .await;
        commit(&pool, "load").await;
        pool.close().await;

        let h = read(&path, 100).await.unwrap();
        let top = &h.commits[0];
        let adobe = table(top, "Adobe_AdditionalMetadata");
        assert_eq!((adobe.rows, adobe.added), (2, 2));
        let odd = table(top, "odd \"name\"");
        assert_eq!((odd.rows, odd.added), (1, 1));
    }

    #[test]
    fn records_are_every_table_but_datalibs_own_and_the_sidecars() {
        for t in ["contacts", "messages", "bookkeeping_notes"] {
            assert!(holds_records(t), "{t}");
        }
        for t in [
            "contacts_bookkeeping",
            "_datalib_meta",
            "sync_runs",
            "sync_scope_state",
            "sync_scope_config",
            "problems",
            "ingested_files",
            "coverage",
            "coverage_checked",
            "sqlite_sequence",
        ] {
            assert!(!holds_records(t), "{t}");
        }
    }

    /// A commit names its invocation, and one an older build wrote names
    /// its run: both lead to a log.
    #[test]
    fn the_stamp_is_read_off_the_end_of_the_message() {
        let run = |m: &str| stamped(m, "run=");
        let invocation = |m: &str| stamped(m, "invocation=");
        assert_eq!(
            invocation("download slack: msgs=4 invocation=0199-abc").as_deref(),
            Some("0199-abc")
        );
        assert_eq!(run("download slack: msgs=4 invocation=0199-abc"), None);
        assert_eq!(
            run("download slack: msgs=4 run=0199-abc").as_deref(),
            Some("0199-abc")
        );
        assert_eq!(invocation("download slack: msgs=4 run=0199-abc"), None);
        assert_eq!(run("seal run=j1 ").as_deref(), Some("j1"));
        assert_eq!(run("Initialize data repository"), None);
        assert_eq!(run("rerun=3"), None);
        assert_eq!(run("run="), None);
        assert_eq!(invocation("reinvocation=3"), None);
    }

    #[test]
    fn dolt_dates_get_an_explicit_utc_offset() {
        assert_eq!(iso_utc("2026-09-08 20:54:34"), "2026-09-08T20:54:34+00:00");
        assert_eq!(
            iso_utc("2026-09-08T20:54:34+02:00"),
            "2026-09-08T20:54:34+02:00"
        );
    }
}
