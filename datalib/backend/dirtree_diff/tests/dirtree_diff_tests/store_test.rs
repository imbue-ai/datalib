//! The doltlite side, against real stores.

use std::path::Path;

use datalib_dirtree_diff::analyze::Explained;
use datalib_dirtree_diff::store::{self, Commit, Skip, Table};
use datalib_etl::doltlite_raw as dr;
use datalib_etl_file_inventory::ingest::schema_raw::{DIRS_DDL, FILES_DDL, LADDER};
use datalib_etl_file_inventory::ingest::RawDb;
use datalib_sql::{test_sql, test_sql_id, Sql};

/// A store file_inventory opens and seals, as a scan does. A `dir` row
/// lands in `dirs` (its `size_bytes` doubling as `entries`, which these
/// tests never read back), anything else in `files`.
async fn make_scan(path: &Path, rows: &[(&str, &str, i64, &str)]) -> Commit {
    let db = RawDb::open(path).await.unwrap();
    for (id, kind, size, digest) in rows {
        insert(db.pool(), id, kind, *size, digest).await;
    }
    dr::commit_run(db.pool(), "scan").await.unwrap();
    db.close().await;
    let pool = store::open_reader_on_main(path).await.unwrap();
    let commit = store::resolve_ref(&pool, "main").await.unwrap();
    pool.close().await;
    commit
}

async fn insert(pool: &sqlx::SqlitePool, id: &str, kind: &str, size: i64, digest: &str) {
    let blake3 = hex::decode(digest).unwrap();
    let query = if kind == "dir" {
        test_sql!("INSERT INTO dirs (id, size_bytes, entries, blake3) VALUES (?,?,?,?)")
            .query()
            .bind(id)
            .bind(size)
            .bind(size)
            .bind(blake3)
    } else {
        test_sql!("INSERT INTO files (id, kind, size_bytes, blake3) VALUES (?,?,?,?)")
            .query()
            .bind(id)
            .bind(kind)
            .bind(size)
            .bind(blake3)
    };
    query.execute(pool).await.unwrap();
}

/// Both tables' diffs, concatenated, the way the binary assembles them
/// when nothing is skipped.
async fn fetch_both(
    pool: &sqlx::SqlitePool,
    from: &Commit,
    to: &Commit,
) -> anyhow::Result<datalib_dirtree_diff::model::Diff> {
    let mut diff = store::fetch_diff(pool, Table::Dirs, from, to, &Skip::default()).await?;
    let files = store::fetch_diff(pool, Table::Files, from, to, &Skip::default()).await?;
    diff.removed.extend(files.removed);
    diff.added.extend(files.added);
    diff.modified.extend(files.modified);
    Ok(diff)
}

fn digest(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}

