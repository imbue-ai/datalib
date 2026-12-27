//! A folder of made-up logs indexed in place, scanned as it changes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Result};
use datalib_etl::blob_cas::{blake3_hex, forget};
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw::bookkeeping_ddl_for;
use datalib_etl::entity_store::CasEntityStore;
use datalib_etl::progress::{Progress, ProgressSink};
use datalib_etl::run_problems;
use datalib_etl::stop::StopFlag;
use datalib_source_common::WhenDeletedUpstream::{self, DeleteLocalCopy, KeepLocalCopy};
use datalib_sql::{test_sql, Sql};
use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::Sqlite;

use super::*;

struct Logs;

impl InPlace for Logs {
    const TABLES: Tables = crate::in_place_tables!("log");
    const CONTENT_TYPE: &'static str = "text/plain";
    const BYTES_AT_ONCE: u64 = 1 << 20;
    type Content = LogRow;
}

struct LogRow {
    blake3: String,
    says: String,
}

impl BulkUpsertable for LogRow {
    const TABLE: &'static str = "log_entries";
    const ID_COLUMN: &'static str = "blake3";
    const TYPED_COLUMNS: &'static [&'static str] = &["says"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.blake3
    }
    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.blake3).bind(&self.says)
    }
}

fn read_log(_path: &Path, bytes: &[u8]) -> Result<LogRow> {
    let says = String::from_utf8(bytes.to_vec())?;
    match says.as_str() {
        "red alert" => panic!("a parser met bytes it did not expect"),
        "garbled" => bail!("not a log"),
        _ => Ok(LogRow {
            blake3: blake3_hex(bytes),
            says,
        }),
    }
}

struct Ship {
    _tmp: tempfile::TempDir,
    logs: PathBuf,
    db: CasEntityStore,
    cache: FingerprintCache,
}

impl Ship {
    async fn new(files: &[(&str, &str)]) -> Ship {
        let tmp = tempfile::tempdir().unwrap();
        let logs = tmp.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let mut ddl = vec![
            "CREATE TABLE IF NOT EXISTS log_entries (blake3 TEXT PRIMARY KEY, says TEXT NOT NULL)"
                .to_string(),
            bookkeeping_ddl_for("log_entries"),
        ];
        ddl.extend(super::ddl::<Logs>());
        let raw = tmp.path().join("raw");
        std::fs::create_dir_all(&raw).unwrap();
        let ship = Ship {
            db: CasEntityStore::open(&raw.join("entities.doltlite_db"), &ddl)
                .await
                .unwrap(),
            cache: FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
                .await
                .unwrap(),
            logs,
            _tmp: tmp,
        };
        for (path, says) in files {
            ship.write(path, says);
        }
        ship
    }

    fn write(&self, path: &str, says: &str) {
        let path = self.logs.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, says).unwrap();
    }

    fn remove(&self, path: &str) {
        std::fs::remove_file(self.logs.join(path)).unwrap();
    }

    fn rename(&self, from: &str, to: &str) {
        std::fs::rename(self.logs.join(from), self.logs.join(to)).unwrap();
    }

    async fn scan(&self, when_deleted: WhenDeletedUpstream) -> Summary {
        self.scan_saying(when_deleted, Progress::noop()).await
    }

    async fn scan_saying(&self, when_deleted: WhenDeletedUpstream, progress: Progress) -> Summary {
        let folder = Folder {
            source_id: "bridge".into(),
            root: self.logs.clone(),
            ignore: vec![],
            max_bytes: Some(64),
            when_deleted,
            cache: self.cache.clone(),
            progress,
        };
        let now = "2364-04-13T08:45:00-07:00".parse().unwrap();
        let summary =
            run_problems::collecting(self.db.pool(), &StopFlag::new(), &now, |found| async move {
                scan::<Logs>(&self.db, &folder, &found, |_| true, read_log).await
            })
            .await
            .unwrap();
        forget(self.db.cas().pool(), &summary.unneeded)
            .await
            .unwrap();
        summary
    }

    async fn all(&self, sql: Sql) -> Vec<String> {
        sql.query_scalar().fetch_all(self.db.pool()).await.unwrap()
    }

    async fn paths(&self) -> Vec<String> {
        self.all(test_sql!("SELECT id FROM log_paths ORDER BY id"))
            .await
    }

    async fn says(&self) -> Vec<String> {
        self.all(test_sql!("SELECT says FROM log_entries ORDER BY says"))
            .await
    }

    async fn deleted(&self) -> Vec<String> {
        self.all(test_sql!("SELECT id FROM log_deleted_files ORDER BY id"))
            .await
    }

    async fn copies(&self) -> Vec<String> {
        test_sql!("SELECT CAST(bytes AS TEXT) FROM cas_objects ORDER BY 1")
            .query_scalar()
            .fetch_all(self.db.cas().pool())
            .await
            .unwrap()
    }
}

