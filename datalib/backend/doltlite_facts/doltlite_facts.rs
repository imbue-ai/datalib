//! The doltlite behaviour Datalib depends on, one test per fact, grouped
//! by the section of `docs/dev/doltlite.md` that states it. A doltlite bump
//! that moves a fact fails here by name: fix the fact in doltlite.md, then
//! the test, then whatever in the tree leaned on it. Facts about a writer
//! and a reader in two processes live in
//! `//datalib/backend/etl:doltlite_two_process_test` instead, but for the
//! two about a reader's hold on the read lock, whose reader is the pinned CLI.
//!
//! Every store is a fresh tempdir file, and every connection is a single
//! sqlx connection, so the library under test is the one the pipeline
//! links. The shell's own behaviour is checked through the pinned CLI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use datalib_sql::{test_sql_id, Sql};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, Row, SqliteConnection};

// ── helpers ─────────────────────────────────────────────────────────

struct Store {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Store {
    fn new() -> Store {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.doltlite_db");
        Store { _dir: dir, path }
    }

    fn at(&self, rev: &str) -> String {
        format!("{}@{rev}", self.path.display())
    }

    fn size(&self) -> u64 {
        std::fs::metadata(&self.path).expect("stat store").len()
    }

    async fn rw(&self) -> SqliteConnection {
        connect(
            &self.path.display().to_string(),
            false,
            Duration::from_secs(5),
        )
        .await
    }

    async fn ro(&self) -> SqliteConnection {
        connect(
            &self.path.display().to_string(),
            true,
            Duration::from_secs(5),
        )
        .await
    }
}

async fn connect(filename: &str, read_only: bool, busy: Duration) -> SqliteConnection {
    try_connect(filename, read_only, busy)
        .await
        .unwrap_or_else(|e| panic!("open {filename}: {e}"))
}

async fn try_connect(
    filename: &str,
    read_only: bool,
    busy: Duration,
) -> Result<SqliteConnection, String> {
    let opts = SqliteConnectOptions::new()
        .filename(filename)
        .create_if_missing(!read_only)
        .read_only(read_only)
        .busy_timeout(busy);
    SqliteConnection::connect_with(&opts)
        .await
        .map_err(|e| e.to_string())
}

// Every statement below is written by this file with literal values, so
// splicing it is safe.
async fn exec(c: &mut SqliteConnection, sql: &str) -> Result<(), String> {
    Sql::dynamic(test_sql_id!(), sql)
        .query()
        .execute(&mut *c)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

async fn ok(c: &mut SqliteConnection, sql: &str) {
    exec(c, sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn text(c: &mut SqliteConnection, sql: &str) -> Option<String> {
    Sql::dynamic(test_sql_id!(), sql)
        .query_scalar::<Option<String>>()
        .fetch_one(&mut *c)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

async fn int(c: &mut SqliteConnection, sql: &str) -> i64 {
    Sql::dynamic(test_sql_id!(), sql)
        .query_scalar::<i64>()
        .fetch_one(&mut *c)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

async fn texts(c: &mut SqliteConnection, sql: &str) -> Vec<String> {
    let mut v: Vec<String> = Sql::dynamic(test_sql_id!(), sql)
        .query_scalar::<String>()
        .fetch_all(&mut *c)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    v.sort();
    v
}

async fn plan(c: &mut SqliteConnection, sql: &str) -> String {
    let explain = Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"));
    explain
        .query()
        .fetch_all(&mut *c)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join(" | ")
}

async fn commit(c: &mut SqliteConnection, msg: &str) -> String {
    text(c, &format!("SELECT dolt_commit('-Am', '{msg}')"))
        .await
        .expect("dolt_commit returns the new hash")
}

async fn head(c: &mut SqliteConnection) -> String {
    text(c, "SELECT commit_hash FROM dolt_log() LIMIT 1")
        .await
        .expect("a head commit")
}

fn err_contains(result: Result<(), String>, needle: &str) {
    match result {
        Ok(()) => panic!("expected an error containing {needle:?}, got success"),
        Err(e) => assert!(e.contains(needle), "expected {needle:?} in: {e}"),
    }
}

/// A store holding `t(id TEXT PRIMARY KEY, v INTEGER)` with rows `a`, `b`
/// committed once.
async fn store_with_rows() -> (Store, String) {
    let s = Store::new();
    let mut c = s.rw().await;
    ok(&mut c, "CREATE TABLE t (id TEXT PRIMARY KEY, v INTEGER)").await;
    ok(&mut c, "INSERT INTO t VALUES ('a', 1), ('b', 2)").await;
    let hash = commit(&mut c, "rows").await;
    c.close().await.expect("close");
    (s, hash)
}

fn cli() -> PathBuf {
    PathBuf::from(std::env::var("DOLTLITE_BIN").expect("DOLTLITE_BIN is set by the BUILD rule"))
        .canonicalize()
        .expect("the doltlite CLI is in runfiles")
}

fn shell(args: &[&str]) -> (bool, String) {
    let out = Command::new(cli())
        .args(args)
        .output()
        .expect("run doltlite");
    let mut both = String::from_utf8_lossy(&out.stdout).into_owned();
    both.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), both.trim().to_string())
}

fn sidecar_lock(store: &Path) -> PathBuf {
    let name = store.file_name().unwrap().to_string_lossy();
    store.with_file_name(format!(".{name}-lock"))
}

// ── Branches, HEAD and the working set ──────────────────────────────

mod branches {
    use super::*;

    #[tokio::test]
    async fn a_fresh_connection_lands_on_main() {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_checkout('-b', 'w')").await;
        c.close().await.unwrap();
        let mut again = s.rw().await;
        assert_eq!(
            text(&mut again, "SELECT active_branch()").await.as_deref(),
            Some("main")
        );
    }

    #[tokio::test]
    async fn the_working_set_belongs_to_the_branch() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "SELECT dolt_branch('w')").await;
        ok(&mut w, "SELECT dolt_connect_branch('w')").await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;

        let mut on_main = s.rw().await;
        assert_eq!(int(&mut on_main, "SELECT COUNT(*) FROM t").await, 2);
        assert_eq!(
            int(&mut on_main, "SELECT COUNT(*) FROM dolt_status").await,
            0
        );

        let mut also_on_w = s.rw().await;
        ok(&mut also_on_w, "SELECT dolt_connect_branch('w')").await;
        assert_eq!(
            int(&mut also_on_w, "SELECT COUNT(*) FROM t").await,
            3,
            "shared across connections on w"
        );
    }

    #[tokio::test]
    async fn connect_branch_writes_nothing_and_checkout_does() {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_branch('w')").await;
        c.close().await.unwrap();
        let before = s.size();

        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_connect_branch('w')").await;
        c.close().await.unwrap();
        assert_eq!(s.size(), before, "dolt_connect_branch grew the file");

        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_checkout('w')").await;
        c.close().await.unwrap();
        assert!(
            s.size() > before,
            "dolt_checkout no longer writes a working set"
        );
    }

    #[tokio::test]
    async fn a_missing_branch_is_an_error() {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        err_contains(
            exec(&mut c, "SELECT dolt_connect_branch('nope')").await,
            "branch not found",
        );
        err_contains(
            exec(&mut c, "SELECT dolt_checkout('nope')").await,
            "no such branch or table",
        );
    }

    #[tokio::test]
    async fn checkout_refuses_a_commit() {
        let (s, hash) = store_with_rows().await;
        let mut c = s.rw().await;
        err_contains(
            exec(&mut c, &format!("SELECT dolt_checkout('{hash}')")).await,
            "detached head",
        );
    }

    #[tokio::test]
    async fn the_procedures_are_functions_not_call() {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        assert!(exec(&mut c, "CALL DOLT_CHECKOUT('main')").await.is_err());
    }
}

// ── Locks and writers ───────────────────────────────────────────────

mod locks {
    use super::*;

    #[tokio::test]
    async fn a_second_writer_waits_then_is_locked_out() {
        let (s, _) = store_with_rows().await;
        let mut first = s.rw().await;
        ok(&mut first, "BEGIN").await;
        ok(&mut first, "INSERT INTO t VALUES ('c', 3)").await;

        let name = s.path.display().to_string();
        let mut second = connect(&name, false, Duration::from_millis(50)).await;
        err_contains(
            exec(&mut second, "INSERT INTO t VALUES ('d', 4)").await,
            "database is locked",
        );
        err_contains(
            exec(&mut second, "SELECT dolt_branch('x')").await,
            "database is busy: another connection holds the write lock",
        );

        ok(&mut first, "COMMIT").await;
        ok(&mut second, "INSERT INTO t VALUES ('d', 4)").await;
    }

    #[tokio::test]
    async fn the_lock_is_a_sidecar_file_beside_the_store() {
        let (s, _) = store_with_rows().await;
        assert!(
            sidecar_lock(&s.path).exists(),
            "no {}",
            sidecar_lock(&s.path).display()
        );
    }

    /// A read-only open holds the store's SHARED lock only to find where the
    /// log ends and replays without it, so a writer's `COMMIT` goes through
    /// while a reader opens a large store (dolthub/doltlite#5257). The reader
    /// stops at doltlite's own test hook between the two; one whose replay a
    /// commit overtook opens again and reads that commit.
    #[tokio::test]
    async fn a_read_only_open_replays_without_the_lock_and_a_commit_goes_through() {
        let s = Store::new();
        let mut c = s.rw().await;
        ok(&mut c, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").await;
        ok(
            &mut c,
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000) \
             INSERT INTO t SELECT i, printf('row %d', i) FROM n",
        )
        .await;
        commit(&mut c, "rows").await;
        c.close().await.unwrap();

        let probe = std::fs::File::open(&s.path).expect("open the store to probe its locks");
        let name = s.path.display().to_string();
        let mut writer = connect(&name, false, Duration::from_millis(200)).await;
        ok(&mut writer, "BEGIN").await;
        ok(&mut writer, "INSERT INTO t VALUES (0, 'new')").await;

        let mut reader = reader_paused_before_its_replay(&s);
        assert_eq!(
            shared_lock_holder(&probe),
            None,
            "the reader still holds the read lock while it replays"
        );
        ok(&mut writer, "COMMIT").await;
        reader.assert_still_paused();
        assert_eq!(int(&mut writer, "SELECT COUNT(*) FROM t").await, 20001);

        assert_eq!(reader.finish(), "20001");
        writer.close().await.unwrap();
        drop(probe);
    }

    /// SQLite's unix VFS takes SHARED as a read lock on this byte range.
    const SHARED_FIRST: i64 = 0x4000_0000 + 2;
    const SHARED_SIZE: i64 = 510;

    /// The pid of another process holding a lock on `probe`'s SHARED
    /// range. The caller keeps `probe` open until every connection of its
    /// own on the file is closed: closing any descriptor on a file drops
    /// every POSIX lock this process holds on it.
    fn shared_lock_holder(probe: &std::fs::File) -> Option<i32> {
        use rustix::process::{Flock, FlockOffsetType, FlockType};
        let wanted = Flock {
            start: SHARED_FIRST as u64,
            length: SHARED_SIZE as u64,
            pid: None,
            typ: FlockType::WriteLock,
            offset_type: FlockOffsetType::Set,
        };
        let held = rustix::process::fcntl_getlk(probe, &wanted).expect("F_GETLK");
        held.map(|lock| lock.pid.map_or(0, rustix::process::Pid::as_raw_pid))
    }

    /// A `doltlite` process opening the store read-only, waiting at
    /// `DOLTLITE_PAUSE_READONLY_OPEN_REPLAY` for as long as `pause` exists.
    /// Dropped without [`Paused::finish`], it is killed, so a failed test
    /// leaves no waiting process behind.
    struct Paused {
        child: Option<std::process::Child>,
        pause: PathBuf,
    }

    impl Paused {
        fn assert_still_paused(&mut self) {
            let exited = self.child.as_mut().unwrap().try_wait().unwrap();
            assert!(exited.is_none(), "the reader did not wait: {exited:?}");
        }

        fn finish(mut self) -> String {
            std::fs::remove_file(&self.pause).expect("remove the pause file");
            let out = self
                .child
                .take()
                .expect("not finished yet")
                .wait_with_output()
                .expect("wait for the reader");
            assert!(out.status.success(), "the reader failed: {}", out.status);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
    }

    impl Drop for Paused {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    const PAUSE_DEADLINE: Duration = Duration::from_secs(30);

    fn reader_paused_before_its_replay(s: &Store) -> Paused {
        let pause = s.path.with_extension("pause");
        // The hook takes an empty file for a missing one.
        std::fs::write(&pause, "x").expect("write the pause file");
        let ready = PathBuf::from(format!("{}.ready", pause.display()));
        let child = Command::new(cli())
            .args(["-readonly", &s.at("main"), "SELECT COUNT(*) FROM t"])
            .env("DOLTLITE_PAUSE_READONLY_OPEN_REPLAY", &pause)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start a doltlite reader");
        let mut reader = Paused {
            child: Some(child),
            pause,
        };
        let deadline = std::time::Instant::now() + PAUSE_DEADLINE;
        while !ready.exists() {
            let exited = reader.child.as_mut().unwrap().try_wait().unwrap();
            assert!(
                exited.is_none() && std::time::Instant::now() < deadline,
                "the reader never reached DOLTLITE_PAUSE_READONLY_OPEN_REPLAY (exited: \
                 {exited:?}); the hook moved or is gone, so restate this fact \
                 (docs/dev/doltlite.md § Locks and writers)"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        reader
    }

    /// Once a transaction has 64 MB of new chunks in memory, doltlite writes
    /// them to the store under EXCLUSIVE, and tries for that lock about 100
    /// times, 1 ms apart, without asking the busy handler. So a reader that
    /// holds SHARED for longer fails the transaction, whatever the busy
    /// timeout. This pins dolthub/doltlite#6638: a bump that fixes it fails here, and
    /// then docs/dev/doltlite.md § "Locks and writers" is what to correct.
    #[tokio::test]
    async fn a_transaction_past_64_mb_does_not_wait_out_the_busy_timeout_for_a_reader() {
        const BUSY: Duration = Duration::from_secs(20);
        let s = Store::new();
        let mut writer = connect(&s.path.display().to_string(), false, BUSY).await;
        ok(
            &mut writer,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v BLOB)",
        )
        .await;
        commit(&mut writer, "table").await;

        let probe = std::fs::File::open(&s.path).expect("open the store to probe its locks");
        let mut reader = CatchingUp::new(&s);
        reader.stop_holding_the_lock(&mut writer, &probe).await;

        // The rows are chunks only once they are flushed, here by `COMMIT`.
        let over_the_limit = random_rows(40_000);
        ok(&mut writer, &over_the_limit).await;
        let started = std::time::Instant::now();
        err_contains(exec(&mut writer, "COMMIT").await, "database is locked");
        let waited = started.elapsed();
        assert!(waited < BUSY / 2, "it waited {waited:?} of {BUSY:?}");
        assert_eq!(shared_lock_holder(&probe), Some(reader.pid()));

        reader.go_on();
        let _ = exec(&mut writer, "ROLLBACK").await;
        ok(&mut writer, "BEGIN").await;
        ok(&mut writer, &over_the_limit).await;
        ok(&mut writer, "COMMIT").await;
        writer.close().await.unwrap();
        drop(probe);
    }

    /// Inserts this many rows of 2,000 random bytes.
    fn random_rows(count: u32) -> String {
        format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count}) \
             INSERT INTO t (v) SELECT randomblob(2000) FROM n"
        )
    }

    /// A `doltlite -readonly` process with the store open, which takes SHARED
    /// when it is asked to read a store that has grown.
    struct CatchingUp {
        child: std::process::Child,
    }

    impl CatchingUp {
        fn new(s: &Store) -> CatchingUp {
            let child = Command::new(cli())
                .args(["-readonly", &s.path.display().to_string()])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("start a doltlite reader");
            let mut reader = CatchingUp { child };
            reader.ask();
            reader.answer();
            reader
        }

        fn pid(&self) -> i32 {
            self.child.id() as i32
        }

        fn ask(&mut self) {
            use std::io::Write;
            let stdin = self.child.stdin.as_mut().unwrap();
            writeln!(stdin, "SELECT COUNT(*) FROM t;").expect("ask the reader");
        }

        fn answer(&mut self) {
            use std::io::Read;
            let stdout = self.child.stdout.as_mut().unwrap();
            let mut byte = [0];
            while byte != *b"\n" {
                stdout.read_exact(&mut byte).expect("the reader's answer");
            }
        }

        fn signal(&self, signal: rustix::process::Signal) {
            let pid = rustix::process::Pid::from_child(&self.child);
            rustix::process::kill_process(pid, signal).expect("signal the reader");
        }

        fn go_on(&self) {
            self.signal(rustix::process::Signal::CONT);
        }

        /// Stop the reader where it holds SHARED, with a transaction open on
        /// `writer`. It lets go once it has read what the store grew by, so
        /// one stopped too late goes on and is asked again after more growth.
        async fn stop_holding_the_lock(
            &mut self,
            writer: &mut SqliteConnection,
            probe: &std::fs::File,
        ) {
            use rustix::process::{waitpid, Pid, Signal, WaitOptions};
            for _ in 0..10 {
                ok(writer, &random_rows(10_000)).await;
                commit(writer, "more to catch up with").await;
                ok(writer, "BEGIN").await;
                self.ask();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while shared_lock_holder(probe) != Some(self.pid())
                    && std::time::Instant::now() < deadline
                {
                    std::hint::spin_loop();
                }
                self.signal(Signal::STOP);
                waitpid(Some(Pid::from_child(&self.child)), WaitOptions::UNTRACED)
                    .expect("wait for the reader to stop");
                if shared_lock_holder(probe) == Some(self.pid()) {
                    return;
                }
                self.go_on();
                self.answer();
                ok(writer, "ROLLBACK").await;
            }
            panic!(
                "the reader never stopped holding SHARED: it no longer takes the lock to catch \
                 up, so restate this fact (docs/dev/doltlite.md § Locks and writers)"
            );
        }
    }

    impl Drop for CatchingUp {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// ── What a read-only connection may do ──────────────────────────────

mod read_only {
    use super::*;

    #[tokio::test]
    async fn it_refuses_every_write_including_a_branch_switch() {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_branch('w')").await;
        c.close().await.unwrap();

        let mut r = s.ro().await;
        let readonly = "attempt to write a readonly database";
        err_contains(
            exec(&mut r, "INSERT INTO t VALUES ('c', 3)").await,
            readonly,
        );
        err_contains(
            exec(&mut r, "SELECT dolt_connect_branch('w')").await,
            readonly,
        );
        err_contains(exec(&mut r, "SELECT dolt_checkout('w')").await, readonly);
    }

    #[tokio::test]
    async fn a_plain_select_reads_the_branch_working_set() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        let mut r = s.ro().await;
        assert_eq!(int(&mut r, "SELECT COUNT(*) FROM t").await, 3);
        assert_eq!(
            int(&mut r, "SELECT COUNT(*) FROM dolt_at_t('HEAD')").await,
            2
        );
    }

    #[tokio::test]
    async fn a_scalar_sees_another_connections_commit_without_a_table_read() {
        let (s, first) = store_with_rows().await;
        let mut r = s.ro().await;
        assert_eq!(
            text(&mut r, "SELECT dolt_hashof('HEAD')").await.as_deref(),
            Some(first.as_str())
        );

        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        let second = commit(&mut w, "more").await;

        assert_eq!(
            text(&mut r, "SELECT dolt_hashof('HEAD')").await.as_deref(),
            Some(second.as_str())
        );
    }

    #[tokio::test]
    async fn per_table_modules_are_registered_on_first_use() {
        let (s, _) = store_with_rows().await;
        let mut r = s.ro().await;
        let listed = "SELECT COUNT(*) FROM pragma_module_list WHERE name = 'dolt_at_t'";
        assert_eq!(
            int(&mut r, listed).await,
            0,
            "dolt_at_t is listed before any use"
        );

        let mut w = s.rw().await;
        ok(&mut w, "CREATE TABLE later (id TEXT PRIMARY KEY)").await;
        ok(&mut w, "INSERT INTO later VALUES ('x')").await;
        commit(&mut w, "later").await;
        int(&mut r, "SELECT COUNT(*) FROM sqlite_master").await;
        assert_eq!(
            int(&mut r, "SELECT COUNT(*) FROM dolt_at_later('HEAD')").await,
            1,
            "a table committed after the reader opened reads without a reopen"
        );
    }

    #[tokio::test]
    async fn a_per_table_module_is_named_as_its_table_is() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(&mut w, "CREATE TABLE Mixed_Case (id TEXT PRIMARY KEY)").await;
        ok(
            &mut w,
            "CREATE TABLE \"odd \"\"name\"\"\" (id TEXT PRIMARY KEY)",
        )
        .await;
        ok(&mut w, "INSERT INTO Mixed_Case VALUES ('x'), ('y')").await;
        ok(&mut w, "INSERT INTO \"odd \"\"name\"\"\" VALUES ('x')").await;
        commit(&mut w, "load").await;
        w.close().await.unwrap();

        let mut r = s.ro().await;
        for sql in [
            "SELECT COUNT(*) FROM dolt_at_Mixed_Case('HEAD')",
            "SELECT COUNT(*) FROM dolt_at_mixed_case('HEAD')",
            "SELECT COUNT(*) FROM \"dolt_at_Mixed_Case\"('HEAD')",
        ] {
            assert_eq!(int(&mut r, sql).await, 2, "{sql}");
        }
        assert_eq!(
            int(
                &mut r,
                "SELECT COUNT(*) FROM \"dolt_at_odd \"\"name\"\"\"('HEAD')"
            )
            .await,
            1,
            "a quoted module name reaches a table no bare identifier can name"
        );
        err_contains(
            exec(&mut r, "SELECT COUNT(*) FROM \"dolt_at_Absent\"('HEAD')").await,
            "no such table: dolt_at_Absent",
        );
    }

    #[tokio::test]
    async fn a_held_read_transaction_is_one_commit() {
        let (s, _) = store_with_rows().await;
        let mut r = s.ro().await;
        ok(&mut r, "BEGIN").await;
        assert_eq!(int(&mut r, "SELECT COUNT(*) FROM t").await, 2);

        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        commit(&mut w, "more").await;

        assert_eq!(int(&mut r, "SELECT COUNT(*) FROM t").await, 2);
        ok(&mut r, "COMMIT").await;
        assert_eq!(int(&mut r, "SELECT COUNT(*) FROM t").await, 3);
    }

    #[tokio::test]
    async fn a_read_only_open_never_creates_the_file() {
        let s = Store::new();
        let name = s.path.display().to_string();
        assert!(try_connect(&name, true, Duration::from_secs(1))
            .await
            .is_err());
        assert!(!s.path.exists());
    }
}

// ── Opening a revision by path ──────────────────────────────────────

mod revision_by_path {
    use super::*;

    /// A name that does not begin `file:` is a file name, whatever is in it,
    /// and the revision is still found after it.
    #[tokio::test]
    async fn a_name_without_file_is_literal_and_still_takes_a_revision() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("x%41y?z#w@v");
        std::fs::create_dir(&dir).expect("mkdir");
        std::fs::create_dir(root.path().join("xAy")).expect("mkdir");
        let store = dir.join("store.doltlite_db");
        let name = store.display().to_string();

        let mut w = connect(&name, false, Duration::from_secs(5)).await;
        ok(&mut w, "CREATE TABLE t (id TEXT PRIMARY KEY)").await;
        ok(&mut w, "INSERT INTO t VALUES ('a')").await;
        let hash = commit(&mut w, "a row").await;
        w.close().await.expect("close");
        assert!(store.is_file(), "nothing at {name}");

        let mut d = connect(&format!("{name}@{hash}"), true, Duration::from_secs(5)).await;
        assert_eq!(int(&mut d, "SELECT COUNT(*) FROM t").await, 1);
        assert_eq!(text(&mut d, "SELECT active_branch()").await, None);
    }

    #[tokio::test]
    async fn a_commit_opens_detached_read_only_and_indexed() {
        let (s, first) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        commit(&mut w, "more").await;

        let mut d = connect(&s.at(&first), true, Duration::from_secs(5)).await;
        assert_eq!(text(&mut d, "SELECT active_branch()").await, None);
        assert_eq!(int(&mut d, "SELECT COUNT(*) FROM t").await, 2);
        assert_eq!(
            text(&mut d, "SELECT dolt_hashof('HEAD')").await.as_deref(),
            Some(first.as_str())
        );
        assert_eq!(int(&mut d, "SELECT COUNT(*) FROM dolt_log()").await, 2);
        err_contains(
            exec(&mut d, "INSERT INTO t VALUES ('z', 9)").await,
            "attempt to write a readonly database",
        );
        let p = plan(&mut d, "SELECT * FROM t WHERE id = 'a'").await;
        assert!(
            p.contains("SEARCH t USING"),
            "a detached open did not use the key: {p}"
        );
    }

    #[tokio::test]
    async fn a_detached_open_stays_put_when_the_branch_moves() {
        let (s, tip) = store_with_rows().await;
        let mut d = connect(&s.at(&tip), true, Duration::from_secs(5)).await;
        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        commit(&mut w, "more").await;
        assert_eq!(int(&mut d, "SELECT COUNT(*) FROM t").await, 2);
    }

    #[tokio::test]
    async fn a_tag_and_an_ancestor_open_detached_too() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "SELECT dolt_tag('v1')").await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        commit(&mut w, "more").await;
        for rev in ["v1", "main~1"] {
            let mut d = connect(&s.at(rev), true, Duration::from_secs(5)).await;
            assert_eq!(text(&mut d, "SELECT active_branch()").await, None, "{rev}");
            assert_eq!(int(&mut d, "SELECT COUNT(*) FROM t").await, 2, "{rev}");
        }
    }

    /// Every reader opens this way, and reader queries lean on `IN (…)`,
    /// `IN (SELECT value FROM json_each(?))` and `DISTINCT`. Through 0.50.13
    /// a detached open refused all three as writes (dolthub/doltlite#3392).
    #[tokio::test]
    async fn a_detached_open_runs_queries_that_need_an_ephemeral_table() {
        let (s, commit) = store_with_rows().await;
        let mut d = connect(&s.at(&commit), true, Duration::from_secs(5)).await;
        assert_eq!(
            int(&mut d, "SELECT COUNT(*) FROM t WHERE id IN ('a', 'b')").await,
            2
        );
        assert_eq!(
            int(
                &mut d,
                "SELECT COUNT(*) FROM t WHERE id IN (SELECT value FROM json_each('[\"a\"]'))"
            )
            .await,
            1
        );
        assert_eq!(
            texts(&mut d, "SELECT DISTINCT CAST(v AS TEXT) FROM t").await,
            vec!["1", "2"]
        );
        assert_eq!(int(&mut d, "SELECT COUNT(DISTINCT v) FROM t").await, 2);
    }

    #[tokio::test]
    async fn a_branch_opens_read_only_by_path() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "SELECT dolt_branch('w')").await;
        let mut r = connect(&s.at("w"), true, Duration::from_secs(5)).await;
        assert_eq!(
            text(&mut r, "SELECT active_branch()").await.as_deref(),
            Some("w")
        );
    }

    #[tokio::test]
    async fn a_missing_revision_fails_the_open() {
        let (s, _) = store_with_rows().await;
        let e = try_connect(&s.at("nope"), true, Duration::from_secs(1))
            .await
            .expect_err("opened a revision that does not exist");
        assert!(e.contains("not found"), "{e}");
    }

    /// The shell switches branches itself after it opens, so under
    /// `-readonly` its `@` spelling fails and `/` is the one that works.
    #[tokio::test]
    async fn the_shell_opens_a_revision_with_a_slash_not_an_at() {
        let (s, first) = store_with_rows().await;
        let store = s.path.display().to_string();
        let sql = "SELECT quote(active_branch()) || '|' || COUNT(*) FROM t";
        let (slash_ok, slash) = shell(&["-readonly", &format!("{store}/{first}"), sql]);
        assert!(slash_ok, "{slash}");
        assert_eq!(slash, "NULL|2");
        let (at_ok, at) = shell(&["-readonly", &format!("{store}@{first}"), sql]);
        assert!(!at_ok, "the shell now accepts @ under -readonly: {at}");
    }
}