/// The headline capability: two files that share no history at all,
/// diffed against each other.
#[tokio::test]
async fn two_independent_files_unify_and_diff() {
    let tmp = tempfile::tempdir().unwrap();
    let left_path = tmp.path().join("before.doltlite_db");
    let right_path = tmp.path().join("after.doltlite_db");

    let left = make_scan(
        &left_path,
        &[
            ("docs", "dir", 30, &digest(0xaa)),
            ("docs/q3.txt", "file", 11, &digest(0xbb)),
            ("gone.txt", "file", 5, &digest(0xcc)),
        ],
    )
    .await;
    let right = make_scan(
        &right_path,
        &[
            // The same subtree, moved.
            ("archive", "dir", 30, &digest(0xaa)),
            ("archive/q3.txt", "file", 11, &digest(0xbb)),
            ("fresh.txt", "file", 7, &digest(0xdd)),
        ],
    )
    .await;
    assert_ne!(left, right, "the two scans must be distinct commits");

    let unified = tmp.path().join("unified.doltlite_db");
    let pool = store::unify(&unified, &left_path, &right_path)
        .await
        .unwrap();

    let diff = fetch_both(&pool, &left, &right).await.unwrap();
    let mut removed: Vec<&str> = diff.removed.iter().map(|e| e.path.as_str()).collect();
    let mut added: Vec<&str> = diff.added.iter().map(|e| e.path.as_str()).collect();
    removed.sort_unstable();
    added.sort_unstable();
    assert_eq!(removed, vec!["docs", "docs/q3.txt", "gone.txt"]);
    assert_eq!(added, vec!["archive", "archive/q3.txt", "fresh.txt"]);

    // The move is detectable because the digests survived the transfer.
    let moved_out = diff.removed.iter().find(|e| e.path == "docs").unwrap();
    let moved_in = diff.added.iter().find(|e| e.path == "archive").unwrap();
    assert_eq!(
        moved_out.digest, moved_in.digest,
        "a moved directory must keep its tree-hash across the unify"
    );
    assert_eq!(moved_in.kind, "dir", "a `dirs` row reads back as kind dir");
    assert_eq!(moved_in.entries, 30, "a `dirs` row carries its entry count");

    // The directory-level diff alone already tells the move story, and
    // the file diff can then leave the moved interior out.
    let dirs_only = store::fetch_diff(&pool, Table::Dirs, &left, &right, &Skip::default())
        .await
        .unwrap();
    assert_eq!(dirs_only.removed.len(), 1);
    assert_eq!(dirs_only.added.len(), 1);
    let skip = Skip::new(&Explained {
        moves: vec![("docs".into(), "archive".into())],
        ..Default::default()
    });
    let files_only = store::fetch_diff(&pool, Table::Files, &left, &right, &skip)
        .await
        .unwrap();
    let removed: Vec<&str> = files_only.removed.iter().map(|e| e.path.as_str()).collect();
    let added: Vec<&str> = files_only.added.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        removed,
        vec!["gone.txt"],
        "docs/q3.txt is implied by the move"
    );
    assert_eq!(
        added,
        vec!["fresh.txt"],
        "archive/q3.txt is implied by the move"
    );
    pool.close().await;
}

/// `store::unify` hands back the connection that fetched, so that
/// connection has to read the tables it fetched. On doltlite before
/// 0.50.12 it could not: the per-table modules were registered at open.
#[tokio::test]
async fn the_fetching_connection_sees_what_it_fetched() {
    let tmp = tempfile::tempdir().unwrap();
    let left_path = tmp.path().join("l.doltlite_db");
    let right_path = tmp.path().join("r.doltlite_db");
    let left = make_scan(&left_path, &[("a.txt", "file", 1, &digest(0x11))]).await;
    let right = make_scan(&right_path, &[("b.txt", "file", 1, &digest(0x22))]).await;

    let scratch = tmp.path().join("scratch.doltlite_db");
    let pool = store::open_scratch(&scratch).await.unwrap();
    for (name, path) in [("l", &left_path), ("r", &right_path)] {
        let url = format!("file://{}", std::fs::canonicalize(path).unwrap().display());
        test_sql!("SELECT dolt_remote('add', ?, ?)")
            .query()
            .bind(name)
            .bind(&url)
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("SELECT dolt_fetch(?)")
            .query()
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
    }

    let diff = fetch_both(&pool, &left, &right).await.unwrap();
    assert_eq!(diff.removed.len(), 1);
    assert_eq!(diff.added.len(), 1);
    pool.close().await;
}

/// Two commits in one file need no unification at all.
#[tokio::test]
async fn two_commits_in_one_file_diff_directly() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scans.doltlite_db");

    let first = make_scan(&path, &[("a.txt", "file", 1, &digest(0x11))]).await;
    let pool = store::open_scratch(&path).await.unwrap();
    test_sql!("INSERT INTO files (id, kind, size_bytes, blake3) VALUES ('b.txt','file',2,?)")
        .query()
        .bind(hex::decode(digest(0x22)).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    test_sql!("SELECT dolt_commit('-Am','second')")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    let second = store::resolve_ref(&pool, "HEAD").await.unwrap();

    let diff = fetch_both(&pool, &first, &second).await.unwrap();
    assert_eq!(diff.added.len(), 1);
    assert_eq!(diff.added[0].path, "b.txt");
    assert!(diff.removed.is_empty());
    pool.close().await;
}