#[derive(Default)]
struct Bar {
    length: AtomicU64,
    done: AtomicU64,
    said: Mutex<Vec<String>>,
}

impl ProgressSink for Bar {
    fn set_length(&self, total: Option<u64>) {
        self.length.store(total.unwrap_or(0), Ordering::Relaxed);
    }
    fn inc(&self, delta: u64) {
        self.done.fetch_add(delta, Ordering::Relaxed);
    }
    fn set_message(&self, msg: &str) {
        self.said.lock().unwrap().push(msg.to_string());
    }
}

/// Whether each file is new, already held, or cannot be parsed.
#[tokio::test]
async fn a_scan_says_what_it_reads_and_counts_every_file() {
    let ship = Ship::new(&[("a.log", "warp one"), ("b.log", "garbled")]).await;
    ship.scan(DeleteLocalCopy).await;
    ship.write("c.log", "warp two");

    let bar = Arc::new(Bar::default());
    ship.scan_saying(DeleteLocalCopy, Progress::new(bar.clone()))
        .await;
    assert_eq!(bar.length.load(Ordering::Relaxed), 3);
    assert_eq!(bar.done.load(Ordering::Relaxed), 3);
    let folder = ship.logs.file_name().unwrap().to_str().unwrap();
    let said = bar.said.lock().unwrap();
    assert_eq!(said.last(), Some(&format!("reading {folder}")));
}

#[tokio::test]
async fn a_moved_file_keeps_its_contents_and_two_copies_share_one() {
    let ship = Ship::new(&[("a.log", "warp one"), ("old/b.log", "warp one")]).await;
    let first = ship.scan(DeleteLocalCopy).await;
    assert_eq!((first.files, first.new_contents), (2, 1));
    assert_eq!(ship.paths().await, ["a.log", "old/b.log"]);

    ship.rename("old/b.log", "c.log");
    let second = ship.scan(DeleteLocalCopy).await;
    assert_eq!((second.new_contents, second.contents_removed), (0, 0));
    assert_eq!(ship.paths().await, ["a.log", "c.log"]);
}

#[tokio::test]
async fn by_default_a_deleted_file_goes_and_nothing_is_copied() {
    let ship = Ship::new(&[("a.log", "warp one"), ("b.log", "warp two")]).await;
    ship.scan(DeleteLocalCopy).await;
    assert!(ship.copies().await.is_empty());

    ship.remove("b.log");
    let after = ship.scan(DeleteLocalCopy).await;
    assert_eq!((after.contents_removed, after.kept_deleted), (1, 0));
    assert_eq!(ship.says().await, ["warp one"]);
    assert!(ship.deleted().await.is_empty());
}

