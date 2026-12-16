//! Hermetic smoke test for `ingest::fetch`.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl_file_inventory::ingest::{self, FetchOptions, RawDb};
use datalib_etl_files::fingerprint_cache::{EntryKind, FingerprintCache};
use datalib_etl_files::fswalk::StampKind;
use datalib_sql::test_sql;
use sqlx::Row;
use tempfile::TempDir;

fn write(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn make_initial_tree(root: &Path) {
    write(&root.join(".file_inventory.toml"), b"ignore = ['*.tmp']\n");
    write(&root.join("hello.txt"), b"hello world\n");
    write(&root.join("empty.txt"), b"");
    write(&root.join("subdir/nested.txt"), b"nested");
    write(&root.join("subdir/another.txt"), b"another");
    write(&root.join("subdir/junk.tmp"), b"should not appear");
    #[cfg(unix)]
    symlink("subdir/nested.txt", root.join("hello.link")).unwrap();
}

fn hex(bytes: Vec<u8>) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Both tables, `dirs` first, each in id order.
async fn dump_entries(db: &RawDb) -> String {
    let mut out = String::new();
    let dirs =
        test_sql!("SELECT id, size_bytes, entries, blake3, identity_uuid FROM dirs ORDER BY id")
            .query()
            .fetch_all(db.pool())
            .await
            .unwrap();
    for r in dirs {
        let id: String = r.try_get("id").unwrap();
        let size: i64 = r.try_get("size_bytes").unwrap();
        let entries: i64 = r.try_get("entries").unwrap();
        let blake3 = hex(r.try_get("blake3").unwrap());
        let identity_uuid: Option<String> = r.try_get("identity_uuid").unwrap();
        out.push_str(&format!(
            "dir     id={id:24} size={size:5} entries={entries:3} blake3={blake3} uuid={identity_uuid:?}\n"
        ));
    }
    let files =
        test_sql!("SELECT id, kind, size_bytes, blake3, symlink_target FROM files ORDER BY id")
            .query()
            .fetch_all(db.pool())
            .await
            .unwrap();
    for r in files {
        let id: String = r.try_get("id").unwrap();
        let kind: String = r.try_get("kind").unwrap();
        let size: i64 = r.try_get("size_bytes").unwrap();
        let blake3 = hex(r.try_get("blake3").unwrap());
        let symlink_target: Option<String> = r.try_get("symlink_target").unwrap();
        out.push_str(&format!(
            "{kind:7} id={id:24} size={size:5} blake3={blake3} symlink={symlink_target:?}\n"
        ));
    }
    out
}

/// Verify the Unison cursor reached the host-local cache correctly:
/// every FILE entry should carry `stamp_kind = inode` on unix with
/// non-NULL `inode` + `dev`. If this fails, `fswalk::decide` will never
/// reuse anything, however unchanged the file is.
async fn assert_inode_stamp_kind(cache: &FingerprintCache, root: &Path) {
    let tree = cache.load_under(root).await.unwrap();
    let files: Vec<&String> = tree
        .paths()
        .filter(|rel| tree.kind(rel) == Some(EntryKind::File))
        .collect();
    assert!(
        !files.is_empty(),
        "no file entries in the fingerprint cache"
    );
    for rel in files {
        let cursor = tree.cursor(rel).expect("a cached entry has a cursor");
        #[cfg(unix)]
        {
            assert_eq!(
                cursor.stamp_kind,
                StampKind::Inode,
                "file {rel:?} has stamp_kind={:?} — expected Inode on unix",
                cursor.stamp_kind
            );
            assert!(
                cursor.inode.is_some(),
                "{rel:?} has stamp_kind=Inode but inode is NULL"
            );
            assert!(
                cursor.dev.is_some(),
                "{rel:?} has stamp_kind=Inode but dev is NULL"
            );
        }
        #[cfg(not(unix))]
        {
            assert_eq!(cursor.stamp_kind, StampKind::NoStamp, "{rel:?} on non-unix");
        }
    }
}

/// The test opens the store and keeps it: two connections to one
/// doltlite file is what breaks, so `fetch` gets the handle rather than
/// opening a second one.
fn fetch_opts(db: &RawDb, root: &Path, cache: FingerprintCache) -> FetchOptions {
    FetchOptions {
        db: db.clone(),
        source_id: "smoke".to_string(),
        root: root.to_path_buf(),
        target_doltlite_branch: None,
        cache,
        no_stamp: true,
        progress: Progress::noop(),
        control: DownloadControl::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    }
}

async fn dir_identity_uuid(db: &RawDb, id: &str) -> Option<String> {
    let row = test_sql!("SELECT identity_uuid FROM dirs WHERE id = ?")
        .query()
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    row.try_get::<Option<String>, _>("identity_uuid").unwrap()
}

#[tokio::test]
async fn initial_scan_and_incremental_rescan() {
    let tmp = TempDir::new().unwrap();
    // Keep the doltlite db OUT of the scan root so the scanner doesn't
    // index its own backing file.
    let root = tmp.path().join("tree");
    fs::create_dir(&root).unwrap();
    let db_path = tmp.path().join("file_inventory.doltlite_db");
    let db = RawDb::open(&db_path).await.unwrap();
    let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
        .await
        .unwrap();
    make_initial_tree(&root);

    // ── Phase A: initial scan ───────────────────────────────────────
    let summary_a = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .expect("initial fetch");
    assert_eq!(summary_a.errors, 0, "no walker errors");
    assert_eq!(summary_a.files_reused, 0, "nothing cached yet");
    assert_eq!(
        summary_a.stamped_directories, 0,
        "no_stamp=true, no breadcrumbs written"
    );
    // `junk.tmp` is ignored; `.file_inventory.toml` is scanner metadata, not
    // a content row. So `dirs` should hold root and subdir, and `files`
    //   hello.txt (F), empty.txt (F), hello.link (L),
    //   subdir/nested.txt (F), subdir/another.txt (F)
    // = 7 entries on unix; 6 on non-unix (no symlink).
    #[cfg(unix)]
    assert_eq!(summary_a.entries_scanned, 7);
    #[cfg(not(unix))]
    assert_eq!(summary_a.entries_scanned, 6);
    assert_inode_stamp_kind(&cache, &root).await;

    insta::assert_snapshot!("initial_scan", dump_entries(&db).await);

    // ── Phase A2: rescan with no changes — Unison fast path ─────────
    // This is the test that the inode-based cursor is actually
    // doing its job. All four FILE rows should reuse their cached
    // blake3 against the unchanged (mtime, size, inode) triple;
    // only the symlink and the two directories should rehash.
    let summary_a2 = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .expect("unchanged rescan");
    assert_eq!(summary_a2.errors, 0);
    #[cfg(unix)]
    {
        assert_eq!(summary_a2.entries_scanned, 7);
        // 4 files (hello, empty, another, nested) reuse from cache.
        assert_eq!(
            summary_a2.files_reused, 4,
            "fast-rescan cache should reuse every unchanged file's blake3; \
             got summary {summary_a2:?}",
        );
        // No file content is re-read on an unchanged rescan; the symlink
        // and the two dirs recompute their hash for free (no bytes).
        assert_eq!(summary_a2.files_hashed, 0, "no file content re-read");
        assert_eq!(summary_a2.dirs, 2);
        assert_eq!(summary_a2.symlinks, 1);
        assert_eq!(
            summary_a2.bytes_hashed, 0,
            "zero bytes hashed when nothing changed"
        );
    }

    // ── Phase B: edits + incremental rescan ─────────────────────────
    // Modify subdir/nested.txt: content change → blake3 change.
    write(&root.join("subdir/nested.txt"), b"nested-modified");
    // Touch hello.txt by re-writing identical bytes: mtime bumps,
    // content unchanged. Rescan should rehash but produce the same
    // blake3.
    write(&root.join("hello.txt"), b"hello world\n");
    // Add a new file under subdir.
    write(&root.join("subdir/added.txt"), b"brand new");
    // DELETE one file. The scan does not write it, so its row should
    // be gone from `files` (visible in the after_edits snapshot).
    fs::remove_file(root.join("empty.txt")).unwrap();

    let summary_b = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .expect("incremental fetch");
    assert_eq!(summary_b.errors, 0);
    // Scanned this time: root, hello.txt, hello.link, subdir,
    // subdir/another.txt, subdir/nested.txt, subdir/added.txt = 7.
    // (empty.txt is gone.)
    // Reused: subdir/another.txt is the only file whose
    // (mtime,size,inode) triple is unchanged across the edit set.
    // hello.txt was re-written (mtime bump). nested.txt was
    // re-written (content change). added.txt is new. empty.txt is
    // gone and doesn't appear.
    #[cfg(unix)]
    {
        assert_eq!(summary_b.entries_scanned, 7);
        // another.txt is the only unchanged file → reused.
        assert_eq!(summary_b.files_reused, 1);
        // hello.txt (mtime bump), nested.txt (content), added.txt (new)
        // → 3 files actually re-read and hashed.
        assert_eq!(summary_b.files_hashed, 3);
        assert_eq!(summary_b.dirs, 2);
        assert_eq!(summary_b.symlinks, 1);
    }

    let dump_b = dump_entries(&db).await;
    // The prune after the walk: the deleted file must not appear.
    assert!(
        !dump_b.contains("empty.txt"),
        "empty.txt was deleted but row survives: \n{dump_b}",
    );
    insta::assert_snapshot!("after_edits", dump_b);
}

/// Stamping is the same streaming scan plus a post-write enrichment
/// pass: a dir whose cascade enables `stamp_me_with_uuid` gets a UUID
/// breadcrumb written into it and its `dirs.identity_uuid` set. A
/// second scan is idempotent — it reuses the existing breadcrumb and
/// writes no new ones.
#[tokio::test]
async fn stamping_writes_breadcrumb_and_sets_identity_uuid() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("tree");
    fs::create_dir(&root).unwrap();
    let db_path = tmp.path().join("file_inventory.doltlite_db");
    let db = RawDb::open(&db_path).await.unwrap();
    let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
        .await
        .unwrap();

    // `subdir` opts into stamping via its own `.file_inventory.toml`; the rest
    // of the tree does not.
    write(&root.join("hello.txt"), b"hello world\n");
    write(
        &root.join("subdir/.file_inventory.toml"),
        b"stamp_me_with_uuid = true\n",
    );
    write(&root.join("subdir/nested.txt"), b"nested");

    let mut opts = fetch_opts(&db, &root, cache.clone());
    opts.no_stamp = false;
    let summary = ingest::fetch(opts).await.expect("stamping fetch");
    assert_eq!(summary.errors, 0);
    assert_eq!(
        summary.stamped_directories, 1,
        "exactly `subdir` should be newly stamped"
    );

    // The breadcrumb file now carries an identity block...
    let breadcrumb = fs::read_to_string(root.join("subdir/.file_inventory.toml")).unwrap();
    assert!(
        breadcrumb.contains("[identity]") && breadcrumb.contains("uuid ="),
        "breadcrumb missing identity block:\n{breadcrumb}",
    );
    assert!(
        breadcrumb.contains("stamp_me_with_uuid = true"),
        "breadcrumb must preserve the user's stamp_me_with_uuid key:\n{breadcrumb}",
    );

    // ...and the `subdir` row carries the matching identity_uuid, while
    // an un-opted-in dir (root) stays NULL.
    let stamped = dir_identity_uuid(&db, "subdir").await;
    assert!(stamped.is_some(), "subdir row should carry identity_uuid");
    assert_eq!(
        dir_identity_uuid(&db, "").await,
        None,
        "root opted out, so its identity_uuid stays NULL"
    );

    // Second scan: idempotent. No new breadcrumb, same UUID reused.
    let mut opts2 = fetch_opts(&db, &root, cache.clone());
    opts2.no_stamp = false;
    let summary2 = ingest::fetch(opts2).await.expect("rescan");
    assert_eq!(
        summary2.stamped_directories, 0,
        "rescan reuses the existing breadcrumb — nothing newly stamped"
    );
    assert_eq!(
        dir_identity_uuid(&db, "subdir").await,
        stamped,
        "rescan must keep the same identity_uuid"
    );
}