// ── Diffs ───────────────────────────────────────────────────────────

mod diffs {
    use super::*;

    /// Four commits on `t`: a and b added; a modified; c added.
    async fn history() -> (Store, [String; 3]) {
        let (s, c1) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "UPDATE t SET v = 10 WHERE id = 'a'").await;
        let c2 = commit(&mut w, "modify a").await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        let c3 = commit(&mut w, "add c").await;
        (s, [c1, c2, c3])
    }

    const ROW: &str = "coalesce(to_id, from_id) || ':' || diff_type";

    #[tokio::test]
    async fn refs_as_arguments_or_as_ref_filters_agree() {
        let (s, [c1, _, c3]) = history().await;
        let mut r = s.ro().await;
        let args = texts(
            &mut r,
            &format!("SELECT {ROW} FROM dolt_diff_t('{c1}', '{c3}')"),
        )
        .await;
        assert_eq!(args, vec!["a:modified", "c:added"]);
        let by_ref =
            format!("SELECT {ROW} FROM dolt_diff_t WHERE from_ref = '{c1}' AND to_ref = '{c3}'");
        assert_eq!(texts(&mut r, &by_ref).await, args);
    }

    /// `from_commit` / `to_commit` filter the walk of adjacent pairs, so
    /// a pair of commits that are not adjacent matches no row.
    #[tokio::test]
    async fn commit_filters_match_only_an_adjacent_pair() {
        let (s, [c1, c2, c3]) = history().await;
        let mut r = s.ro().await;
        let by_commit = |from: &str, to: &str| {
            format!(
                "SELECT {ROW} FROM dolt_diff_t WHERE from_commit = '{from}' AND to_commit = '{to}'"
            )
        };
        assert_eq!(texts(&mut r, &by_commit(&c2, &c3)).await, vec!["c:added"]);
        assert_eq!(
            texts(&mut r, &by_commit(&c1, &c3)).await,
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn a_range_is_one_comparison() {
        let (s, [c1, _, c3]) = history().await;
        let mut r = s.ro().await;
        let range = format!("FROM dolt_diff_t WHERE from_ref = '{c1}..{c3}'");
        assert_eq!(
            texts(&mut r, &format!("SELECT {ROW} {range}")).await,
            vec!["a:modified", "c:added"]
        );
        assert_eq!(
            texts(&mut r, &format!("SELECT DISTINCT to_commit {range}")).await,
            vec![c3]
        );
    }

    #[tokio::test]
    async fn no_refs_walks_every_adjacent_pair() {
        let (s, _) = history().await;
        let mut r = s.ro().await;
        assert_eq!(
            texts(&mut r, &format!("SELECT {ROW} FROM dolt_diff_t")).await,
            vec!["a:added", "a:modified", "b:added", "c:added"]
        );
    }

    #[tokio::test]
    async fn diff_type_is_added_modified_or_removed() {
        let (s, _) = history().await;
        let mut w = s.rw().await;
        ok(&mut w, "DELETE FROM t WHERE id = 'b'").await;
        commit(&mut w, "remove b").await;
        let kinds = texts(&mut w, "SELECT DISTINCT diff_type FROM dolt_diff_t").await;
        assert_eq!(kinds, vec!["added", "modified", "removed"]);
    }

    /// `dolt_diff_summary` names a table added or dropped between two
    /// commits with `''`, not NULL, on the side it is missing from, and
    /// says which by `diff_type`: `added` or `dropped`.
    #[tokio::test]
    async fn a_summary_names_an_added_or_dropped_table_with_an_empty_string() {
        let s = Store::new();
        let mut w = s.rw().await;
        let before = head(&mut w).await;
        ok(&mut w, "CREATE TABLE u (id TEXT PRIMARY KEY)").await;
        ok(&mut w, "INSERT INTO u VALUES ('a')").await;
        let added = commit(&mut w, "add u").await;
        ok(&mut w, "DROP TABLE u").await;
        let dropped = commit(&mut w, "drop u").await;
        let row = |from: &str, to: &str| {
            format!(
                "SELECT quote(from_table_name) || ' ' || quote(to_table_name) || ' ' || diff_type \
                 FROM dolt_diff_summary WHERE from_ref = '{from}' AND to_ref = '{to}'"
            )
        };
        assert_eq!(
            texts(&mut w, &row(&before, &added)).await,
            vec!["'' 'u' added"]
        );
        assert_eq!(
            texts(&mut w, &row(&added, &dropped)).await,
            vec!["'u' '' dropped"]
        );
    }

    /// `dolt_patch` names every difference in the database, whatever
    /// table it is in: its statements turn the one tree into the other.
    #[tokio::test]
    async fn a_patch_run_on_the_first_commit_makes_the_second() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "CREATE TABLE goes (id TEXT PRIMARY KEY)").await;
        ok(&mut w, "INSERT INTO goes VALUES ('g')").await;
        let from = commit(&mut w, "before").await;
        ok(&mut w, "DELETE FROM t WHERE id = 'a'").await;
        ok(&mut w, "UPDATE t SET v = 20 WHERE id = 'b'").await;
        ok(&mut w, "INSERT INTO t VALUES ('it''s new', 3)").await;
        ok(&mut w, "DROP TABLE goes").await;
        ok(&mut w, "CREATE TABLE comes (id TEXT PRIMARY KEY, n INT)").await;
        ok(&mut w, "INSERT INTO comes VALUES ('c', 1)").await;
        let to = commit(&mut w, "after").await;

        let statements = |args: &str| {
            format!("SELECT statement FROM dolt_patch({args}) ORDER BY statement_order")
        };
        let patch = texts(&mut w, &statements(&format!("'{from}', '{to}'"))).await;
        ok(
            &mut w,
            &format!("SELECT dolt_checkout('-b', 'patched', '{from}')"),
        )
        .await;
        for statement in &patch {
            ok(&mut w, statement).await;
        }
        let made = commit(&mut w, "patched").await;
        let tree = |at: &str| format!("SELECT dolt_hashof_db('{at}')");
        assert_eq!(
            text(&mut w, &tree(&made)).await,
            text(&mut w, &tree(&to)).await,
            "{patch:#?}"
        );

        let one_table = texts(&mut w, &statements(&format!("'{from}', '{to}', 'comes'"))).await;
        assert!(!one_table.is_empty() && one_table.len() < patch.len());
        assert!(
            one_table.iter().all(|s| s.contains("comes")),
            "{one_table:?}"
        );
        let range = texts(&mut w, &statements(&format!("'{from}..{to}'"))).await;
        assert_eq!(range, patch);
    }

    #[tokio::test]
    async fn an_unchanged_row_is_no_change() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "INSERT OR REPLACE INTO t VALUES ('a', 1), ('b', 2)").await;
        ok(&mut w, "DELETE FROM t WHERE id = 'b'").await;
        ok(&mut w, "INSERT INTO t VALUES ('b', 2)").await;
        assert_eq!(int(&mut w, "SELECT COUNT(*) FROM dolt_status").await, 0);
        err_contains(
            exec(&mut w, "SELECT dolt_commit('-Am', 'nothing')").await,
            "nothing to commit",
        );
    }

    #[tokio::test]
    async fn a_new_store_with_nothing_in_it_has_nothing_to_commit() {
        let s = Store::new();
        let mut w = s.rw().await;
        err_contains(
            exec(&mut w, "SELECT dolt_commit('-Am', 'empty')").await,
            "nothing to commit",
        );
    }

    /// The SQLite mirrors drop and refill a keyless table; the diff pairs
    /// rows by rowid, so one row gone reads as a run of `modified`.
    #[tokio::test]
    async fn a_keyless_table_diffs_by_rowid() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(&mut w, "CREATE TABLE k (name TEXT)").await;
        ok(
            &mut w,
            "INSERT INTO k VALUES ('alpha'), ('beta'), ('delta'), ('epsilon')",
        )
        .await;
        commit(&mut w, "one").await;
        ok(&mut w, "DROP TABLE k").await;
        ok(&mut w, "CREATE TABLE k (name TEXT)").await;
        ok(
            &mut w,
            "INSERT INTO k VALUES ('alpha'), ('delta'), ('epsilon'), ('gamma')",
        )
        .await;
        commit(&mut w, "two").await;
        let rows = texts(
            &mut w,
            "SELECT diff_type || ':' || from_name || '>' || to_name FROM dolt_diff_k('HEAD~1', 'HEAD')",
        )
        .await;
        assert_eq!(
            rows,
            vec![
                "modified:beta>delta",
                "modified:delta>epsilon",
                "modified:epsilon>gamma"
            ]
        );
    }

    #[tokio::test]
    async fn history_seeks_a_text_primary_key() {
        let (s, _) = history().await;
        let mut r = s.ro().await;
        let by_key = plan(&mut r, "SELECT * FROM dolt_history_t WHERE id = 'a'").await;
        let by_value = plan(&mut r, "SELECT * FROM dolt_history_t WHERE v = 1").await;
        assert_ne!(
            by_key, by_value,
            "history no longer pushes the key down: {by_key}"
        );
        assert_eq!(
            int(&mut r, "SELECT COUNT(*) FROM dolt_history_t WHERE id = 'a'").await,
            3
        );
    }

    #[tokio::test]
    async fn a_diff_follows_a_rename() {
        let (s, before) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "ALTER TABLE t RENAME TO u").await;
        commit(&mut w, "rename").await;
        let rows = texts(
            &mut w,
            &format!("SELECT diff_type FROM dolt_diff_u('{before}', 'HEAD')"),
        )
        .await;
        assert_eq!(rows, Vec::<String>::new(), "the rows did not change");
    }

    /// A table keyed `(doc, id)` diffs one row per key with both columns on
    /// each side, and a row moved to another document is one removed and
    /// one added: its key changed. A scan reading
    /// `coalesce(to_doc, from_doc)` names both documents.
    #[tokio::test]
    async fn a_composite_key_diffs_each_row_and_a_move_is_a_remove_and_an_add() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE g (doc TEXT NOT NULL, id TEXT NOT NULL, v INTEGER, \
             PRIMARY KEY (doc, id))",
        )
        .await;
        ok(
            &mut w,
            "INSERT INTO g VALUES ('d1', 'a', 1), ('d1', 'b', 2), ('d2', 'c', 3)",
        )
        .await;
        let before = commit(&mut w, "rows").await;
        ok(&mut w, "UPDATE g SET v = 10 WHERE doc = 'd1' AND id = 'a'").await;
        ok(&mut w, "UPDATE g SET doc = 'd2' WHERE id = 'b'").await;
        commit(&mut w, "edit a, move b").await;
        let rows = texts(
            &mut w,
            &format!(
                "SELECT coalesce(from_doc, '-') || '>' || coalesce(to_doc, '-') || ':' \
                 || coalesce(to_id, from_id) || ':' || diff_type \
                 FROM dolt_diff_g('{before}', 'HEAD')"
            ),
        )
        .await;
        assert_eq!(
            rows,
            vec!["->d2:b:added", "d1>-:b:removed", "d1>d1:a:modified"]
        );
    }
}

