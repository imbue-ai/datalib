//! End-to-end scan of the checked-in TNG-themed directory tree.

use std::collections::BTreeSet;
use std::path::PathBuf;

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl_file_inventory::ingest::{self, FetchOptions, RawDb};
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_sql::{test_sql_id, Sql};
use sqlx::Row;
use tempfile::TempDir;

fn fixture_dir() -> PathBuf {
    let dir = std::env::var("FILE_INVENTORY_TNG_DIR")
        .expect("FILE_INVENTORY_TNG_DIR must be set by the BUILD rule's env");
    PathBuf::from(dir)
}

/// Recursively copy `src` into `dst`, **dereferencing symlinks** (each file's
/// content is copied as a real regular file). bazel stages runfiles as
/// symlinks; file_inventory correctly distinguishes a symlink from a regular file, so
/// scanning the runfiles tree directly would index every fixture file as a
/// symlink. Copying it first reproduces what a real user's directory looks
/// like on disk.
fn copy_deref(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        // `metadata()` follows symlinks, so a runfiles symlink-to-dir reads as
        // a dir and a symlink-to-file as a file.
        if std::fs::metadata(&from).unwrap().is_dir() {
            copy_deref(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

/// Every entry id across both tables, tagged with the table it came from.
async fn entry_ids(db: &RawDb) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for (table, sql) in [
        ("dirs", "SELECT id FROM dirs ORDER BY id"),
        ("files", "SELECT id FROM files ORDER BY id"),
    ] {
        let rows = Sql::dynamic(test_sql_id!(), sql)
            .query()
            .fetch_all(db.pool())
            .await
            .unwrap();
        out.extend(
            rows.into_iter()
                .map(|r| (r.try_get::<String, _>("id").unwrap(), table)),
        );
    }
    out
}

#[tokio::test]
async fn scans_tng_tree() {
    let staged = fixture_dir();
    assert!(
        staged.join("captains_log.txt").exists(),
        "fixture not staged at {}",
        staged.display()
    );
    // Copy the fixture into a tempdir as real files (deref the runfiles
    // symlinks), then scan that. Keep the doltlite db OUT of the scanned tree.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("tree");
    copy_deref(&staged, &root);
    let db_path = tmp.path().join("file_inventory.doltlite_db");

    // A temp cache: tests must never read or write this host's real one.
    let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
        .await
        .unwrap();
    // The test owns the store: one connection for the scan and the
    // assertions both, because the file takes one writer at a time.
    let db = RawDb::open(&db_path).await.unwrap();
    let summary = ingest::fetch(FetchOptions {
        db: db.clone(),
        source_id: "file_inventory-tng".to_string(),
        root: root.clone(),
        target_doltlite_branch: None,
        cache,
        // Read-only against the fixture — never write breadcrumbs into it.
        no_stamp: true,
        progress: Progress::noop(),
        control: DownloadControl::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    })
    .await
    .expect("scan TNG tree");

    assert_eq!(summary.errors, 0, "no walker errors");
    assert_eq!(summary.files_reused, 0, "first scan: nothing cached");
    assert_eq!(summary.stamped_directories, 0, "no_stamp=true");
    // root (D) + bridge (D) + holodeck (D) = 3 dirs;
    // captains_log, crew_manifest, bridge/viewscreen, holodeck/program_picard
    // = 4 files. helm.tmp is ignored; .file_inventory.toml is metadata, not a row.
    assert_eq!(summary.dirs, 3, "root + bridge + holodeck");
    assert_eq!(summary.files_hashed, 4);
    assert_eq!(summary.symlinks, 0);
    assert_eq!(summary.entries_scanned, 7);

    let rows = entry_ids(&db).await;
    let ids: BTreeSet<&str> = rows.iter().map(|(id, _)| id.as_str()).collect();
    let dirs: BTreeSet<&str> = rows
        .iter()
        .filter(|(_, table)| *table == "dirs")
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(
        dirs,
        ["", "bridge", "holodeck"].into_iter().collect(),
        "directories land in `dirs`, nowhere else"
    );
    let expected: BTreeSet<&str> = [
        "",
        "bridge",
        "bridge/viewscreen.txt",
        "captains_log.txt",
        "crew_manifest.txt",
        "holodeck",
        "holodeck/program_picard.txt",
    ]
    .into_iter()
    .collect();
    assert_eq!(ids, expected, "indexed entry set");

    // The cascade ignore + breadcrumb exclusion held.
    assert!(
        !ids.iter().any(|id| id.ends_with(".tmp")),
        "'*.tmp' files must be ignored"
    );
    assert!(
        !ids.iter().any(|id| id.ends_with(".file_inventory.toml")),
        ".file_inventory.toml is scanner metadata, never a content row"
    );
}