/// The cache is keyed by ABSOLUTE path, which is what lets every root on
/// the host share one cache. A relative `--root` must
/// not produce relative keys: the same relative name used from two
/// directories would put two unrelated trees on one key.
#[tokio::test]
async fn the_cache_is_keyed_absolutely_even_for_a_relative_root() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
        .await
        .unwrap();

    // Two distinct trees that share a relative name.
    for (tree, body) in [("one", "x"), ("two", "y")] {
        let root = tmp.path().join(tree).join("sub");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("f.txt"), body).unwrap();

        let db_path = tmp.path().join(format!("{tree}.doltlite_db"));
        let db = RawDb::open(&db_path).await.unwrap();
        let mut opts = fetch_opts(&db, &root, cache.clone());
        // A non-canonical root: the shape that broke it. The original
        // bug was a *relative* `--root`, which cannot be exercised here
        // without `set_current_dir` — racy under a threaded runner — but
        // both go through the same `canonicalize`, and canonicalize
        // always yields an absolute path.
        opts.root = root.join("..").join("sub");
        ingest::fetch(opts).await.unwrap();
    }

    let rows: Vec<String> = test_sql!("SELECT abs_path FROM fingerprints")
        .query_scalar()
        .fetch_all(cache.pool())
        .await
        .unwrap();
    assert!(!rows.is_empty(), "nothing reached the cache");
    for path in &rows {
        assert!(
            path.starts_with('/'),
            "relative key {path:?} in the cache — two trees could collide on it"
        );
    }
    let unique: std::collections::BTreeSet<&String> = rows.iter().collect();
    assert_eq!(
        unique.len(),
        rows.len(),
        "two trees collided on one cache key"
    );
    // Both trees are present and distinct.
    assert_eq!(
        rows.iter().filter(|p| p.ends_with("/sub/f.txt")).count(),
        2,
        "expected one `sub/f.txt` per tree, got {rows:?}"
    );
}