// ── Reverting a commit ──────────────────────────────────────────────

mod revert {
    use super::*;

    /// `t` with rows `a`, `b` committed, then `c` added in a commit of its
    /// own, then `d` in another: `(store, hash of "add c")`.
    async fn store_with_three_commits() -> (Store, String) {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        ok(&mut c, "INSERT INTO t VALUES ('c', 3)").await;
        let add_c = commit(&mut c, "add c").await;
        ok(&mut c, "INSERT INTO t VALUES ('d', 4)").await;
        commit(&mut c, "add d").await;
        c.close().await.unwrap();
        (s, add_c)
    }

    #[tokio::test]
    async fn a_revert_is_a_new_commit_undoing_one_that_need_not_be_head() {
        let (s, add_c) = store_with_three_commits().await;
        let mut c = s.rw().await;
        let reverted = text(&mut c, &format!("SELECT dolt_revert('{add_c}')"))
            .await
            .expect("dolt_revert returns the new hash");
        assert_eq!(head(&mut c).await, reverted);
        assert_eq!(texts(&mut c, "SELECT id FROM t").await, ["a", "b", "d"]);
        assert_eq!(
            text(&mut c, "SELECT message FROM dolt_log() LIMIT 1").await,
            Some(format!("Revert \"add c\"\n\nThis reverts commit {add_c}."))
        );
        assert_eq!(
            texts(&mut c, "SELECT table_name FROM dolt_status").await,
            Vec::<String>::new(),
            "the revert leaves nothing uncommitted"
        );
    }

    #[tokio::test]
    async fn a_revert_is_refused_when_a_later_commit_changed_the_same_row() {
        let (s, add_c) = store_with_three_commits().await;
        let mut c = s.rw().await;
        ok(&mut c, "UPDATE t SET v = 30 WHERE id = 'c'").await;
        commit(&mut c, "change c").await;
        let before = head(&mut c).await;
        err_contains(
            exec(&mut c, &format!("SELECT dolt_revert('{add_c}')")).await,
            "conflicts detected",
        );
        assert_eq!(
            head(&mut c).await,
            before,
            "a refused revert commits nothing"
        );
        assert_eq!(
            int(&mut c, "SELECT v FROM t WHERE id = 'c'").await,
            30,
            "and changes nothing"
        );
    }

    #[tokio::test]
    async fn a_revert_of_a_reverted_commit_is_nothing_to_commit_and_a_revert_of_the_revert_restores(
    ) {
        let (s, add_c) = store_with_three_commits().await;
        let mut c = s.rw().await;
        let undo = text(&mut c, &format!("SELECT dolt_revert('{add_c}')"))
            .await
            .unwrap();
        err_contains(
            exec(&mut c, &format!("SELECT dolt_revert('{add_c}')")).await,
            "nothing to commit",
        );
        ok(&mut c, &format!("SELECT dolt_revert('{undo}')")).await;
        assert_eq!(
            texts(&mut c, "SELECT id FROM t").await,
            ["a", "b", "c", "d"]
        );
    }

    #[tokio::test]
    async fn a_revert_is_refused_over_an_uncommitted_change() {
        let (s, add_c) = store_with_three_commits().await;
        let mut c = s.rw().await;
        ok(&mut c, "INSERT INTO t VALUES ('e', 5)").await;
        err_contains(
            exec(&mut c, &format!("SELECT dolt_revert('{add_c}')")).await,
            "Your local changes would be overwritten by revert",
        );
        assert_eq!(
            texts(&mut c, "SELECT id FROM t").await,
            ["a", "b", "c", "d", "e"]
        );
    }
}

// ── Drafting on a branch ────────────────────────────────────────────

mod drafts {
    use super::*;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// `p(id TEXT PRIMARY KEY, name TEXT, note TEXT)` holding Riker and
    /// Worf, committed, with a branch `draft` cut there:
    /// `(store, hash of the cut)`.
    async fn store_with_draft() -> (Store, String) {
        let s = Store::new();
        let mut c = s.rw().await;
        ok(
            &mut c,
            "CREATE TABLE p (id TEXT PRIMARY KEY, name TEXT, note TEXT)",
        )
        .await;
        ok(
            &mut c,
            "INSERT INTO p VALUES ('r', 'Riker', 'x'), ('w', 'Worf', 'y')",
        )
        .await;
        let cut = commit(&mut c, "base").await;
        ok(&mut c, "SELECT dolt_branch('draft')").await;
        c.close().await.unwrap();
        (s, cut)
    }

    async fn on_draft(s: &Store) -> SqliteConnection {
        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_connect_branch('draft')").await;
        c
    }

    async fn name_of(c: &mut SqliteConnection, id: &str) -> Option<String> {
        text(c, &format!("SELECT name FROM p WHERE id = '{id}'")).await
    }