#[tokio::test]
async fn a_deleted_file_is_kept_with_its_bytes_until_told_otherwise() {
    let ship = Ship::new(&[("a.log", "warp one"), ("b.log", "warp two")]).await;
    // The files were met before anyone asked to keep them.
    ship.scan(DeleteLocalCopy).await;
    ship.scan(KeepLocalCopy).await;
    assert_eq!(ship.copies().await, ["warp one", "warp two"]);

    ship.remove("b.log");
    for _ in 0..2 {
        let after = ship.scan(KeepLocalCopy).await;
        assert_eq!((after.contents_removed, after.kept_deleted), (0, 1));
        assert_eq!(ship.paths().await, ["a.log"]);
        assert_eq!(ship.deleted().await, ["b.log"]);
        assert_eq!(ship.says().await, ["warp one", "warp two"]);
        assert_eq!(ship.copies().await, ["warp one", "warp two"]);
    }

    let after = ship.scan(DeleteLocalCopy).await;
    assert_eq!((after.contents_removed, after.kept_deleted), (1, 0));
    assert_eq!(ship.says().await, ["warp one"]);
    assert!(ship.deleted().await.is_empty());
    assert!(ship.copies().await.is_empty());
}

/// Only what is nowhere in the folder is deleted.
#[tokio::test]
async fn a_moved_an_edited_and_a_restored_file_are_not_deleted() {
    let ship = Ship::new(&[("a.log", "warp one"), ("b.log", "warp two")]).await;
    ship.scan(KeepLocalCopy).await;
    ship.rename("a.log", "moved.log");
    ship.write("b.log", "warp three");
    ship.scan(KeepLocalCopy).await;
    assert!(ship.deleted().await.is_empty());
    assert_eq!(ship.says().await, ["warp one", "warp three"]);
    assert_eq!(ship.copies().await, ["warp one", "warp three"]);

    ship.remove("moved.log");
    ship.scan(KeepLocalCopy).await;
    assert_eq!(ship.deleted().await, ["moved.log"]);
    ship.write("elsewhere.log", "warp one");
    ship.scan(KeepLocalCopy).await;
    assert!(ship.deleted().await.is_empty());
}

/// One that went before it was ever copied has nothing to show.
#[tokio::test]
async fn a_file_that_went_before_it_was_copied_is_not_kept() {
    let ship = Ship::new(&[("a.log", "warp one"), ("b.log", "warp two")]).await;
    ship.scan(DeleteLocalCopy).await;
    ship.remove("b.log");
    let after = ship.scan(KeepLocalCopy).await;
    assert_eq!((after.contents_removed, after.kept_deleted), (1, 0));
    assert_eq!(ship.says().await, ["warp one"]);
}

#[tokio::test]
async fn a_file_that_will_not_parse_costs_itself_alone_and_is_tried_again() {
    let ship = Ship::new(&[
        ("a.log", "red alert"),
        ("b.log", "garbled"),
        ("c.log", "tea"),
    ])
    .await;
    let failed = || test_sql!("SELECT scope_key FROM problems ORDER BY scope_key");
    let first = ship.scan(DeleteLocalCopy).await;
    assert_eq!((first.new_contents, first.errors), (1, 2));
    assert_eq!(ship.paths().await, ["c.log"]);
    assert_eq!(
        ship.all(failed()).await,
        ["log_paths:a.log", "log_paths:b.log"]
    );

    ship.write("a.log", "stand down");
    ship.scan(DeleteLocalCopy).await;
    assert_eq!(ship.paths().await, ["a.log", "c.log"]);
    assert_eq!(ship.all(failed()).await, ["log_paths:b.log"]);
}

#[tokio::test]
async fn a_file_grown_over_the_limit_keeps_what_it_had() {
    let ship = Ship::new(&[("a.log", "warp one")]).await;
    ship.scan(KeepLocalCopy).await;
    ship.write("a.log", &"warp ".repeat(40));
    let after = ship.scan(KeepLocalCopy).await;
    assert_eq!((after.too_large, after.kept_deleted), (1, 0));
    assert_eq!(ship.paths().await, ["a.log"]);
    assert_eq!(ship.says().await, ["warp one"]);
}