/// A symlinked route to a tree must share the cache with the real one.
#[tokio::test]
async fn a_symlinked_root_shares_the_cache_with_its_real_path() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(real.join("sub")).unwrap();
    std::fs::write(real.join("sub/f.bin"), b"content").unwrap();
    // A symlink inside the tree, pointing at a sibling.
    std::os::unix::fs::symlink(real.join("sub/f.bin"), real.join("inside.link")).unwrap();

    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
        .await
        .unwrap();

    // Scan through the symlinked route first.
    let a_path = tmp.path().join("a.doltlite_db");
    let db_a = RawDb::open(&a_path).await.unwrap();
    let via_link = ingest::fetch(fetch_opts(&db_a, &link, cache.clone()))
        .await
        .unwrap();
    assert_eq!(via_link.files_hashed, 1, "the first scan should hash");
    assert_eq!(via_link.symlinks, 1, "the in-tree symlink stays a symlink");

    // The real route reuses all of it.
    let b_path = tmp.path().join("b.doltlite_db");
    let db_b = RawDb::open(&b_path).await.unwrap();
    let via_real = ingest::fetch(fetch_opts(&db_b, &real, cache.clone()))
        .await
        .unwrap();
    assert_eq!(
        via_real.files_hashed, 0,
        "the real path rehashed what the symlinked path had already cached"
    );
    assert_eq!(via_real.files_reused, 1);

    let keys: Vec<String> = test_sql!("SELECT abs_path FROM fingerprints")
        .query_scalar()
        .fetch_all(cache.pool())
        .await
        .unwrap();
    let canonical = real.canonicalize().unwrap();
    for key in &keys {
        assert!(
            key.starts_with(canonical.to_str().unwrap()),
            "entry {key:?} was keyed under the symlink rather than the real path"
        );
    }
    // The in-tree symlink is keyed where it was walked, not where it points.
    assert!(
        keys.iter().any(|k| k.ends_with("/inside.link")),
        "the in-tree symlink was resolved away instead of recorded: {keys:?}"
    );
}