    /// The draft renames Riker and commits; `main` changes `column` of
    /// Riker's row to `value` and commits.
    async fn both_edit_riker(s: &Store, column: &str, value: &str) {
        let mut d = on_draft(s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        commit(&mut d, "rename").await;
        d.close().await.unwrap();
        let mut m = s.rw().await;
        ok(
            &mut m,
            &format!("UPDATE p SET {column} = '{value}' WHERE id = 'r'"),
        )
        .await;
        commit(&mut m, "edit on main").await;
        m.close().await.unwrap();
    }

    async fn parents_of_head(c: &mut SqliteConnection) -> i64 {
        int(
            c,
            "SELECT COUNT(*) FROM dolt_commit_ancestors
              WHERE commit_hash = (SELECT commit_hash FROM dolt_log() LIMIT 1)",
        )
        .await
    }

    #[tokio::test]
    async fn an_uncommitted_write_on_a_branch_outlives_its_connection() {
        let (s, _) = store_with_draft().await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        d.close().await.unwrap();

        let mut again = on_draft(&s).await;
        assert_eq!(
            name_of(&mut again, "r").await.as_deref(),
            Some("Will Riker")
        );
        assert_eq!(
            texts(&mut again, "SELECT table_name FROM dolt_status").await,
            ["p"],
            "still uncommitted"
        );
        let mut m = s.rw().await;
        assert_eq!(name_of(&mut m, "r").await.as_deref(), Some("Riker"));
    }

    #[tokio::test]
    async fn a_hard_reset_on_main_leaves_another_branchs_uncommitted_rows() {
        let (s, _) = store_with_draft().await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        d.close().await.unwrap();

        let mut m = s.rw().await;
        ok(&mut m, "INSERT INTO p VALUES ('t', 'Troi', 'z')").await;
        ok(&mut m, "SELECT dolt_reset('--hard')").await;
        ok(&mut m, "SELECT dolt_clean()").await;
        m.close().await.unwrap();

        let mut d = on_draft(&s).await;
        assert_eq!(name_of(&mut d, "r").await.as_deref(), Some("Will Riker"));
    }

    #[tokio::test]
    async fn a_diff_to_working_reads_the_uncommitted_rows() {
        let (s, cut) = store_with_draft().await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        let rows: Vec<(String, String, String)> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT from_name, to_name, diff_type FROM dolt_diff_p('{cut}', 'WORKING')"),
        )
        .query_as()
        .fetch_all(&mut d)
        .await
        .unwrap();
        assert_eq!(
            rows,
            [(
                "Riker".to_string(),
                "Will Riker".to_string(),
                "modified".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn merge_base_names_the_commit_a_branch_was_cut_from() {
        let (s, cut) = store_with_draft().await;
        both_edit_riker(&s, "note", "first officer").await;
        let mut m = s.rw().await;
        assert_eq!(
            text(&mut m, "SELECT dolt_merge_base('draft', 'main')").await,
            Some(cut)
        );
    }

    #[tokio::test]
    async fn a_merge_takes_a_branchs_commits_not_its_uncommitted_rows() {
        let (s, _) = store_with_draft().await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        d.close().await.unwrap();

        let mut m = s.rw().await;
        assert_eq!(
            text(&mut m, "SELECT dolt_merge('draft')").await.as_deref(),
            Some("Already up to date")
        );
        assert_eq!(name_of(&mut m, "r").await.as_deref(), Some("Riker"));
    }

    #[tokio::test]
    async fn a_merge_into_a_branch_with_uncommitted_rows_is_refused() {
        let (s, _) = store_with_draft().await;
        both_edit_riker(&s, "note", "first officer").await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET note = 'dirty' WHERE id = 'w'").await;
        err_contains(
            exec(&mut d, "SELECT dolt_merge('main')").await,
            "uncommitted changes",
        );
    }

    #[tokio::test]
    async fn edits_to_different_columns_of_one_row_merge_cleanly() {
        let (s, _) = store_with_draft().await;
        both_edit_riker(&s, "note", "first officer").await;
        let mut m = s.rw().await;
        ok(&mut m, "SELECT dolt_merge('draft')").await;
        let row: (String, String) = test_sql!("SELECT name, note FROM p WHERE id = 'r'")
            .query_as()
            .fetch_one(&mut m)
            .await
            .unwrap();
        assert_eq!(row, ("Will Riker".into(), "first officer".into()));
        assert_eq!(parents_of_head(&mut m).await, 2, "a merge commit");
    }

    #[tokio::test]
    async fn a_merge_that_conflicts_outside_a_transaction_changes_nothing() {
        let (s, _) = store_with_draft().await;
        both_edit_riker(&s, "name", "Number One").await;
        let mut m = s.rw().await;
        let before = head(&mut m).await;
        err_contains(
            exec(&mut m, "SELECT dolt_merge('draft')").await,
            "conflicts detected",
        );
        assert_eq!(head(&mut m).await, before);
        assert_eq!(name_of(&mut m, "r").await.as_deref(), Some("Number One"));
    }

    /// Why a draft's save ends its transaction with `COMMIT` itself.
    #[tokio::test]
    async fn dolt_commit_inside_begin_leaves_the_transaction_open() {
        let (s, _) = store_with_draft().await;
        let mut m = s.rw().await;
        ok(&mut m, "BEGIN").await;
        ok(&mut m, "UPDATE p SET note = 'kept' WHERE id = 'r'").await;
        let saved = commit(&mut m, "kept").await;
        ok(&mut m, "BEGIN").await;
        ok(&mut m, "UPDATE p SET note = 'undone' WHERE id = 'r'").await;
        ok(&mut m, "ROLLBACK").await;
        err_contains(exec(&mut m, "ROLLBACK").await, "no transaction is active");

        assert_eq!(
            text(&mut m, "SELECT note FROM p WHERE id = 'r'")
                .await
                .as_deref(),
            Some("kept")
        );
        assert_eq!(head(&mut m).await, saved);
    }

    #[tokio::test]
    async fn inside_a_transaction_a_conflict_resolves_as_theirs_and_commits() {
        let (s, _) = store_with_draft().await;
        both_edit_riker(&s, "name", "Number One").await;
        let mut m = s.rw().await;
        ok(&mut m, "BEGIN").await;
        err_contains(
            exec(&mut m, "SELECT dolt_merge('draft')").await,
            "Merge has 1 conflict(s)",
        );
        let sides: (String, String, String) =
            test_sql!("SELECT base_name, our_name, their_name FROM dolt_conflicts_p")
                .query_as()
                .fetch_one(&mut m)
                .await
                .unwrap();
        assert_eq!(
            sides,
            ("Riker".into(), "Number One".into(), "Will Riker".into())
        );
        ok(&mut m, "SELECT dolt_conflicts_resolve('--theirs', 'p')").await;
        assert_eq!(int(&mut m, "SELECT COUNT(*) FROM dolt_conflicts").await, 0);
        commit(&mut m, "save").await;
        ok(&mut m, "COMMIT").await;

        assert_eq!(name_of(&mut m, "r").await.as_deref(), Some("Will Riker"));
        assert_eq!(parents_of_head(&mut m).await, 2, "a merge commit");
    }

    #[tokio::test]
    async fn a_squash_merge_stages_and_the_commit_after_it_has_one_parent() {
        let (s, _) = store_with_draft().await;
        both_edit_riker(&s, "note", "first officer").await;
        let mut m = s.rw().await;
        err_contains(
            exec(&mut m, "SELECT dolt_merge('--squash', '--commit', 'draft')").await,
            "cannot be used together",
        );
        let main_before = head(&mut m).await;
        assert_eq!(
            int(&mut m, "SELECT dolt_merge('--squash', 'draft')").await,
            0
        );
        assert_eq!(head(&mut m).await, main_before, "staged, not committed");
        assert_eq!(
            texts(&mut m, "SELECT table_name FROM dolt_status WHERE staged").await,
            ["p"]
        );
        commit(&mut m, "save").await;
        assert_eq!(parents_of_head(&mut m).await, 1);
        assert_eq!(
            text(
                &mut m,
                "SELECT parent_hash FROM dolt_commit_ancestors
                  WHERE commit_hash = (SELECT commit_hash FROM dolt_log() LIMIT 1)"
            )
            .await,
            Some(main_before)
        );
        assert_eq!(
            texts(
                &mut m,
                "SELECT message FROM dolt_log() WHERE message NOT LIKE 'Initialize data repository%'"
            )
            .await,
            ["base", "edit on main", "save"],
            "the draft's own commits are not on main"
        );
    }

    #[tokio::test]
    async fn a_merge_commit_and_a_squash_both_revert() {
        for (how, staged) in [("'draft'", false), ("'--squash', 'draft'", true)] {
            let (s, _) = store_with_draft().await;
            both_edit_riker(&s, "note", "first officer").await;
            let mut m = s.rw().await;
            ok(&mut m, &format!("SELECT dolt_merge({how})")).await;
            if staged {
                commit(&mut m, "save").await;
            }
            let save = head(&mut m).await;
            ok(&mut m, &format!("SELECT dolt_revert('{save}')")).await;
            let row: (String, String) = test_sql!("SELECT name, note FROM p WHERE id = 'r'")
                .query_as()
                .fetch_one(&mut m)
                .await
                .unwrap();
            assert_eq!(row, ("Riker".into(), "first officer".into()), "{how}");
        }
    }

    #[tokio::test]
    async fn dash_d_refuses_unmerged_commits_and_capital_d_drops_them_with_the_working_set() {
        let (s, _) = store_with_draft().await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        commit(&mut d, "rename").await;
        d.close().await.unwrap();

        let mut m = s.rw().await;
        err_contains(
            exec(&mut m, "SELECT dolt_branch('-d', 'draft')").await,
            "branch is not fully merged",
        );
        m.close().await.unwrap();
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET note = 'dirty' WHERE id = 'r'").await;
        d.close().await.unwrap();

        let mut m = s.rw().await;
        ok(&mut m, "SELECT dolt_branch('-D', 'draft')").await;
        assert_eq!(
            texts(&mut m, "SELECT name FROM dolt_branches").await,
            ["main"]
        );
        ok(&mut m, "SELECT dolt_branch('draft')").await;
        m.close().await.unwrap();
        let mut d = on_draft(&s).await;
        assert_eq!(
            int(&mut d, "SELECT COUNT(*) FROM dolt_status").await,
            0,
            "a branch made again under the old name starts clean"
        );
    }

    #[tokio::test]
    async fn dash_d_drops_a_branch_whose_only_change_is_uncommitted() {
        let (s, _) = store_with_draft().await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        d.close().await.unwrap();

        let mut m = s.rw().await;
        ok(&mut m, "SELECT dolt_branch('-d', 'draft')").await;
        assert_eq!(
            texts(&mut m, "SELECT name FROM dolt_branches ORDER BY name").await,
            ["main"]
        );
    }
    /// The draft renames Riker and commits; `main` renames him too and
    /// changes his note, so the row conflicts on `name` alone.
    async fn a_conflict_beside_a_clean_change(s: &Store) {
        let mut d = on_draft(s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        commit(&mut d, "rename").await;
        d.close().await.unwrap();
        let mut m = s.rw().await;
        ok(
            &mut m,
            "UPDATE p SET name = 'Number One', note = 'first officer' WHERE id = 'r'",
        )
        .await;
        commit(&mut m, "edit on main").await;
        m.close().await.unwrap();
    }

    async fn riker(c: &mut SqliteConnection) -> (String, String) {
        test_sql!("SELECT name, note FROM p WHERE id = 'r'")
            .query_as()
            .fetch_one(c)
            .await
            .unwrap()
    }

    /// Guards a save that resolves with `dolt_conflicts_resolve`: it would
    /// drop what `main` changed in the conflicting row's other cells.
    #[tokio::test]
    async fn resolving_as_theirs_takes_the_whole_row_not_the_conflicting_cell() {
        let (s, _) = store_with_draft().await;
        a_conflict_beside_a_clean_change(&s).await;
        let mut m = s.rw().await;
        ok(&mut m, "BEGIN").await;
        err_contains(
            exec(&mut m, "SELECT dolt_merge('draft')").await,
            "Merge has 1 conflict(s)",
        );
        ok(&mut m, "SELECT dolt_conflicts_resolve('--theirs', 'p')").await;
        assert_eq!(riker(&mut m).await, ("Will Riker".into(), "x".into()));
    }

    #[tokio::test]
    async fn during_a_conflicted_merge_the_table_holds_ours_and_the_conflict_rows_every_side() {
        let (s, _) = store_with_draft().await;
        a_conflict_beside_a_clean_change(&s).await;
        let mut m = s.rw().await;
        ok(&mut m, "BEGIN").await;
        err_contains(
            exec(&mut m, "SELECT dolt_merge('draft')").await,
            "Merge has 1 conflict(s)",
        );
        assert_eq!(
            riker(&mut m).await,
            ("Number One".into(), "first officer".into())
        );
        let sides: (String, String, String, String, String, String) = test_sql!(
            "SELECT base_name, base_note, our_name, our_note, their_name, their_note
               FROM dolt_conflicts_p"
        )
        .query_as()
        .fetch_one(&mut m)
        .await
        .unwrap();
        assert_eq!(
            sides,
            (
                "Riker".into(),
                "x".into(),
                "Number One".into(),
                "first officer".into(),
                "Will Riker".into(),
                "x".into()
            )
        );
    }

    /// The save: write the draft's side of each cell the draft changed,
    /// then clear the conflict rows. Both merges, squash too.
    #[tokio::test]
    async fn writing_the_cells_then_deleting_the_conflict_rows_commits_both_changes() {
        for (how, parents) in [("'draft'", 2), ("'--squash', 'draft'", 1)] {
            let (s, _) = store_with_draft().await;
            a_conflict_beside_a_clean_change(&s).await;
            let mut m = s.rw().await;
            ok(&mut m, "BEGIN").await;
            err_contains(
                exec(&mut m, &format!("SELECT dolt_merge({how})")).await,
                "Merge has 1 conflict(s)",
            );
            ok(
                &mut m,
                "UPDATE p SET name = (SELECT their_name FROM dolt_conflicts_p
                                       WHERE our_id = 'r')
                  WHERE id = 'r'",
            )
            .await;
            ok(&mut m, "DELETE FROM dolt_conflicts_p").await;
            assert_eq!(int(&mut m, "SELECT COUNT(*) FROM dolt_conflicts").await, 0);
            commit(&mut m, "save").await;

            assert_eq!(
                riker(&mut m).await,
                ("Will Riker".into(), "first officer".into()),
                "{how}"
            );
            assert_eq!(parents_of_head(&mut m).await, parents, "{how}");
            assert_eq!(
                int(&mut m, "SELECT COUNT(*) FROM dolt_status").await,
                0,
                "{how}"
            );
        }
    }

    #[tokio::test]
    async fn a_draft_connection_reads_main_and_both_diffs_without_touching_its_rows() {
        let (s, cut) = store_with_draft().await;
        both_edit_riker(&s, "note", "first officer").await;
        let mut d = on_draft(&s).await;
        ok(&mut d, "UPDATE p SET note = 'dirty' WHERE id = 'w'").await;

        let at_main: Vec<(String, String)> =
            test_sql!("SELECT id, note FROM dolt_at_p('main') ORDER BY id")
                .query_as()
                .fetch_all(&mut d)
                .await
                .unwrap();
        assert_eq!(
            at_main,
            [
                ("r".to_string(), "first officer".to_string()),
                ("w".to_string(), "y".to_string())
            ]
        );
        assert_eq!(
            text(&mut d, "SELECT dolt_merge_base('draft', 'main')").await,
            Some(cut.clone())
        );
        let theirs: Vec<(String, String)> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT to_id, to_note FROM dolt_diff_p('{cut}', 'main')"),
        )
        .query_as()
        .fetch_all(&mut d)
        .await
        .unwrap();
        assert_eq!(theirs, [("r".to_string(), "first officer".to_string())]);
        let mine: Vec<(String, String)> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT to_id, to_name FROM dolt_diff_p('{cut}', 'WORKING') ORDER BY to_id"),
        )
        .query_as()
        .fetch_all(&mut d)
        .await
        .unwrap();
        assert_eq!(
            mine,
            [
                ("r".to_string(), "Will Riker".to_string()),
                ("w".to_string(), "Worf".to_string())
            ]
        );
        assert_eq!(
            text(&mut d, "SELECT note FROM p WHERE id = 'w'")
                .await
                .as_deref(),
            Some("dirty"),
            "still the draft's uncommitted row"
        );
        assert_eq!(
            text(&mut d, "SELECT active_branch()").await.as_deref(),
            Some("draft")
        );
    }

    /// The draft renames Riker and commits, leaving `main` where it was.
    async fn only_the_draft_moved(s: &Store) {
        let mut d = on_draft(s).await;
        ok(&mut d, "UPDATE p SET name = 'Will Riker' WHERE id = 'r'").await;
        commit(&mut d, "rename").await;
        d.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_squash_onto_a_branch_that_has_not_moved_stops_uncommitted() {
        let (s, cut) = store_with_draft().await;
        only_the_draft_moved(&s).await;
        let mut m = s.rw().await;
        ok(&mut m, "SELECT dolt_merge('--squash', 'draft')").await;
        assert_eq!(head(&mut m).await, cut, "nothing committed");
        assert_eq!(name_of(&mut m, "r").await.as_deref(), Some("Will Riker"));
        assert_eq!(
            texts(&mut m, "SELECT table_name FROM dolt_status").await,
            ["p"]
        );
    }

    #[tokio::test]
    async fn a_squash_with_no_commit_stops_uncommitted_whether_or_not_main_moved() {
        for main_moved in [false, true] {
            let (s, _) = store_with_draft().await;
            if main_moved {
                both_edit_riker(&s, "note", "first officer").await;
            } else {
                only_the_draft_moved(&s).await;
            }
            let mut m = s.rw().await;
            let before = head(&mut m).await;
            ok(
                &mut m,
                "SELECT dolt_merge('--squash', '--no-commit', 'draft')",
            )
            .await;
            assert_eq!(head(&mut m).await, before, "main moved: {main_moved}");
            assert_eq!(
                name_of(&mut m, "r").await.as_deref(),
                Some("Will Riker"),
                "main moved: {main_moved}"
            );
            commit(&mut m, "saved Riker").await;
            assert_eq!(parents_of_head(&mut m).await, 1, "main moved: {main_moved}");
        }
    }

    #[tokio::test]
    async fn a_branch_name_may_hold_a_slash() {
        let (s, _) = store_with_rows().await;
        let mut c = s.rw().await;
        ok(&mut c, "SELECT dolt_branch('draft/riker')").await;
        ok(&mut c, "SELECT dolt_connect_branch('draft/riker')").await;
        assert_eq!(
            text(&mut c, "SELECT active_branch()").await.as_deref(),
            Some("draft/riker")
        );
    }
}

// ── Query plans and indexes ─────────────────────────────────────────

mod plans {
    use super::*;

    use datalib_sql::test_sql;
    #[tokio::test]
    async fn dolt_at_seeks_the_key_and_ignores_secondary_indexes() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "CREATE INDEX t_v ON t (v)").await;
        commit(&mut w, "index").await;
        let by_key = plan(&mut w, "SELECT * FROM dolt_at_t('HEAD') WHERE id = 'a'").await;
        let by_indexed = plan(&mut w, "SELECT * FROM dolt_at_t('HEAD') WHERE v = 1").await;
        assert_ne!(
            by_key, by_indexed,
            "dolt_at_ no longer seeks the key: {by_key}"
        );
        assert!(
            !by_indexed.contains("USING INDEX"),
            "dolt_at_ now uses t_v: {by_indexed}"
        );
        let ordered = plan(&mut w, "SELECT * FROM dolt_at_t('HEAD') ORDER BY v").await;
        assert!(
            ordered.contains("TEMP B-TREE"),
            "dolt_at_ now consumes ORDER BY: {ordered}"
        );
    }

    /// `every_filter_key_is_served_by_an_index` rests on this plan.
    #[tokio::test]
    async fn an_unindexed_filter_scans_and_sorts() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE g (uuid TEXT PRIMARY KEY, touched TEXT, org TEXT)",
        )
        .await;
        ok(&mut w, "CREATE INDEX g_touched ON g (touched, uuid)").await;
        let p = plan(
            &mut w,
            "SELECT uuid FROM g WHERE org = 'x' ORDER BY touched DESC, uuid DESC",
        )
        .await;
        assert!(p.contains("SCAN g") && p.contains("TEMP B-TREE"), "{p}");
        let unfiltered = plan(
            &mut w,
            "SELECT uuid FROM g ORDER BY touched DESC, uuid DESC",
        )
        .await;
        assert!(
            unfiltered.contains("g_touched") && !unfiltered.contains("TEMP B-TREE"),
            "{unfiltered}"
        );
    }

    #[tokio::test]
    async fn rowid_on_a_text_key_is_a_hash_not_an_order() {
        let (s, _) = store_with_rows().await;
        let mut r = s.ro().await;
        let a = int(&mut r, "SELECT rowid FROM t WHERE id = 'a'").await;
        let b = int(&mut r, "SELECT rowid FROM t WHERE id = 'b'").await;
        assert!(!(a == 1 && b == 2), "rowids count up again: {a}, {b}");
    }

    /// A table keyed `(doc, id)`, with a unique index on `id`, as a render
    /// store's rows would be keyed by their document: reading and deleting
    /// one document's rows search the key, and the render's upsert on `id`
    /// with its "same document" guard writes nothing for an `id` another
    /// document holds — which is how the render tells a moved row — while
    /// an upsert that sets `doc` moves the row.
    #[tokio::test]
    async fn a_document_keyed_table_searches_its_key_and_upserts_on_a_unique_index() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE g (doc TEXT NOT NULL, id TEXT NOT NULL, v TEXT, \
             PRIMARY KEY (doc, id))",
        )
        .await;
        ok(&mut w, "CREATE UNIQUE INDEX g_by_id ON g (id)").await;
        ok(
            &mut w,
            "INSERT INTO g VALUES ('d1', 'a', 'x'), ('d1', 'b', 'y')",
        )
        .await;
        for sql in [
            "SELECT v FROM g WHERE doc = 'd1' ORDER BY id",
            "DELETE FROM g WHERE doc = 'd1' AND id NOT IN ('a')",
        ] {
            let p = plan(&mut w, sql).await;
            assert!(
                p.contains("SEARCH g") && p.contains("sqlite_autoindex_g_1 (doc=?)"),
                "{sql}: {p}"
            );
        }
        let guarded = test_sql!(
            "INSERT INTO g VALUES ('d2', 'a', 'z') ON CONFLICT (id) \
                       DO UPDATE SET v = excluded.v WHERE g.doc IS excluded.doc"
        );
        let written = guarded
            .query()
            .execute(&mut w)
            .await
            .expect("guarded upsert")
            .rows_affected();
        assert_eq!(written, 0, "the guard let another document's id through");
        assert_eq!(
            texts(&mut w, "SELECT doc || id || v FROM g").await,
            vec!["d1ax", "d1by"]
        );
        ok(
            &mut w,
            "INSERT INTO g VALUES ('d2', 'a', 'w') ON CONFLICT (id) \
             DO UPDATE SET doc = excluded.doc, v = excluded.v",
        )
        .await;
        assert_eq!(
            texts(&mut w, "SELECT doc || id || v FROM g").await,
            vec!["d1by", "d2aw"]
        );
    }

    /// The distinct values of a field in a JSONB payload, listed through
    /// an expression index made after the rows were written, by a seek past
    /// the value before: every step reads the index alone, never a
    /// payload. How ChatGPT's and Claude's renders list the projects their
    /// conversations are in.
    #[tokio::test]
    async fn an_expression_index_lists_a_payload_fields_values_by_seeks() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(&mut w, "CREATE TABLE c (id TEXT PRIMARY KEY, payload BLOB)").await;
        ok(
            &mut w,
            "INSERT INTO c VALUES \
             ('c1', jsonb('{\"g\": \"g-p-engineering\", \"mapping\": {\"m\": \"long\"}}')), \
             ('c2', jsonb('{\"g\": \"g-p-engineering\"}')), \
             ('c3', jsonb('{\"g\": null}')), \
             ('c4', jsonb('{}')), \
             ('c5', jsonb('{\"g\": \"g-p-bridge\"}'))",
        )
        .await;
        commit(&mut w, "rows").await;
        ok(
            &mut w,
            "CREATE INDEX c_by_g ON c (json_extract(payload, '$.g'))",
        )
        .await;
        commit(&mut w, "index").await;
        const SEEKS: &str = "WITH RECURSIVE v(g) AS ( \
               SELECT min(json_extract(payload, '$.g')) FROM c INDEXED BY c_by_g \
               UNION ALL \
               SELECT (SELECT min(json_extract(payload, '$.g')) FROM c INDEXED BY c_by_g \
                        WHERE json_extract(payload, '$.g') > v.g) \
                 FROM v WHERE v.g IS NOT NULL) \
             SELECT g FROM v WHERE g IS NOT NULL";
        assert_eq!(
            texts(&mut w, SEEKS).await,
            vec!["g-p-bridge", "g-p-engineering"]
        );
        let p = plan(&mut w, SEEKS).await;
        let reads_of_c: Vec<&str> = p
            .split(" | ")
            .filter(|step| step.starts_with("SCAN c") || step.starts_with("SEARCH c"))
            .collect();
        assert_eq!(
            reads_of_c,
            [
                "SEARCH c USING COVERING INDEX c_by_g",
                "SEARCH c USING COVERING INDEX c_by_g (<expr>>?)"
            ],
            "the first value and each seek past one read the index alone: {p}"
        );
    }

    /// Through edits, commits and a merge, an expression index holds what
    /// the rows say. A row its expression fails on is refused, so one over
    /// JSON asks `json_valid` first, and leaves out what will not parse.
    #[tokio::test]
    async fn an_expression_index_follows_its_rows_and_can_refuse_one() {
        let s = Store::new();
        let mut w = s.rw().await;
        const BARE: &str = "payload ->> '$.g'";
        const GUARDED: &str = "CASE WHEN json_valid(payload, 10) THEN payload ->> '$.g' END";
        for (table, value) in [("bare", BARE), ("guarded", GUARDED)] {
            ok(
                &mut w,
                &format!("CREATE TABLE {table} (id TEXT PRIMARY KEY, payload BLOB)"),
            )
            .await;
            let index = format!("CREATE INDEX {table}_by_g ON {table} ({value})");
            ok(&mut w, &index).await;
        }
        let torn = |table: &str| format!("INSERT INTO {table} VALUES ('torn', 'not json')");
        err_contains(exec(&mut w, &torn("bare")).await, "malformed JSON");
        ok(&mut w, &torn("guarded")).await;
        let says = |id: &str, g: &str| {
            format!("INSERT INTO guarded VALUES ('{id}', jsonb('{{\"g\": \"{g}\"}}'))")
        };
        for (id, g) in [("a", "bridge"), ("b", "bridge"), ("c", "bridge")] {
            ok(&mut w, &says(id, g)).await;
        }
        commit(&mut w, "rows").await;
        ok(&mut w, "SELECT dolt_checkout('-b', 'side')").await;
        ok(&mut w, &says("d", "bridge")).await;
        commit(&mut w, "one more").await;
        ok(&mut w, "SELECT dolt_checkout('main')").await;
        ok(
            &mut w,
            "UPDATE guarded SET payload = jsonb('{\"g\": \"sickbay\"}') WHERE id = 'a'",
        )
        .await;
        ok(&mut w, "DELETE FROM guarded WHERE id = 'b'").await;
        commit(&mut w, "one moved, one gone").await;
        ok(&mut w, "SELECT dolt_merge('side')").await;
        let on_the_bridge =
            format!("SELECT id FROM guarded INDEXED BY guarded_by_g WHERE {GUARDED} = 'bridge'");
        assert_eq!(texts(&mut w, &on_the_bridge).await, ["c", "d"]);
        let p = plan(&mut w, &on_the_bridge).await;
        assert!(p.contains("guarded_by_g (<expr>=?)"), "{p}");
    }

    #[tokio::test]
    async fn dbstat_is_not_supported() {
        let (s, _) = store_with_rows().await;
        let mut r = s.ro().await;
        err_contains(exec(&mut r, "SELECT * FROM dbstat").await, "not supported");
    }
}