/// Reads go through a pin, so a dirty working set is invisible.
#[tokio::test]
async fn reads_see_the_commit_not_the_working_set() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scan.doltlite_db");
    let commit = make_scan(&path, &[("a.txt", "file", 1, &digest(0x11))]).await;

    let pool = store::open_scratch(&path).await.unwrap();
    // Uncommitted: this lands in the working set only.
    test_sql!(
        "INSERT INTO files (id, kind, size_bytes, blake3) VALUES ('uncommitted.txt','file',9,?)"
    )
    .query()
    .bind(hex::decode(digest(0x33)).unwrap())
    .execute(&pool)
    .await
    .unwrap();

    let pinned = store::load_side(&pool, &commit).await.unwrap();
    let paths: Vec<&str> = pinned.iter().map(|e| e.path.as_str()).collect();
    assert!(
        !paths.contains(&"uncommitted.txt"),
        "a pinned read saw the working set: {paths:?}"
    );
    assert!(paths.contains(&"a.txt"));
    pool.close().await;
}

/// The digest lookup behind "deleted, or moved somewhere else?". It asks
/// for more digests than one statement once took, so a lookup that splits
/// or truncates the set loses the one that resolves.
#[tokio::test]
async fn digest_lookup_finds_surviving_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scan.doltlite_db");
    let commit = make_scan(
        &path,
        &[
            ("keep/original.txt", "file", 4, &digest(0x44)),
            ("other.txt", "file", 4, &digest(0x55)),
        ],
    )
    .await;

    let pool = store::open_scratch(&path).await.unwrap();
    let absent = (0..1000u32).map(|i| format!("{i:064x}"));
    let want = absent
        .chain([digest(0x99), digest(0x44)])
        .map(|d| ("file".to_string(), d.to_uppercase()))
        .collect();
    let found = store::lookup_digests(&pool, &commit, &want).await.unwrap();
    assert_eq!(
        found.get(&digest(0x44).to_uppercase()).map(String::as_str),
        Some("keep/original.txt")
    );
    assert!(
        !found.contains_key(&digest(0x99).to_uppercase()),
        "a digest nowhere in the tree must not resolve"
    );
    pool.close().await;
}

/// `duplicate_candidates` filters by size and short-circuits at zero.
#[tokio::test]
async fn duplicate_candidates_respect_the_threshold() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scan.doltlite_db");
    let commit = make_scan(
        &path,
        &[
            ("small.bin", "file", 10, &digest(0x66)),
            ("big.bin", "file", 5000, &digest(0x77)),
        ],
    )
    .await;
    let pool = store::open_scratch(&path).await.unwrap();

    let all = store::duplicate_candidates(&pool, &commit, 1)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);

    let big_only = store::duplicate_candidates(&pool, &commit, 1000)
        .await
        .unwrap();
    assert_eq!(big_only.len(), 1);
    assert_eq!(big_only[0].path, "big.bin");

    let off = store::duplicate_candidates(&pool, &commit, 0)
        .await
        .unwrap();
    assert!(off.is_empty(), "threshold 0 must skip the scan entirely");
    pool.close().await;
}

/// A ref name only means something inside its own file.
#[tokio::test]
async fn refs_resolve_against_their_own_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scan.doltlite_db");
    let head = make_scan(&path, &[("a.txt", "file", 1, &digest(0x11))]).await;

    let pool = store::open_scratch(&path).await.unwrap();
    assert_eq!(store::resolve_ref(&pool, "main").await.unwrap(), head);
    assert_eq!(store::resolve_ref(&pool, "HEAD").await.unwrap(), head);
    assert!(store::resolve_ref(&pool, "no-such-branch").await.is_err());
    pool.close().await;
}

