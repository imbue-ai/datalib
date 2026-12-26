//! Reading a doltlite store at one commit.
//!
//! A plain `SELECT` on a branch reads that branch's working set, rows the
//! writer has not committed to doltlite included. Anything reading a store
//! some other process writes reads one commit instead: it resolves a hash
//! once and opens `<store>@<hash>` read-only ([`open_at`]), a detached
//! connection on which every plain table name reads that commit
//! (docs/dev/doltlite.md#three-ways-to-read-one-commit).
//!
//! This crate is the part of that discipline with no dependencies: the
//! hash as a type, HEAD, and the two read-only opens. A plain SQLite store
//! has no commits: it says where it is with a [`generation`] instead, and
//! may be read by several connections at once ([`open_plain_readers`]).

use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Result};
use datalib_sql::sql;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

/// The commit a store is read at: a full hash, and nothing else.
///
/// Not `HEAD`: it resolves when the query runs rather than when the pin
/// was taken, so two reads in one pass could name two commits. Not "no
/// pin": a store with nothing committed has nothing to read, and callers
/// that find no commit decide what to do rather than fall through to
/// the working set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin(String);

/// Doltlite commit hashes are 40 lowercase hex characters, and the engine
/// rejects a shortened prefix (`ref not found`), so there is no shorter
/// form to accept.
const HASH_LEN: usize = 40;

impl Pin {
    pub fn at(commit: impl Into<String>) -> Result<Pin> {
        let commit = commit.into();
        if commit.len() != HASH_LEN
            || !commit
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() && b <= b'f')
        {
            bail!(
                "not a doltlite commit hash: {commit:?} \
                 (want {HASH_LEN} lowercase hex characters)"
            );
        }
        Ok(Pin(commit))
    }

    pub fn commit(&self) -> &str {
        &self.0
    }

    /// The table expression that reads `table` at this commit. Safe to
    /// splice into SQL for any table name: the module name is a quoted
    /// identifier, which doltlite resolves case and all, and the hash was
    /// checked by [`Pin::at`].
    pub fn table(&self, table: &str) -> String {
        let module = format!("dolt_at_{table}").replace('"', "\"\"");
        format!("\"{module}\"('{}')", self.0)
    }
}

/// The commit this store is at now, or `None` when it has none — no
/// commits yet, or a build without the dolt extensions, which read the
/// same: nothing to pin.
pub async fn head(pool: &SqlitePool) -> Result<Option<Pin>> {
    // A table read first: the `dolt_hashof` below reads any error as "no
    // commit", so a file that is not a store would pass for an empty one.
    let _: i64 = sql!(
        "pin.count_schema_objects",
        "SELECT count(*) FROM sqlite_master"
    )
    .query_scalar()
    .fetch_one(pool)
    .await?;
    // `dolt_hashof` resolves the ref; ordering `dolt_log()` by its
    // second-resolution `date` ties on every checkpointing writer.
    let commit: Option<String> = sql!("pin.resolve_head", "SELECT dolt_hashof('HEAD')")
        .query_scalar()
        .fetch_optional(pool)
        .await
        .unwrap_or(None);
    commit.map(Pin::at).transpose()
}

/// The one-row table a plain SQLite store keeps its version in: an id
/// minted when the file was made, and a count its writer raises in each
/// transaction that changes what a reader sees. A file built again gets a
/// new id, so its count starting over names no version an old file had.
pub const GENERATION_DDL: &str = "CREATE TABLE IF NOT EXISTS store_generation (\
     id INTEGER PRIMARY KEY CHECK (id = 1), \
     file_id TEXT NOT NULL, \
     generation INTEGER NOT NULL)";

/// Where a plain store is now, as `<file id>.<count>`: the version its
/// step reports and what a reader compares to see that it moved. `None`
/// before its writer has made the row. On a connection in a read
/// transaction, the version that transaction reads.
pub async fn generation<'c, E>(conn: E) -> Result<Option<String>, sqlx::Error>
where
    E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
{
    match sql!(
        "pin.read_store_generation",
        "SELECT file_id || '.' || generation FROM store_generation WHERE id = 1"
    )
    .query_scalar::<String>()
    .fetch_optional(conn)
    .await
    {
        Err(e) if is_missing_table(&e, "store_generation") => Ok(None),
        other => other,
    }
}