// ── What a write costs ──────────────────────────────────────────────

mod write_cost {
    use super::*;

    /// Bytes the file grew by when one commit changed `changed` rows' small
    /// `mark` column, in a table of `rows` rows whose other column holds
    /// `payload` bytes each, or no other column when `payload` is 0.
    async fn growth(rows: i64, payload: i64, changed: i64) -> u64 {
        let s = Store::new();
        let mut w = s.rw().await;
        let ddl = if payload == 0 {
            "CREATE TABLE t (id INTEGER PRIMARY KEY, mark INTEGER)".to_string()
        } else {
            "CREATE TABLE t (id INTEGER PRIMARY KEY, payload TEXT, mark INTEGER)".to_string()
        };
        ok(&mut w, &ddl).await;
        let fill = if payload == 0 {
            format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows}) \
                 INSERT INTO t SELECT i, 0 FROM n"
            )
        } else {
            format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows}) \
                 INSERT INTO t SELECT i, hex(randomblob({})), 0 FROM n",
                payload / 2
            )
        };
        ok(&mut w, &fill).await;
        commit(&mut w, "fill").await;
        let before = s.size();
        // Spread across the table, as read marks on many channels are.
        let step = (rows / changed).max(1);
        ok(
            &mut w,
            &format!(
                "UPDATE t SET mark = mark + 1 WHERE id % {step} = 0 AND id <= {}",
                step * changed
            ),
        )
        .await;
        commit(&mut w, "mark").await;
        s.size() - before
    }

    /// A row is stored whole: changing one small column of a wide row
    /// rewrites the row, so a value that changes often and alone (a read
    /// mark) costs far less in a narrow table of its own than as a column
    /// beside a large payload.
    #[tokio::test]
    async fn a_small_column_change_rewrites_its_whole_row() {
        let one_wide = growth(400, 4_000, 1).await;
        assert!(
            one_wide >= 4_000,
            "one mark on a 4 KB row grew the file by only {one_wide} bytes"
        );
        let many_wide = growth(400, 1_000, 50).await;
        let many_narrow = growth(400, 0, 50).await;
        assert!(
            many_narrow * 10 < many_wide,
            "50 marks: {many_narrow} bytes in a narrow table, {many_wide} beside 1 KB payloads"
        );
    }

    /// Bytes the file grew by when one commit rewrote every row of 40 of
    /// 1,000 documents of 8 rows each, the documents' rows spread through
    /// the id order as messages of threads that interleave in time are.
    async fn rewrite_documents(ddl: &[&str]) -> u64 {
        let s = Store::new();
        let mut w = s.rw().await;
        for stmt in ddl {
            ok(&mut w, stmt).await;
        }
        ok(
            &mut w,
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 7999) \
             INSERT INTO g (id, doc, v) \
             SELECT printf('%08d', i), printf('d%04d', i % 1000), hex(randomblob(100)) FROM n",
        )
        .await;
        commit(&mut w, "fill").await;
        let before = s.size();
        ok(
            &mut w,
            "UPDATE g SET v = hex(randomblob(100)) WHERE doc IN \
             (SELECT printf('d%04d', i * 25) FROM \
              (WITH RECURSIVE k(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM k WHERE i < 39) \
               SELECT i FROM k))",
        )
        .await;
        commit(&mut w, "rewrite 40 documents").await;
        s.size() - before
    }

    /// The tree is sorted by the whole primary key, a text composite one
    /// included: with the document leading the key, one document's rows
    /// sit in one or two leaves, so rewriting a document writes a few
    /// pages instead of one per row. 3,148 rows of a 320k-row table cost
    /// 756 bytes a row keyed `(doc, id)` and 4,771 keyed by `id` (0.51.13).
    #[tokio::test]
    async fn rows_keyed_by_their_document_sit_together() {
        let by_row = rewrite_documents(&[
            "CREATE TABLE g (id TEXT PRIMARY KEY, doc TEXT NOT NULL, v TEXT)",
            "CREATE INDEX g_by_doc ON g (doc)",
        ])
        .await;
        let by_document = rewrite_documents(&[
            "CREATE TABLE g (doc TEXT NOT NULL, id TEXT NOT NULL, v TEXT, PRIMARY KEY (doc, id))",
            "CREATE UNIQUE INDEX g_by_id ON g (id)",
        ])
        .await;
        assert!(
            by_document * 3 < by_row,
            "rewriting 40 documents: {by_document} bytes keyed by document, {by_row} keyed by row"
        );
    }
}