/// A path that is really gone leaves the cache; a path this scan merely
/// filtered out does not.
#[tokio::test]
async fn deleted_paths_leave_the_cache_but_filtered_ones_stay() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tree");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("kept.bin"), b"a").unwrap();
    std::fs::write(root.join("doomed.bin"), b"b").unwrap();
    std::fs::write(root.join("scratch.tmp"), b"c").unwrap();

    let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
        .await
        .unwrap();
    let db_path = tmp.path().join("s.doltlite_db");
    let db = RawDb::open(&db_path).await.unwrap();
    ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .unwrap();
    assert_eq!(cache.count().await.unwrap(), 4, "root + three files");

    // One file really goes; the other is merely filtered out.
    std::fs::remove_file(root.join("doomed.bin")).unwrap();
    std::fs::write(root.join(".file_inventory.toml"), "ignore = [\"*.tmp\"]\n").unwrap();
    ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .unwrap();

    let keys: Vec<String> = test_sql!("SELECT abs_path FROM fingerprints")
        .query_scalar()
        .fetch_all(cache.pool())
        .await
        .unwrap();
    assert!(
        !keys.iter().any(|k| k.ends_with("doomed.bin")),
        "a deleted path stayed in the cache: {keys:?}"
    );
    assert!(
        keys.iter().any(|k| k.ends_with("scratch.tmp")),
        "an ignored-but-present path was evicted: {keys:?}"
    );

    // And the filtered file is still cheap when a later scan wants it.
    std::fs::remove_file(root.join(".file_inventory.toml")).unwrap();
    let after = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .unwrap();
    assert_eq!(
        after.files_hashed, 0,
        "the previously-ignored file had to be rehashed"
    );
}