/// Something a statement named that the store, at the commit read, does
/// not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// A table, by its bare name: a `dolt_at_` module counts as the table
    /// it reads.
    Table(String),
    Column(String),
}

/// The one reading of "this store lacks what the query named": SQLite's
/// "no such table" and "no such column", doltlite's "table not found:
/// <table> at <hash>" for a table the schema has and that commit does
/// not, and sqlx's own column-not-found when a row is decoded by a column
/// the `SELECT *` did not return. `None` for anything else, so corruption
/// and bad SQL still surface as errors.
pub fn missing_schema(e: &sqlx::Error) -> Option<Missing> {
    let m = match e {
        sqlx::Error::ColumnNotFound(column) => return Some(Missing::Column(column.clone())),
        sqlx::Error::Database(db) => db.message(),
        _ => return None,
    };
    if let Some(table) = m.strip_prefix("no such table: ") {
        let table = table.strip_prefix("dolt_at_").unwrap_or(table);
        return Some(Missing::Table(table.to_string()));
    }
    if let Some((table, _commit)) = m
        .strip_prefix("table not found: ")
        .and_then(|rest| rest.split_once(" at "))
    {
        return Some(Missing::Table(table.to_string()));
    }
    m.strip_prefix("no such column: ")
        .map(|column| Missing::Column(column.to_string()))
}

/// True iff `e` says `table` is not there to read: the fresh-store state,
/// before whatever owns the table has committed it. Deliberately a match
/// on the one table the query reads.
pub fn is_missing_table(e: &sqlx::Error, table: &str) -> bool {
    matches!(missing_schema(e), Some(Missing::Table(t)) if t == table)
}

/// How long a pool waits for a connection before giving up. Far past
/// sqlx's 30s default because a cold open of a multi-GB store legitimately
/// takes seconds inside `sqlite3_open_v2`; five minutes is "something else
/// is wrong" territory.
///
/// `DATALIB_POOL_ACQUIRE_SECS` lowers it. A caller that kills this process
/// on a deadline of its own must set it below that deadline, or a pool wait
/// is killed before sqlx can say which store it was waiting on — which is
/// the difference between a diagnosis and a silent hang.
pub fn acquire_timeout() -> Duration {
    acquire_timeout_from(std::env::var("DATALIB_POOL_ACQUIRE_SECS").ok().as_deref())
}

fn acquire_timeout_from(set: Option<&str>) -> Duration {
    const DEFAULT_SECS: u64 = 300;
    let secs = set
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(DEFAULT_SECS);
    Duration::from_secs(secs)
}

/// A read-only handle on the file's default branch, `main`: what has been
/// published, and nothing a writer still has in flight on its own branch.
/// It follows `main` as it moves; to read one commit, [`open_at`].
///
/// Read-only, so "a reader must not write" is the engine's rule rather
/// than an intention; never creates the file, because a root that has
/// not synced has none and the reader must not be what makes it. One
/// connection, never recycled: doltlite's session state is per
/// connection. The acquire timeout is [`acquire_timeout`].
pub async fn open_reader_on_main(db_path: &Path) -> Result<SqlitePool, sqlx::Error> {
    let opts = datalib_sqlite_open::file(db_path)
        .read_only(true)
        .create_if_missing(false);
    reader_pool(opts, 1).await
}

/// A read-only handle on a plain SQLite file, for up to `at_once` reads side
/// by side. Refuses a doltlite store, whose session state is per connection:
/// one that answers several requests at once would mix up what each reads.
///
/// Each read takes a connection and a transaction of its own, and so one
/// state of the file, while a WAL writer goes on.
pub async fn open_plain_readers(db_path: &Path, at_once: u32) -> Result<SqlitePool> {
    let mut head = Vec::new();
    std::fs::File::open(db_path)?
        .take(PLAIN_HEADER.len() as u64)
        .read_to_end(&mut head)?;
    // Empty until its first checkpoint, when all it holds is in the WAL.
    if !head.is_empty() && head != PLAIN_HEADER {
        bail!("{} is not a plain SQLite file", db_path.display());
    }
    let opts = datalib_sqlite_open::file(db_path)
        .read_only(true)
        .create_if_missing(false);
    Ok(reader_pool(opts, at_once).await?)
}