// ── Disk space and dolt_gc ──────────────────────────────────────────

mod gc {
    use super::*;

    async fn fill(w: &mut SqliteConnection) {
        ok(w, "CREATE TABLE big (id INTEGER PRIMARY KEY, body TEXT)").await;
        ok(
            w,
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
             INSERT INTO big SELECT i, hex(randomblob(150)) FROM n",
        )
        .await;
    }

    #[tokio::test]
    async fn a_delete_reclaims_nothing_and_a_squash_does() {
        let s = Store::new();
        let mut w = s.rw().await;
        let init = head(&mut w).await;
        fill(&mut w).await;
        let full = commit(&mut w, "fill").await;
        ok(&mut w, "DELETE FROM big").await;
        commit(&mut w, "empty").await;
        ok(&mut w, "SELECT dolt_gc()").await;
        let after_delete = s.size();
        assert!(
            after_delete > 500_000,
            "a delete and gc reclaimed the rows: {after_delete} bytes"
        );
        assert_eq!(
            int(
                &mut w,
                &format!("SELECT COUNT(*) FROM dolt_at_big('{full}')")
            )
            .await,
            3000,
            "a commit's rows did not survive gc"
        );

        ok(&mut w, &format!("SELECT dolt_reset('--soft', '{init}')")).await;
        commit(&mut w, "squashed").await;
        ok(&mut w, "SELECT dolt_gc()").await;
        assert!(
            s.size() * 5 < after_delete,
            "a squash and gc kept {} bytes",
            s.size()
        );
    }

    const MIB: u64 = 1024 * 1024;

    /// Small commits, each in a transaction of its own: what a writer that
    /// creates a store's schema and bookkeeping does.
    async fn small_commits(w: &mut SqliteConnection, n: usize) {
        ok(w, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").await;
        for i in 0..n {
            ok(w, &format!("INSERT INTO t VALUES ({i}, 'row {i}')")).await;
            commit(w, &format!("small {i}")).await;
        }
    }

    /// A store that reads far larger than it holds: the Size column and a
    /// test that compared two sizes of one store both met it.
    #[tokio::test]
    async fn small_commits_zero_fill_a_mebibyte_that_a_close_gives_back() {
        let s = Store::new();
        let mut w = s.rw().await;
        small_commits(&mut w, 4).await;
        let open = s.size();
        assert!(open >= MIB, "four small commits left {open} bytes");
        w.close().await.expect("close");
        let closed = s.size();
        assert!(
            closed < open - MIB / 2,
            "the close kept the zeros: {open} bytes, then {closed}"
        );

        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES (100, 'one more')").await;
        commit(&mut w, "one more").await;
        assert!(
            s.size() >= MIB,
            "a reopened store's next small commit did not zero-fill: {} bytes",
            s.size()
        );
        w.close().await.expect("close");
        assert!(
            s.size() < MIB / 2,
            "the second close kept {} bytes",
            s.size()
        );
    }

    #[tokio::test]
    async fn gc_may_run_before_the_commit() {
        let s = Store::new();
        let mut w = s.rw().await;
        fill(&mut w).await;
        ok(&mut w, "SELECT dolt_gc()").await;
        commit(&mut w, "after gc").await;
        assert_eq!(
            int(&mut w, "SELECT COUNT(*) FROM dolt_at_big('HEAD')").await,
            3000
        );
    }
}

// ── Trees, and keeping one through a fold ───────────────────────────

mod trees {
    use super::*;

    async fn tree(c: &mut SqliteConnection, rev: &str) -> String {
        text(c, &format!("SELECT dolt_hashof_db('{rev}')"))
            .await
            .expect("a tree hash")
    }

    async fn first_commit(c: &mut SqliteConnection) -> String {
        text(
            c,
            "SELECT commit_hash FROM dolt_log WHERE message LIKE 'Initialize data repository%'",
        )
        .await
        .expect("the store's first commit")
    }

    /// Folds `main`'s history into one commit on the store's first one,
    /// then collects what only the folded commits reached.
    async fn fold(c: &mut SqliteConnection) {
        let init = first_commit(c).await;
        ok(c, &format!("SELECT dolt_reset('--soft', '{init}')")).await;
        commit(c, "fold").await;
        ok(c, "SELECT dolt_gc()").await;
    }

    /// Re-commits `rev`'s tree as a child of the first commit and tags it
    /// `tree/<hash>`: a pin that holds the tree and none of the history
    /// that led to it.
    async fn pin(c: &mut SqliteConnection, rev: &str) -> String {
        let hash = tree(c, rev).await;
        let init = first_commit(c).await;
        ok(c, &format!("SELECT dolt_branch('pin_work', '{rev}')")).await;
        ok(c, "SELECT dolt_checkout('pin_work')").await;
        ok(c, &format!("SELECT dolt_reset('--soft', '{init}')")).await;
        let snapshot = commit(c, "pin").await;
        ok(c, "SELECT dolt_checkout('main')").await;
        ok(c, "SELECT dolt_branch('-D', 'pin_work')").await;
        let tag = format!("tree/{hash}");
        ok(c, &format!("SELECT dolt_tag('{tag}', '{snapshot}')")).await;
        tag
    }

    /// A tree hash names content, schema included: two commits that hold
    /// the same rows share one, and a fold leaves `main`'s unchanged.
    #[tokio::test]
    async fn a_tree_hash_is_the_content_not_the_commit() {
        let (s, rows) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        commit(&mut w, "add c").await;
        ok(&mut w, "DELETE FROM t WHERE id = 'c'").await;
        let back = commit(&mut w, "drop c").await;
        assert_ne!(rows, back);
        assert_eq!(tree(&mut w, &rows).await, tree(&mut w, &back).await);

        ok(&mut w, "ALTER TABLE t ADD COLUMN note TEXT").await;
        let widened = commit(&mut w, "widen").await;
        assert_ne!(tree(&mut w, &back).await, tree(&mut w, &widened).await);

        let before = tree(&mut w, "HEAD").await;
        fold(&mut w).await;
        assert_ne!(head(&mut w).await, widened);
        assert_eq!(tree(&mut w, "HEAD").await, before);
    }

    /// A tree hash is not a ref: no read takes one. Nor is a commit a fold
    /// dropped, once gc has run; `dolt_hashof` calls it an invalid ref
    /// spec. A tree is found by filtering the log on its hash.
    #[tokio::test]
    async fn a_read_names_a_ref_never_a_tree_or_a_folded_commit() {
        let (s, rows) = store_with_rows().await;
        let mut w = s.rw().await;
        let hash = tree(&mut w, &rows).await;
        err_contains(
            exec(&mut w, &format!("SELECT COUNT(*) FROM dolt_at_t('{hash}')")).await,
            "ref not found",
        );
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        commit(&mut w, "more").await;
        fold(&mut w).await;
        err_contains(
            exec(&mut w, &format!("SELECT COUNT(*) FROM dolt_at_t('{rows}')")).await,
            "ref not found",
        );
        err_contains(
            exec(&mut w, &format!("SELECT dolt_hashof('{rows}')")).await,
            "invalid ref spec",
        );
        let holding = |tree: &str| {
            format!("SELECT commit_hash FROM dolt_log WHERE dolt_hashof_db(commit_hash) = '{tree}'")
        };
        assert!(
            texts(&mut w, &holding(&hash)).await.is_empty(),
            "the fold kept no commit with that tree"
        );
        let head_tree = tree(&mut w, "HEAD").await;
        assert_eq!(
            texts(&mut w, &holding(&head_tree)).await,
            [head(&mut w).await],
            "a tree is found by the commit that holds it"
        );
    }

    /// A tree re-committed on the first commit and tagged by its hash
    /// outlives a fold and gc of `main`, reads every way a commit does,
    /// and holds none of the history between it and the fold.
    #[tokio::test]
    async fn a_tagged_tree_survives_a_fold_and_holds_only_itself() {
        let (s, rows) = store_with_rows().await;
        let mut w = s.rw().await;
        let tag = pin(&mut w, &rows).await;
        assert_eq!(tag, format!("tree/{}", tree(&mut w, &rows).await));
        assert_eq!(tree(&mut w, &tag).await, tree(&mut w, &rows).await);

        ok(&mut w, "UPDATE t SET v = 10 WHERE id = 'a'").await;
        ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
        ok(
            &mut w,
            "CREATE TABLE big (id INTEGER PRIMARY KEY, body TEXT)",
        )
        .await;
        ok(
            &mut w,
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
             INSERT INTO big SELECT i, hex(randomblob(150)) FROM n",
        )
        .await;
        commit(&mut w, "fill").await;
        ok(&mut w, "DROP TABLE big").await;
        commit(&mut w, "empty").await;
        ok(&mut w, "SELECT dolt_gc()").await;
        let unfolded = s.size();
        fold(&mut w).await;
        assert!(
            s.size() * 5 < unfolded,
            "the pin kept the history: {} of {unfolded} bytes",
            s.size()
        );

        assert_eq!(
            texts(&mut w, &format!("SELECT id FROM dolt_at_t('{tag}')")).await,
            ["a", "b"]
        );
        let mut d = connect(&s.at(&tag), true, Duration::from_secs(5)).await;
        assert_eq!(int(&mut d, "SELECT SUM(v) FROM t").await, 3);
        assert_eq!(
            texts(
                &mut w,
                &format!(
                    "SELECT coalesce(to_id, from_id) || ':' || diff_type \
                     FROM dolt_diff_t('{tag}', 'main')"
                )
            )
            .await,
            ["a:modified", "c:added"]
        );
    }

    /// A detached reader holds its commit against nothing: a fold and gc
    /// in another process that drop the commit leave the reader on a store
    /// that no longer has it, and its next read of history says the
    /// revision "is no longer available".
    /// A tag on the commit keeps it whole. The fold runs in the `doltlite`
    /// shell, a second process, as a real one would.
    #[tokio::test]
    async fn a_fold_elsewhere_breaks_a_reader_on_a_dropped_commit_unless_tagged() {
        for tagged in [false, true] {
            let (s, rows) = store_with_rows().await;
            let mut w = s.rw().await;
            if tagged {
                ok(&mut w, &format!("SELECT dolt_tag('held', '{rows}')")).await;
            }
            ok(&mut w, "INSERT INTO t VALUES ('c', 3)").await;
            commit(&mut w, "more").await;
            let init = first_commit(&mut w).await;
            w.close().await.expect("close");

            let mut d = connect(&s.at(&rows), true, Duration::from_secs(5)).await;
            assert_eq!(int(&mut d, "SELECT COUNT(*) FROM dolt_log").await, 2);
            let (folded, out) = shell(&[
                &s.path.display().to_string(),
                &format!(
                    "SELECT dolt_reset('--soft', '{init}'); \
                     SELECT dolt_commit('-Am', 'fold'); SELECT dolt_gc();"
                ),
            ]);
            assert!(folded, "{out}");
            let read = exec(&mut d, "SELECT COUNT(*) FROM dolt_log").await;
            if tagged {
                assert_eq!(read, Ok(()), "tagged");
            } else {
                err_contains(read, "is no longer available");
            }
        }
    }

    /// The search applet keeps one read-only connection for the app's life
    /// and reads each request in a transaction of its own. A fold and gc in
    /// another process leave it whole: the request in flight finishes on
    /// the tree it began on, and the next one reads the folded `main`.
    #[tokio::test]
    async fn a_read_only_connection_reads_on_across_a_fold_elsewhere() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE big (id INTEGER PRIMARY KEY, body TEXT)",
        )
        .await;
        // Several times SQLite's default page cache, so a scan reads the file.
        ok(
            &mut w,
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 30000) \
             INSERT INTO big SELECT i, hex(randomblob(150)) FROM n",
        )
        .await;
        commit(&mut w, "fill").await;
        ok(
            &mut w,
            "UPDATE big SET body = hex(randomblob(150)) WHERE id <= 15000",
        )
        .await;
        let before = commit(&mut w, "more").await;
        let init = first_commit(&mut w).await;
        let scan = "SELECT count(*) || ':' || sum(length(body)) || ':' || max(body) FROM big";
        let expected = text(&mut w, scan).await;
        w.close().await.expect("close");

        let mut r = s.ro().await;
        ok(&mut r, "BEGIN").await;
        assert_eq!(
            int(&mut r, "SELECT length(body) FROM big WHERE id = 1").await,
            300
        );
        let (folded, out) = shell(&[
            &s.path.display().to_string(),
            &format!(
                "SELECT dolt_reset('--soft', '{init}'); \
                 SELECT dolt_commit('-Am', 'fold'); SELECT dolt_gc();"
            ),
        ]);
        assert!(folded, "{out}");
        assert_eq!(text(&mut r, scan).await, expected, "the request in flight");
        ok(&mut r, "COMMIT").await;

        ok(&mut r, "BEGIN").await;
        assert_eq!(text(&mut r, scan).await, expected, "the next request");
        assert_ne!(
            text(&mut r, "SELECT dolt_hashof('HEAD')").await.as_deref(),
            Some(before.as_str())
        );
        assert_eq!(int(&mut r, "SELECT count(*) FROM dolt_log").await, 2);
        ok(&mut r, "COMMIT").await;
    }

    /// Doltlite has no verb that drops history: no `dolt_squash_history`
    /// (Dolt, a separate project, has one), no orphan branch, and
    /// `dolt_gc` takes no options.
    /// A fold is the only way to drop history; this fails when that
    /// changes.
    #[tokio::test]
    async fn there_is_no_verb_that_drops_history() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        err_contains(
            exec(&mut w, "SELECT dolt_squash_history('-m', 'x')").await,
            "no such function",
        );
        err_contains(
            exec(&mut w, "SELECT dolt_checkout('--orphan', 'x')").await,
            "--orphan",
        );
        err_contains(
            exec(&mut w, "SELECT dolt_gc('--full')").await,
            "wrong number of arguments",
        );
    }
}