/// The scan reports which cache it used and how much moved through it.
#[tokio::test]
async fn the_summary_accounts_for_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tree");
    std::fs::create_dir_all(&root).unwrap();
    for i in 0..5 {
        std::fs::write(root.join(format!("f{i}.txt")), format!("body {i}")).unwrap();
    }
    let cache_path = tmp.path().join("fingerprints.sqlite");
    let cache = FingerprintCache::open(&cache_path).await.unwrap();
    let db_path = tmp.path().join("s.doltlite_db");
    let db = RawDb::open(&db_path).await.unwrap();

    // Cold: nothing to read, everything written (5 files + the root).
    let cold = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .unwrap();
    assert_eq!(cold.cache_entries_loaded, 0);
    assert_eq!(cold.cache_entries_written, 6);
    assert_eq!(cold.cache_entries_deleted, 0);
    assert_eq!(
        cold.cache_path,
        cache_path.canonicalize().unwrap(),
        "the reported path must be the resolved one, not as typed"
    );

    // Warm: everything read back, everything rewritten.
    let warm = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .unwrap();
    assert_eq!(warm.cache_entries_loaded, 6);
    assert_eq!(warm.cache_entries_written, 6);
    assert_eq!(warm.cache_entries_deleted, 0);

    // Delete two: read the old six, write the surviving four, drop two.
    std::fs::remove_file(root.join("f0.txt")).unwrap();
    std::fs::remove_file(root.join("f1.txt")).unwrap();
    let after = ingest::fetch(fetch_opts(&db, &root, cache.clone()))
        .await
        .unwrap();
    assert_eq!(after.cache_entries_loaded, 6);
    assert_eq!(after.cache_entries_written, 4);
    assert_eq!(
        after.cache_entries_deleted, 2,
        "the two deleted paths should have been forgotten"
    );
}