/// What every plain SQLite file begins with, and no doltlite store does.
const PLAIN_HEADER: &[u8] = b"SQLite format 3\0";

/// A read-only handle on `db_path` at `pin`: doltlite opens `<file>@<hash>`
/// detached, so every plain table name on it reads that commit, the file's
/// working set is out of reach, indexes work, and no peer moving a branch
/// moves it (docs/dev/doltlite.md#opening-a-revision-by-path).
///
/// Its `sqlite_master` is the commit's schema: a table that commit does
/// not have is `no such table`, the same as one never created.
pub async fn open_at(db_path: &Path, pin: &Pin) -> Result<SqlitePool, sqlx::Error> {
    let opts = datalib_sqlite_open::revision(db_path, pin.commit())
        .read_only(true)
        .create_if_missing(false);
    reader_pool(opts, 1).await
}

/// Whether the commit a pool reads holds any table of its own. On an
/// [`open_at`] pool that is the question "is this store readable at this
/// commit": a doltlite file is born with a commit that holds nothing, and
/// a reader that took it for an empty store would report a source that
/// lost every row.
pub async fn holds_a_table(pool: &SqlitePool) -> Result<bool, sqlx::Error> {
    let n: i64 = sql!(
        "pin.has_user_table",
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
    )
    .query_scalar()
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

// No ping before handing the connection out: an acquire cancelled during
// it drops the connection, and a reader loses what it set up there along
// with the open. The ping proves nothing in process: a dead connection
// fails its next query.
async fn reader_pool(opts: SqliteConnectOptions, at_once: u32) -> Result<SqlitePool, sqlx::Error> {
    SqlitePoolOptions::new()
        .max_connections(at_once)
        .idle_timeout(None)
        .max_lifetime(None)
        .test_before_acquire(false)
        .acquire_timeout(acquire_timeout())
        .connect_with(opts)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    const HASH: &str = "cb290c9a12e6e5c1053568c864ab582adbf42743";

    /// `HEAD` resolves when the query runs, so a pin holding it would let
    /// one pass's reads name different commits. The type refuses it.
    #[test]
    fn only_a_full_commit_hash_is_a_pin() {
        assert!(Pin::at(HASH).is_ok());
        for bad in [
            "HEAD",
            "HEAD~1",
            "cb290c9a",
            "",
            "CB290C9A12E6E5C1053568C864AB582ADBF42743",
            "cb290c9a12e6e5c1053568c864ab582adbf4274g",
            "cb290c9a12e6e5c1053568c864ab582adbf427433",
        ] {
            assert!(Pin::at(bad).is_err(), "{bad:?} was accepted as a pin");
        }
        assert_eq!(
            Pin::at(HASH).unwrap().table("datalib_nodes"),
            format!("\"dolt_at_datalib_nodes\"('{HASH}')")
        );
        assert_eq!(
            Pin::at(HASH).unwrap().table("Adobe \"x\""),
            format!("\"dolt_at_Adobe \"\"x\"\"\"('{HASH}')")
        );
    }

    /// The env override exists so a caller with a deadline shorter than
    /// the default can make a pool wait fail by name instead of being
    /// killed mid-wait.
    #[test]
    fn the_acquire_timeout_is_overridable_and_refuses_nonsense() {
        assert_eq!(acquire_timeout_from(None), Duration::from_secs(300));
        for (set, want) in [("45", 45), ("0", 300), ("", 300), ("soon", 300)] {
            assert_eq!(
                acquire_timeout_from(Some(set)),
                Duration::from_secs(want),
                "DATALIB_POOL_ACQUIRE_SECS={set:?}"
            );
        }
    }

    async fn writer(db: &Path) -> SqlitePool {
        let opts = datalib_sqlite_open::file(db).create_if_missing(true);
        SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap()
    }

    async fn commit(pool: &SqlitePool) -> Option<String> {
        match test_sql!("SELECT dolt_commit('-Am', 'c')")
            .query_scalar()
            .fetch_one(pool)
            .await
        {
            Ok(hash) => hash,
            Err(e) if e.to_string().contains("nothing to commit") => None,
            Err(e) => panic!("dolt_commit: {e}"),
        }
    }

    async fn insert(pool: &SqlitePool, id: i64) {
        test_sql!("INSERT INTO t VALUES (?)")
            .query()
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn count_at(pool: &SqlitePool, pin: &Pin) -> Result<i64, sqlx::Error> {
        // Safe: `Pin::table` is a literal name and a hash checked to be
        // 40 hex characters.
        Sql::dynamic(
            test_sql_id!(),
            format!("SELECT COUNT(*) FROM {}", pin.table("t")),
        )
        .query_scalar()
        .fetch_one(pool)
        .await
    }

    /// A writer with `t` created and one row committed, or `None` on a
    /// build without the dolt extensions.
    async fn seeded(db: &Path) -> Option<SqlitePool> {
        let w = writer(db).await;
        test_sql!("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&w)
            .await
            .unwrap();
        insert(&w, 1).await;
        commit(&w).await?;
        Some(w)
    }

    /// A search the browser hangs up on is dropped wherever it stands,
    /// inside the pool's hand-out of its connection too. The pool must
    /// keep that connection: a fresh one has lost what the reader set up
    /// on it.
    #[tokio::test]
    async fn a_cancelled_acquire_keeps_the_readers_connection() {
        use std::future::Future;
        let td = tempfile::tempdir().unwrap();
        let db = td.path().join("t.doltlite_db");
        let Some(_w) = seeded(&db).await else { return };
        let r = open_reader_on_main(&db).await.unwrap();
        test_sql!("ATTACH ':memory:' AS probe")
            .query()
            .execute(&r)
            .await
            .unwrap();
        let attached = || async {
            let ask =
                test_sql!("SELECT count(*) > 0 FROM pragma_database_list WHERE name = 'probe'")
                    .query_scalar::<bool>()
                    .fetch_one(&r);
            tokio::time::timeout(Duration::from_secs(10), ask)
                .await
                .expect("the pool lost its connection and gives out none")
                .unwrap()
        };
        for _ in 0..10 {
            // Back from the last read, so the acquire finds it idle.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while r.num_idle() == 0 {
                assert!(std::time::Instant::now() < deadline, "no idle connection");
                tokio::task::yield_now().await;
            }
            let mut acquire = std::pin::pin!(r.acquire());
            std::future::poll_fn(|cx| {
                let _ = acquire.as_mut().poll(cx);
                std::task::Poll::Ready(())
            })
            .await;
            assert!(attached().await, "the pool opened a new connection");
        }
    }

    /// Several connections on a doltlite store would each have a session of
    /// their own.
    #[tokio::test]
    async fn only_a_plain_file_is_read_by_several_at_once() {
        let td = tempfile::tempdir().unwrap();
        let store = td.path().join("t.doltlite_db");
        let Some(w) = seeded(&store).await else {
            return;
        };
        w.close().await;
        let refused = open_plain_readers(&store, 4).await.unwrap_err();
        assert!(refused.to_string().contains("not a plain SQLite file"));
    }

    /// A pinned read answers for the commit it names however the working
    /// set moves after it; a fresh pin, on the same long-lived connection
    /// and with nothing read in between, sees the new commit.
    #[tokio::test]
    async fn a_pinned_read_names_one_commit() {
        let td = tempfile::tempdir().unwrap();
        let db = td.path().join("t.doltlite_db");
        let Some(w) = seeded(&db).await else { return };
        let r = open_reader_on_main(&db).await.unwrap();
        let first = head(&r).await.unwrap().unwrap();
        assert_eq!(count_at(&r, &first).await.unwrap(), 1);

        insert(&w, 2).await;
        let working: i64 = test_sql!("SELECT COUNT(*) FROM t")
            .query_scalar()
            .fetch_one(&r)
            .await
            .unwrap();
        assert_eq!(working, 2, "the working set shows the uncommitted row");
        assert_eq!(count_at(&r, &first).await.unwrap(), 1, "the pin does not");
        assert_eq!(head(&r).await.unwrap().unwrap(), first);

        commit(&w).await.unwrap();
        let second = head(&r).await.unwrap().unwrap();
        assert_ne!(second, first, "HEAD moved on a connection already open");
        assert_eq!(count_at(&r, &second).await.unwrap(), 2);
        assert_eq!(count_at(&r, &first).await.unwrap(), 1);
    }

    /// A table committed after the reader opened reads pinned on that same
    /// connection, with no reopen. At a commit from before it existed it
    /// reads as missing, the same as one never created.
    #[tokio::test]
    async fn a_table_committed_after_the_reader_opened_reads_without_a_reopen() {
        let td = tempfile::tempdir().unwrap();
        let db = td.path().join("t.doltlite_db");
        let w = writer(&db).await;
        if commit(&w).await.is_none() && head(&w).await.unwrap().is_none() {
            return;
        }
        let r = open_reader_on_main(&db).await.unwrap();
        let born = head(&r)
            .await
            .unwrap()
            .expect("a store is born with a commit");
        let e = count_at(&r, &born).await.unwrap_err();
        assert!(is_missing_table(&e, "t"), "{e}");
        assert!(!is_missing_table(&e, "u"), "{e}");

        test_sql!("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&w)
            .await
            .unwrap();
        insert(&w, 1).await;
        commit(&w).await.unwrap();
        let first = head(&r).await.unwrap().unwrap();
        assert_ne!(first, born);
        assert_eq!(count_at(&r, &first).await.unwrap(), 1);
        let e = count_at(&r, &born).await.unwrap_err();
        assert!(is_missing_table(&e, "t"), "{e}");
        assert!(!is_missing_table(&e, "u"), "{e}");
    }

    /// Every way a read can name what the store lacks is one answer, and
    /// a statement that is simply wrong is none.
    #[tokio::test]
    async fn a_missing_table_or_column_is_one_answer_and_bad_sql_is_not() {
        use sqlx::Row;
        let td = tempfile::tempdir().unwrap();
        let w = writer(&td.path().join("t.doltlite_db")).await;
        test_sql!("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .query()
            .execute(&w)
            .await
            .unwrap();
        insert(&w, 1).await;
        let err = |sql: &'static str| {
            let w = w.clone();
            async move {
                Sql::dynamic(test_sql_id!(), sql)
                    .query()
                    .fetch_all(&w)
                    .await
                    .unwrap_err()
            }
        };
        assert_eq!(
            missing_schema(&err("SELECT * FROM u").await),
            Some(Missing::Table("u".into()))
        );
        assert_eq!(
            missing_schema(&err("SELECT nope FROM t").await),
            Some(Missing::Column("nope".into()))
        );
        assert_eq!(missing_schema(&err("SELEKT 1").await), None);
        let row = test_sql!("SELECT * FROM t")
            .query()
            .fetch_one(&w)
            .await
            .unwrap();
        let decoded = row.try_get::<i64, _>("nope").unwrap_err();
        assert_eq!(
            missing_schema(&decoded),
            Some(Missing::Column("nope".into()))
        );
    }

    /// A reader must never be the thing that creates the writer's file.
    #[tokio::test]
    async fn a_reader_does_not_create_the_file() {
        let td = tempfile::tempdir().unwrap();
        let db = td.path().join("absent.doltlite_db");
        assert!(open_reader_on_main(&db).await.is_err());
        assert!(!db.exists());
    }

    /// A commit read of a store that is missing, empty or not a doltlite
    /// file fails and leaves the directory as it was. Doltlite takes such a
    /// path as a plain file name, so an open that may create one would
    /// leave a stray `<store>@<hash>` beside it (#1494).
    #[tokio::test]
    async fn a_commit_read_of_a_store_that_is_not_there_leaves_no_file() {
        let td = tempfile::tempdir().unwrap();
        let db = td.path().join("t.doltlite_db");
        let Some(w) = seeded(&db).await else { return };
        let pin = head(&w).await.unwrap().unwrap();
        w.close().await;
        let kept = td.path().join("kept");
        std::fs::rename(&db, &kept).unwrap();
        let listing = || {
            let mut names: Vec<_> = std::fs::read_dir(td.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        for (state, bytes) in [
            ("missing", None),
            ("empty", Some(&b""[..])),
            ("not a store", Some(&b"x"[..])),
        ] {
            if let Some(bytes) = bytes {
                std::fs::write(&db, bytes).unwrap();
            }
            let before = listing();
            assert!(
                open_at(&db, &pin).await.is_err(),
                "{state}: the open succeeded"
            );
            assert_eq!(listing(), before, "{state}: the open left a file behind");
            let _ = std::fs::remove_file(&db);
        }
    }
}