// ── Full-text search (FTS5) ─────────────────────────────────────────

mod fts5 {
    use super::*;

    /// The layout the grid's terms index uses: a plain table holding each
    /// term with its document, and an FTS5 index over the term's value
    /// alone, linked by `term_id`. `@ . - _ + :` stay inside a token, so
    /// an id or an address is one token.
    async fn terms_store() -> (Store, SqliteConnection) {
        let s = Store::new();
        let mut c = s.rw().await;
        ok(
            &mut c,
            "CREATE TABLE terms (term_id INTEGER PRIMARY KEY, document_uuid TEXT, \
             uuid TEXT, kind TEXT, value TEXT)",
        )
        .await;
        ok(&mut c, "CREATE INDEX terms_by_md ON terms (document_uuid)").await;
        ok(
            &mut c,
            "CREATE VIRTUAL TABLE terms_fts USING fts5(value, content='', \
             contentless_delete=1, tokenize=\"unicode61 tokenchars '@.-_+:'\")",
        )
        .await;
        (s, c)
    }

    async fn add(c: &mut SqliteConnection, id: i64, md: &str, uuid: &str, kind: &str, v: &str) {
        ok(
            c,
            &format!(
                "INSERT INTO terms VALUES ({id}, '{md}', '{uuid}', '{kind}', '{v}'); \
                 INSERT INTO terms_fts (rowid, value) VALUES ({id}, '{v}')"
            ),
        )
        .await;
    }

    async fn matching(c: &mut SqliteConnection, q: &str) -> Vec<String> {
        texts(
            c,
            &format!(
                "SELECT t.uuid || ':' || t.kind FROM terms_fts f \
                 JOIN terms t ON t.term_id = f.rowid WHERE terms_fts MATCH '{q}'"
            ),
        )
        .await
    }

    async fn two_documents() -> (Store, SqliteConnection) {
        let (s, mut c) = terms_store().await;
        add(
            &mut c,
            1,
            "d1",
            "r1",
            "id",
            "00000000-0000-8bad-8eef-0000bead0002",
        )
        .await;
        add(&mut c, 2, "d1", "r1", "from", "email:ann@example.com").await;
        add(&mut c, 3, "d1", "r1", "title", "Quarterly budget review").await;
        add(&mut c, 4, "d2", "r2", "to", "email:ann@example.com").await;
        add(&mut c, 5, "d2", "r2", "to", "email:ann@example.com.au").await;
        (s, c)
    }

    #[tokio::test]
    async fn an_id_or_an_address_is_one_token_and_matches_only_itself() {
        let (_s, mut c) = two_documents().await;
        assert_eq!(
            matching(&mut c, "\"email:ann@example.com\"").await,
            ["r1:from", "r2:to"]
        );
        assert_eq!(
            matching(&mut c, "\"00000000-0000-8bad-8eef-0000bead0002\"").await,
            ["r1:id"]
        );
        assert_eq!(matching(&mut c, "\"00000000\"").await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_prefix_query_matches_the_start_of_a_word() {
        let (_s, mut c) = two_documents().await;
        assert_eq!(matching(&mut c, "budg*").await, ["r1:title"]);
        assert_eq!(matching(&mut c, "udget*").await, Vec::<String>::new());
    }

    /// The join back to the plain table seeks its key for every hit, so a
    /// `kind` filter costs nothing beyond the match.
    #[tokio::test]
    async fn the_join_back_to_the_terms_seeks_their_key() {
        let (_s, mut c) = two_documents().await;
        let p = plan(
            &mut c,
            "SELECT t.uuid FROM terms_fts f JOIN terms t ON t.term_id = f.rowid \
             WHERE terms_fts MATCH 'x' AND t.kind = 'to'",
        )
        .await;
        assert!(p.contains("SEARCH t USING INTEGER PRIMARY KEY"), "{p}");
    }

    /// Replacing a document's terms: its `term_id`s come from the plain
    /// table's index, and the FTS5 index deletes each one by rowid.
    #[tokio::test]
    async fn a_contentless_delete_index_deletes_a_documents_terms_by_rowid() {
        let (_s, mut c) = two_documents().await;
        ok(
            &mut c,
            "DELETE FROM terms_fts WHERE rowid IN \
             (SELECT term_id FROM terms WHERE document_uuid = 'd1'); \
             DELETE FROM terms WHERE document_uuid = 'd1'",
        )
        .await;
        assert_eq!(
            matching(&mut c, "\"email:ann@example.com\"").await,
            ["r2:to"]
        );
        assert_eq!(matching(&mut c, "budget").await, Vec::<String>::new());
    }

    /// `term_id` is a plain counter: an `INTEGER PRIMARY KEY` is the rowid
    /// itself, and one left `NULL` is the next one up, unlike a text key's
    /// rowid (`rowid_on_a_text_key_is_a_hash_not_an_order`).
    #[tokio::test]
    async fn an_integer_primary_key_is_the_rowid_and_counts_up() {
        let (_s, mut c) = two_documents().await;
        ok(
            &mut c,
            "INSERT INTO terms (term_id, document_uuid) VALUES (NULL, 'd3')",
        )
        .await;
        assert_eq!(
            int(
                &mut c,
                "SELECT term_id FROM terms WHERE document_uuid = 'd3'"
            )
            .await,
            6
        );
        assert_eq!(
            int(&mut c, "SELECT COUNT(*) FROM terms WHERE rowid != term_id").await,
            0
        );
    }

    /// The grid's readers open `<file>@<hash>`, and the applet holds a read
    /// transaction; each matches the terms of the commit it reads.
    #[tokio::test]
    async fn a_reader_of_one_commit_matches_that_commits_terms() {
        let (s, mut c) = two_documents().await;
        let first = commit(&mut c, "first").await;
        add(&mut c, 6, "d3", "r3", "label", "work").await;
        commit(&mut c, "second").await;

        let mut d = connect(&s.at(&first), true, Duration::from_secs(5)).await;
        assert_eq!(matching(&mut d, "work").await, Vec::<String>::new());
        assert_eq!(matching(&mut d, "budget").await, ["r1:title"]);

        let mut r = s.ro().await;
        ok(&mut r, "BEGIN").await;
        assert_eq!(matching(&mut r, "work").await, ["r3:label"]);
        ok(&mut r, "COMMIT").await;
    }

    /// An FTS5 table is matched by its own name, not by an alias.
    #[tokio::test]
    async fn an_fts5_table_is_matched_by_name_not_by_alias() {
        let (_s, mut c) = two_documents().await;
        assert_eq!(
            int(
                &mut c,
                "SELECT COUNT(*) FROM terms_fts AS f WHERE terms_fts MATCH 'budget'"
            )
            .await,
            1
        );
        err_contains(
            exec(
                &mut c,
                "SELECT COUNT(*) FROM terms_fts AS f WHERE f MATCH 'budget'",
            )
            .await,
            "no such column: f",
        );
    }

    /// The terms can live in a plain SQLite file beside the store, which
    /// keeps no history of them: attached to a reader of one commit, its
    /// FTS5 index matches and the joins on both sides seek their keys.
    #[tokio::test]
    async fn a_plain_sqlite_terms_file_attached_to_a_commit_matches_and_joins_by_key() {
        let s = Store::new();
        let plain = s.path.with_file_name("terms.sqlite");
        let mut t = connect(
            &format!("file:{}?doltlite_engine=sqlite", plain.display()),
            false,
            Duration::from_secs(5),
        )
        .await;
        ok(
            &mut t,
            "CREATE TABLE terms (term_id INTEGER PRIMARY KEY, uuid TEXT, kind TEXT, value TEXT); \
             CREATE VIRTUAL TABLE terms_fts USING fts5(value, content='', contentless_delete=1, \
             tokenize=\"unicode61 tokenchars '@.-_+:'\"); \
             INSERT INTO terms VALUES (1, 'r1', 'to', 'email:ann@example.com'), \
             (2, 'r2', 'from', 'email:ann@example.com'); \
             INSERT INTO terms_fts (rowid, value) SELECT term_id, value FROM terms",
        )
        .await;
        t.close().await.expect("close");

        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE datalib_nodes (uuid TEXT PRIMARY KEY, touched TEXT); \
             INSERT INTO datalib_nodes VALUES ('r1', '2026-01-02'), ('r2', '2026-01-01')",
        )
        .await;
        let first = commit(&mut w, "rows").await;
        ok(&mut w, "DELETE FROM datalib_nodes WHERE uuid = 'r1'").await;
        commit(&mut w, "r1 gone").await;

        let mut d = connect(&s.at(&first), true, Duration::from_secs(5)).await;
        ok(
            &mut d,
            &format!(
                "ATTACH 'file:{}?doltlite_engine=sqlite&mode=ro' AS t",
                plain.display()
            ),
        )
        .await;
        let q = "SELECT g.uuid FROM t.terms_fts JOIN t.terms x ON x.term_id = terms_fts.rowid \
                 JOIN datalib_nodes g ON g.uuid = x.uuid \
                 WHERE terms_fts MATCH '\"email:ann@example.com\"'";
        assert_eq!(texts(&mut d, q).await, ["r1", "r2"]);
        let p = plan(&mut d, q).await;
        assert!(p.contains("SEARCH x USING INTEGER PRIMARY KEY"), "{p}");
        assert!(p.contains("SEARCH g USING"), "{p}");
    }
}

// ── Plain SQLite files and SQLite compatibility ─────────────────────

mod compat {
    use super::*;

    use datalib_sql::test_sql;
    #[tokio::test]
    async fn the_file_is_chunk_store_format_12() {
        let (s, _) = store_with_rows().await;
        let bytes = std::fs::read(&s.path).unwrap();
        assert_eq!(&bytes[..4], b"CTLD", "not a chunk store");
        assert_eq!(
            bytes[4], 12,
            "the chunk-store format moved: every existing store is refused"
        );
    }

    #[tokio::test]
    async fn doltlite_engine_sqlite_writes_a_plain_sqlite_file() {
        let (s, _) = store_with_rows().await;
        let plain = s.path.with_file_name("plain.sqlite");
        let mut w = s.rw().await;
        ok(
            &mut w,
            &format!(
                "ATTACH 'file:{}?doltlite_engine=sqlite' AS out",
                plain.display()
            ),
        )
        .await;
        ok(&mut w, "CREATE TABLE out.t AS SELECT * FROM main.t").await;
        ok(&mut w, "DETACH out").await;
        let bytes = std::fs::read(&plain).unwrap();
        assert_eq!(&bytes[..16], b"SQLite format 3\0");
    }

    #[tokio::test]
    async fn journal_mode_is_inert() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        assert_eq!(
            text(&mut w, "PRAGMA journal_mode = DELETE")
                .await
                .as_deref(),
            Some("wal")
        );
        let wal = s.path.with_file_name("store.doltlite_db-wal");
        assert!(!wal.exists(), "doltlite made a -wal sidecar");
    }

    /// Doltlite reads a WAL another program wrote: a stock-SQLite file
    /// in WAL mode, between checkpoints, reads with the rows its `-wal`
    /// holds. Without the `-wal` the same file holds only what was
    /// checkpointed. `scripts/make_doltlite_wal_fixture.py` wrote the pair.
    #[tokio::test]
    async fn a_plain_sqlite_file_in_wal_mode_is_read_with_its_wal() {
        let fixture = |name: &str| {
            let dir =
                std::env::var("WAL_FIXTURE_DIR").expect("WAL_FIXTURE_DIR is set by the BUILD rule");
            PathBuf::from(dir)
                .join(name)
                .canonicalize()
                .expect("the fixture is in runfiles")
        };
        let count = |dir: &Path| {
            let db = dir.join("wal.sqlite");
            async move {
                let mut c = connect(&db.display().to_string(), true, Duration::from_secs(5)).await;
                int(&mut c, "SELECT COUNT(*) FROM crew").await
            }
        };
        let both = tempfile::tempdir().unwrap();
        let main_only = tempfile::tempdir().unwrap();
        for name in ["wal.sqlite", "wal.sqlite-wal"] {
            std::fs::copy(fixture(name), both.path().join(name)).unwrap();
        }
        std::fs::copy(fixture("wal.sqlite"), main_only.path().join("wal.sqlite")).unwrap();
        assert_eq!(
            &std::fs::read(both.path().join("wal.sqlite")).unwrap()[18..20],
            &[2, 2]
        );

        assert_eq!(count(both.path()).await, 3);
        assert_eq!(count(main_only.path()).await, 1);
    }