/// A scan an older build wrote keeps each size in `size`, which file_inventory's
/// rung renamed to `size_bytes`. Read at that commit by this build's names,
/// the size is empty, so every entry on the older side read as 0 bytes and a
/// modified file's old size as 0; each commit is read by its own shape.
#[tokio::test]
async fn a_scan_from_before_size_bytes_reads_its_sizes() {
    assert_eq!(
        LADDER[store::SIZE_BYTES_RUNG as usize - 1].name,
        "files.size and dirs.size are size_bytes"
    );
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scan.doltlite_db");

    // The shape a build before the rung left: its two tables with `size`,
    // and a `_datalib_meta` that records no rung.
    let old = store::open_scratch(&path).await.unwrap();
    for ddl in [FILES_DDL, DIRS_DDL] {
        Sql::dynamic(test_sql_id!(), ddl.replace("size_bytes", "size"))
            .query()
            .execute(&old)
            .await
            .unwrap();
    }
    Sql::dynamic(test_sql_id!(), datalib_store_meta::DDL)
        .query()
        .execute(&old)
        .await
        .unwrap();
    for (id, size, byte) in [
        ("kept.txt", 10, 0x11),
        ("changed.txt", 20, 0x22),
        ("big.bin", 900, 0x33),
    ] {
        test_sql!("INSERT INTO files (id, kind, size, blake3) VALUES (?, 'file', ?, ?)")
            .query()
            .bind(id)
            .bind(size)
            .bind(hex::decode(digest(byte)).unwrap())
            .execute(&old)
            .await
            .unwrap();
    }
    test_sql!("SELECT dolt_commit('-Am','an older build scans')")
        .query()
        .execute(&old)
        .await
        .unwrap();
    old.close().await;
    let reader = store::open_reader_on_main(&path).await.unwrap();
    let before = store::resolve_ref(&reader, "main").await.unwrap();
    reader.close().await;

    // This build opens it, which climbs the rung, and scans again.
    let db = RawDb::open(&path).await.unwrap();
    test_sql!("UPDATE files SET size_bytes = 25, blake3 = ? WHERE id = 'changed.txt'")
        .query()
        .bind(hex::decode(digest(0x44)).unwrap())
        .execute(db.pool())
        .await
        .unwrap();
    dr::commit_run(db.pool(), "this build scans").await.unwrap();
    db.close().await;

    let pool = store::open_reader_on_main(&path).await.unwrap();
    let after = store::resolve_ref(&pool, "main").await.unwrap();
    assert_eq!(store::size_column(&pool, &before).await.unwrap(), "size");
    assert_eq!(
        store::size_column(&pool, &after).await.unwrap(),
        "size_bytes"
    );

    let diff = fetch_both(&pool, &before, &after).await.unwrap();
    let sizes: Vec<(&str, i64, i64)> = diff
        .modified
        .iter()
        .map(|(l, r)| (l.path.as_str(), l.size, r.size))
        .collect();
    assert_eq!(sizes, [("changed.txt", 20, 25)]);
    assert!(diff.added.is_empty() && diff.removed.is_empty(), "{diff:?}");

    let back = fetch_both(&pool, &after, &before).await.unwrap();
    let sizes: Vec<(&str, i64, i64)> = back
        .modified
        .iter()
        .map(|(l, r)| (l.path.as_str(), l.size, r.size))
        .collect();
    assert_eq!(sizes, [("changed.txt", 25, 20)]);

    let mut side: Vec<(String, i64)> = store::load_side(&pool, &before)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.path, e.size))
        .collect();
    side.sort();
    assert_eq!(
        side,
        [
            ("big.bin".to_string(), 900),
            ("changed.txt".to_string(), 20),
            ("kept.txt".to_string(), 10)
        ]
    );
    let big: Vec<String> = store::duplicate_candidates(&pool, &before, 500)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(big, ["big.bin"]);
    pool.close().await;
}