    /// A plain SQLite file opened through doltlite takes the journal mode
    /// it is asked for, as stock SQLite does: `wal` marks its header WAL
    /// (bytes 18 and 19 become 2), `delete` keeps a rollback journal
    /// (they stay 1), which is what our own plain stores ask for.
    #[tokio::test]
    async fn a_plain_sqlite_file_takes_the_journal_mode_it_is_asked_for() {
        let s = Store::new();
        let header = |mode: &'static str| {
            let plain = s.path.with_file_name(format!("plain-{mode}.sqlite"));
            async move {
                let mut c = connect(
                    &format!("file:{}?doltlite_engine=sqlite", plain.display()),
                    false,
                    Duration::from_secs(5),
                )
                .await;
                assert_eq!(
                    text(&mut c, &format!("PRAGMA journal_mode = {mode}"))
                        .await
                        .as_deref(),
                    Some(mode)
                );
                ok(&mut c, "CREATE TABLE a (x)").await;
                ok(&mut c, "INSERT INTO a VALUES (1)").await;
                c.close().await.expect("close");
                let bytes = std::fs::read(&plain).unwrap();
                assert_eq!(&bytes[..16], b"SQLite format 3\0");
                [bytes[18], bytes[19]]
            }
        };
        assert_eq!(header("wal").await, [2, 2]);
        assert_eq!(header("delete").await, [1, 1]);
    }

    /// A commit that leaves a plain file's WAL past `wal_autocheckpoint`
    /// pages (1000) checkpoints it, as stock SQLite does, so an explicit
    /// checkpoint afterwards finds less than that left. Doltlite 0.51.3
    /// never did, and a live grid index's `-wal` reached 4 GB.
    #[tokio::test]
    async fn a_plain_file_in_wal_mode_checkpoints_by_itself() {
        let s = Store::new();
        let plain = s.path.with_file_name("plain-wal.sqlite");
        let mut c = connect(
            &format!("file:{}?doltlite_engine=sqlite", plain.display()),
            false,
            Duration::from_secs(5),
        )
        .await;
        text(&mut c, "PRAGMA journal_mode = wal").await;
        assert_eq!(int(&mut c, "PRAGMA wal_autocheckpoint").await, 1000);
        ok(&mut c, "CREATE TABLE a (b BLOB)").await;
        // 300 commits of about 10 pages each: some 3000 pages in all.
        for _ in 0..300 {
            ok(
                &mut c,
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10) \
                 INSERT INTO a SELECT randomblob(4000) FROM n",
            )
            .await;
        }
        let row = test_sql!("PRAGMA wal_checkpoint(PASSIVE)")
            .query_as::<(i64, i64, i64)>()
            .fetch_one(&mut c)
            .await
            .unwrap();
        let (busy, frames, copied) = row;
        assert_eq!(busy, 0);
        // At most the threshold and one commit's pages are left uncopied.
        assert!(
            frames < 1100,
            "no checkpoint ran by itself: the WAL holds {frames} frames"
        );
        assert_eq!(copied, frames);
    }

    /// The checkpoint happens in the process that commits, so it holds
    /// while another process has the file open, as the search applet
    /// holds the grid index's file while a step writes it. The writer is
    /// the pinned CLI.
    #[tokio::test]
    async fn a_plain_wal_file_is_checkpointed_while_another_process_holds_it_open() {
        let s = Store::new();
        let plain = s.path.with_file_name("shared.sqlite");
        let uri = format!("file:{}?doltlite_engine=sqlite", plain.display());
        let mut c = connect(&uri, false, Duration::from_secs(60)).await;
        text(&mut c, "PRAGMA journal_mode = wal").await;
        ok(&mut c, "CREATE TABLE a (b BLOB)").await;
        assert_eq!(int(&mut c, "SELECT COUNT(*) FROM a").await, 0);

        let script = s.path.with_file_name("writer.sql");
        let commit =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10) \
             INSERT INTO a SELECT randomblob(4000) FROM n;\n";
        std::fs::write(&script, format!(".timeout 60000\n{}", commit.repeat(300))).unwrap();
        let out = Command::new(cli())
            .arg(&uri)
            .stdin(std::fs::File::open(&script).unwrap())
            .output()
            .expect("run the CLI");
        assert!(out.status.success(), "{out:?}");

        assert_eq!(int(&mut c, "SELECT COUNT(*) FROM a").await, 3000);
        let (busy, frames, _) = test_sql!("PRAGMA wal_checkpoint(PASSIVE)")
            .query_as::<(i64, i64, i64)>()
            .fetch_one(&mut c)
            .await
            .unwrap();
        assert_eq!(busy, 0);
        assert!(
            frames < 1100,
            "the other process's commits were never checkpointed: {frames} frames"
        );
    }

    /// A checkpoint lets the WAL start over but leaves the `-wal` file at
    /// its largest, which one large transaction sets; `journal_size_limit`
    /// cuts the file back at the first write after the checkpoint. The
    /// grid index loads a whole source in one transaction, so without the
    /// limit its `-wal` keeps the largest load's size on disk.
    #[tokio::test]
    async fn journal_size_limit_cuts_a_plain_wal_file_back() {
        const LIMIT: u64 = 1 << 20;
        for limit in [None, Some(LIMIT)] {
            let s = Store::new();
            let plain = s.path.with_file_name("sized.sqlite");
            let mut c = connect(
                &format!("file:{}?doltlite_engine=sqlite", plain.display()),
                false,
                Duration::from_secs(5),
            )
            .await;
            text(&mut c, "PRAGMA journal_mode = wal").await;
            if let Some(limit) = limit {
                int(&mut c, &format!("PRAGMA journal_size_limit = {limit}")).await;
            }
            ok(&mut c, "CREATE TABLE a (b BLOB)").await;
            // About 20 MB in one transaction, then one small write.
            ok(
                &mut c,
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000) \
                 INSERT INTO a SELECT randomblob(4000) FROM n",
            )
            .await;
            ok(&mut c, "INSERT INTO a VALUES (x'00')").await;
            let wal = std::fs::metadata(plain.with_file_name("sized.sqlite-wal"))
                .unwrap()
                .len();
            match limit {
                None => assert!(wal > 16 << 20, "the -wal shrank by itself: {wal} bytes"),
                Some(limit) => assert!(wal <= limit, "the -wal was not cut back: {wal} bytes"),
            }
        }
    }

    /// `VACUUM INTO` of a plain WAL file another process keeps writing is
    /// one moment, even when the reader may not write the `-shm`: the
    /// Lightroom ingest's snapshot of a running catalog on a mac, where the
    /// step hold refuses the write (`lightroom/INGEST.md` §"Reading a live
    /// catalog"). `readonly_shm=1` puts the reader in the mode a refused
    /// write does. The writer, the pinned CLI, moves a value between two
    /// tables in each transaction and folds its `-wal` back in every 50
    /// pages, so a snapshot that mixed moments would not sum to zero.
    #[tokio::test]
    async fn a_snapshot_of_a_busy_wal_file_is_one_moment_with_a_read_only_shm() {
        const ROWS: u64 = 20_000;
        let s = Store::new();
        let plain = s.path.with_file_name("busy.sqlite");
        let mut c = connect(
            &format!("file:{}?doltlite_engine=sqlite", plain.display()),
            false,
            Duration::from_secs(5),
        )
        .await;
        text(&mut c, "PRAGMA journal_mode = wal").await;
        for t in ["a", "b"] {
            ok(
                &mut c,
                &format!("CREATE TABLE {t} (id INTEGER PRIMARY KEY, v, pad)"),
            )
            .await;
            ok(
                &mut c,
                &format!(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {ROWS}) \
                     INSERT INTO {t} SELECT i, 0, randomblob(300) FROM n"
                ),
            )
            .await;
        }
        c.close().await.expect("close");

        let held = |path: &Path| format!("file:{}?mode=ro&readonly_shm=1", path.display());
        // Honoured: a plain read-only read makes the `-shm`, this one never does.
        for (name, query) in [
            ("plain.sqlite", "mode=ro"),
            ("held.sqlite", "mode=ro&readonly_shm=1"),
        ] {
            let copy = s.path.with_file_name(name);
            std::fs::copy(&plain, &copy).unwrap();
            let read = match try_connect(
                &format!("file:{}?{query}", copy.display()),
                true,
                Duration::from_secs(5),
            )
            .await
            {
                Ok(mut r) => {
                    let read = exec(&mut r, "SELECT COUNT(*) FROM a").await;
                    r.close().await.expect("close");
                    read
                }
                Err(e) => Err(e),
            };
            let made_shm = copy.with_file_name(format!("{name}-shm")).exists();
            assert_eq!(
                made_shm,
                name == "plain.sqlite",
                "{name}: read {read:?}, made a -shm: {made_shm}"
            );
        }

        let mut seed: u64 = 7;
        let mut next = |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n + 1
        };
        let mut script = String::from(
            ".timeout 60000\nPRAGMA synchronous = OFF;\nPRAGMA wal_autocheckpoint = 50;\n",
        );
        for _ in 0..20_000 {
            let (id, d) = (next(ROWS), next(9));
            script.push_str(&format!(
                "BEGIN; UPDATE a SET v = v + {d}, pad = randomblob(300) WHERE id = {id}; \
                 UPDATE b SET v = v - {d}, pad = randomblob(300) WHERE id = {id}; COMMIT;\n"
            ));
        }
        let script_path = s.path.with_file_name("writer.sql");
        std::fs::write(&script_path, script).unwrap();
        let mut writer = Command::new(cli())
            .arg(&plain)
            .stdin(std::fs::File::open(&script_path).unwrap())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("start the CLI");
        let shm = plain.with_file_name("busy.sqlite-shm");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !shm.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the writer never made busy.sqlite-shm"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut moments = std::collections::BTreeSet::new();
        let mut round = 0;
        while writer.try_wait().unwrap().is_none() {
            round += 1;
            let snap = s.path.with_file_name(format!("snap-{round}.sqlite"));
            let snapped = match try_connect(&held(&plain), true, Duration::from_secs(30)).await {
                Ok(mut r) => {
                    let done = exec(&mut r, &format!("VACUUM INTO '{}'", snap.display())).await;
                    r.close().await.expect("close");
                    done
                }
                Err(e) => Err(e),
            };
            // The writer's last close folds its `-wal` in and deletes it and
            // the `-shm`, and a reader that may not make a `-shm` cannot open
            // the file in that moment.
            if let Err(e) = snapped {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while writer.try_wait().unwrap().is_none() {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "snapshot {round} failed while the writer ran: {e}"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                break;
            }
            let mut k = connect(&snap.display().to_string(), true, Duration::from_secs(5)).await;
            assert_eq!(
                int(
                    &mut k,
                    "SELECT (SELECT SUM(v) FROM a) + (SELECT SUM(v) FROM b)"
                )
                .await,
                0,
                "snapshot {round} mixed two moments"
            );
            moments.insert(int(&mut k, "SELECT SUM(v) FROM a").await);
            k.close().await.expect("close");
            std::fs::remove_file(&snap).unwrap();
        }
        assert!(writer.wait().unwrap().success());
        assert!(
            moments.len() >= 3,
            "only {} distinct moments in {round} snapshots: the writer was not busy during them",
            moments.len()
        );
    }

    /// A writer waiting on a plain WAL file gets in between another
    /// process's transactions, as with stock SQLite. Doltlite 0.51.3 kept
    /// it waiting until the other writer had run every transaction it
    /// had, so the grid index's step could not open its file while a
    /// `keyword_index` ran for minutes. The other process is the pinned
    /// CLI; what is checked is how many of its transactions had committed
    /// when this one got in, never how long it waited.
    #[tokio::test]
    async fn a_waiting_writer_gets_in_between_another_processs_transactions() {
        const ROUNDS: i64 = 60;
        let s = Store::new();
        let plain = s.path.with_file_name("shared.sqlite");
        let uri = format!("file:{}?doltlite_engine=sqlite", plain.display());
        let mut c = connect(&uri, false, Duration::from_secs(60)).await;
        text(&mut c, "PRAGMA journal_mode = wal").await;
        ok(&mut c, "CREATE TABLE rounds (n INTEGER)").await;
        ok(&mut c, "CREATE TABLE pad (b BLOB)").await;
        ok(&mut c, "CREATE TABLE waiter (rounds_before INTEGER)").await;

        let script = s.path.with_file_name("writer.sql");
        let mut sql = String::from(".timeout 60000\n");
        for n in 1..=ROUNDS {
            sql.push_str(&format!(
                "BEGIN IMMEDIATE; INSERT INTO rounds VALUES ({n}); \
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000) \
                 INSERT INTO pad SELECT randomblob(100) FROM n; COMMIT;\n"
            ));
        }
        std::fs::write(&script, sql).unwrap();
        let mut writer = Command::new(cli())
            .arg(&uri)
            .stdin(std::fs::File::open(&script).unwrap())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("start the CLI");

        // Wait until the other writer is mid-stream.
        while int(&mut c, "SELECT COUNT(*) FROM rounds").await < 2 {
            if let Some(status) = writer.try_wait().unwrap() {
                panic!("the CLI writer stopped before its second round: {status}");
            }
            tokio::task::yield_now().await;
        }
        ok(&mut c, "BEGIN IMMEDIATE").await;
        ok(&mut c, "INSERT INTO waiter SELECT COUNT(*) FROM rounds").await;
        ok(&mut c, "COMMIT").await;
        assert!(writer.wait().unwrap().success(), "the CLI writer failed");

        let before = int(&mut c, "SELECT rounds_before FROM waiter").await;
        assert!(
            before < ROUNDS,
            "the waiting writer got in only after all {ROUNDS} of the other's transactions"
        );
    }

    #[tokio::test]
    async fn a_text_primary_key_is_not_null() {
        let (s, _) = store_with_rows().await;
        let mut r = s.ro().await;
        assert_eq!(
            int(
                &mut r,
                "SELECT \"notnull\" FROM pragma_table_info('t') WHERE name = 'id'"
            )
            .await,
            1
        );
        assert_eq!(
            int(
                &mut r,
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sqlite_autoindex_t_1'"
            )
            .await,
            1
        );
    }

    #[tokio::test]
    async fn fts5_and_rtree_are_compiled_in() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(&mut w, "CREATE VIRTUAL TABLE f USING fts5(body)").await;
        ok(&mut w, "CREATE VIRTUAL TABLE r USING rtree(id, x0, x1)").await;
    }

    #[tokio::test]
    async fn a_new_file_starts_with_one_commit() {
        let s = Store::new();
        let mut w = s.rw().await;
        let messages = texts(&mut w, "SELECT message FROM dolt_log()").await;
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(
            messages[0].starts_with("Initialize data repository ("),
            "{messages:?}"
        );
    }

    #[tokio::test]
    async fn a_hard_reset_keeps_an_untracked_table_and_clean_removes_it() {
        let (s, _) = store_with_rows().await;
        let mut w = s.rw().await;
        ok(&mut w, "UPDATE t SET v = 99").await;
        ok(&mut w, "CREATE TABLE u (id TEXT PRIMARY KEY)").await;
        ok(&mut w, "SELECT dolt_reset('--hard')").await;
        assert_eq!(int(&mut w, "SELECT SUM(v) FROM t").await, 3);
        assert_eq!(
            int(
                &mut w,
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'u'"
            )
            .await,
            1
        );
        ok(&mut w, "SELECT dolt_clean()").await;
        assert_eq!(
            int(
                &mut w,
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'u'"
            )
            .await,
            0
        );
    }

    /// Why `doltlite_raw` runs the reset even when the store has only its
    /// initialization commit.
    #[tokio::test]
    async fn a_hard_reset_at_the_first_commit_leaves_the_clean_after_it_working() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE a (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT)",
        )
        .await;
        ok(&mut w, "INSERT INTO a (v) VALUES ('x')").await;
        ok(&mut w, "SELECT dolt_reset('--hard')").await;
        ok(&mut w, "SELECT dolt_clean()").await;
        assert_eq!(
            texts(
                &mut w,
                "SELECT table_name || ': ' || status FROM dolt_status"
            )
            .await,
            Vec::<String>::new()
        );
    }

    /// sqlx's `try_get` skips its type check for a NULL, and its SQLite
    /// decoders read a NULL as `""` or `0`: a bare `String` or `i64` read of
    /// a NULL succeeds, so `.ok()` on it is `Some("")`. Only an `Option<T>`
    /// read tells NULL from empty. Lint check 17 leans on this.
    #[tokio::test]
    async fn a_null_read_as_a_bare_type_is_its_default_not_an_error() {
        let s = Store::new();
        let mut w = s.rw().await;
        ok(
            &mut w,
            "CREATE TABLE t (k INTEGER PRIMARY KEY, s TEXT, n INT)",
        )
        .await;
        ok(&mut w, "INSERT INTO t VALUES (1, NULL, NULL), (2, '', 0)").await;
        let rows = test_sql!("SELECT s, n FROM t ORDER BY k")
            .query()
            .fetch_all(&mut w)
            .await
            .unwrap();
        let (null, empty) = (&rows[0], &rows[1]);

        assert_eq!(null.try_get::<String, _>("s").ok(), Some(String::new()));
        assert_eq!(null.try_get::<i64, _>("n").ok(), Some(0));
        assert_eq!(empty.try_get::<String, _>("s").ok(), Some(String::new()));

        assert_eq!(null.try_get::<Option<String>, _>("s").unwrap(), None);
        assert_eq!(null.try_get::<Option<i64>, _>("n").unwrap(), None);
        assert_eq!(
            empty.try_get::<Option<String>, _>("s").unwrap(),
            Some(String::new())
        );
    }
}
