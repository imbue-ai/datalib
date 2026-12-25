//! End-to-end tests for the SQLite→doltlite mirror engine, against a
//! Lightroom-shaped fixture.

use std::path::{Path, PathBuf};

use anyhow::Result;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl_sqlite_mirror::{mirror, MirrorIndex, MirrorOptions, MirrorStats, SnapshotBy};
use datalib_sql::{test_sql, test_sql_id, Sql};

/// What `lightroom`'s `skip_xmp` expands to; spelled out here so the
/// engine's tests do not depend on a provider's config crate.
const XMP_COLUMN_PATTERNS: &[&str] = &[
    "Adobe_AdditionalMetadata.xmp",
    "AgMetadataSearchIndex.*SearchIndex",
    "AgMetadataSearchIndex.searchIndex",
];

// Harness

/// A catalog + mirror pair in a tempdir, with the fixture already copied
/// in so tests can edit it freely.
struct Fixture {
    _dir: tempfile::TempDir,
    catalog: PathBuf,
    mirror: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let catalog = dir.path().join("TngCatalog.lrcat");
        std::fs::copy(fixture_catalog(), &catalog).expect("stage catalog fixture");
        // `fs::copy` carries the source's mode across, and a Bazel
        // runfile is read-only. These tests play the part of Lightroom
        // editing the library, so the staged copy has to be writable.
        let mut perms = std::fs::metadata(&catalog)
            .expect("stat catalog")
            .permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&catalog, perms).expect("make catalog writable");
        let mirror = dir.path().join("entities.doltlite_db");
        Self {
            _dir: dir,
            catalog,
            mirror,
        }
    }

    fn options(&self) -> MirrorOptions {
        MirrorOptions {
            stable_key_columns: vec!["id_global".to_string()],
            ..MirrorOptions::new(&self.catalog)
        }
    }

    async fn ingest_with(&self, opts: MirrorOptions) -> Result<(MirrorStats, Option<String>)> {
        let pool = mirror::open_mirror(&self.mirror).await?;
        let stats = mirror::run(&pool, &opts, &Progress::noop()).await?;
        let commit = dr::commit_run(&pool, &format!("mirror: {}", stats.summary())).await?;
        pool.close().await;
        Ok((stats, commit))
    }

    async fn ingest(&self) -> Result<(MirrorStats, Option<String>)> {
        self.ingest_with(self.options()).await
    }

    async fn edit_catalog(&self, stmts: &[&str]) -> Result<()> {
        let pool = mirror::open_sqlite(&self.catalog, false).await?;
        for s in stmts {
            // Test: `stmts` are literal catalog edits written by the test itself.
            Sql::dynamic(test_sql_id!(), *s)
                .query()
                .execute(&pool)
                .await
                .map_err(|e| anyhow::anyhow!("{s}: {e}"))?;
        }
        pool.close().await;
        Ok(())
    }

    async fn mirror_pool(&self) -> Result<SqlitePool> {
        mirror::open_sqlite(&self.mirror, false).await
    }
}

fn fixture_catalog() -> PathBuf {
    let p = std::env::var("SQLITE_MIRROR_TNG_CATALOG")
        .expect("SQLITE_MIRROR_TNG_CATALOG must point at the generated .lrcat fixture");
    let p = PathBuf::from(p);
    assert!(p.exists(), "catalog fixture missing at {}", p.display());
    p
}

async fn scalar_i64(pool: &SqlitePool, sql: &str) -> i64 {
    Sql::dynamic(test_sql_id!(), sql)
        .query()
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .get::<i64, _>(0)
}

async fn opt_string(pool: &SqlitePool, sql: &str) -> Option<String> {
    Sql::dynamic(test_sql_id!(), sql)
        .query()
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .map(|r| r.get::<String, _>(0))
}

async fn commit_count(pool: &SqlitePool) -> i64 {
    scalar_i64(pool, "SELECT COUNT(*) FROM dolt_log").await
}

async fn diff_types(pool: &SqlitePool, table: &str, commit: &str) -> Vec<String> {
    let sql =
        format!("SELECT diff_type FROM dolt_diff_{table} WHERE to_commit = ? OR from_commit = ?");
    let rows = Sql::dynamic(test_sql_id!(), sql.as_str())
        .query()
        .bind(commit)
        .bind(commit)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut v: Vec<String> = rows
        .iter()
        .map(|r| r.get::<String, _>("diff_type"))
        .collect();
    v.sort();
    v
}

async fn mirror_columns(pool: &SqlitePool, table: &str) -> Vec<String> {
    let rows = Sql::dynamic(test_sql_id!(), format!("PRAGMA table_xinfo(\"{table}\")"))
        .query()
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("table_xinfo({table}): {e}"));
    rows.iter().map(|r| r.get::<String, _>("name")).collect()
}

/// A table's primary-key columns, in key order.
async fn mirror_pk(pool: &SqlitePool, table: &str) -> Vec<String> {
    let rows = Sql::dynamic(test_sql_id!(), format!("PRAGMA table_xinfo(\"{table}\")"))
        .query()
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("table_xinfo({table}): {e}"));
    let mut keyed: Vec<(i64, String)> = rows
        .iter()
        .map(|r| (r.get::<i64, _>("pk"), r.get::<String, _>("name")))
        .filter(|(pk, _)| *pk > 0)
        .collect();
    keyed.sort_by_key(|(pk, _)| *pk);
    keyed.into_iter().map(|(_, n)| n).collect()
}

const CATALOG_TABLES: &[&str] = &[
    "Adobe_AdditionalMetadata",
    "Adobe_imageDevelopSettings",
    "Adobe_images",
    "AgHarvestedExifMetadata",
    "AgHarvestedIptcMetadata",
    "AgInternedExifCameraModel",
    "AgInternedExifLens",
    "AgInternedIptcCity",
    "AgInternedIptcCountry",
    "AgInternedIptcCreator",
    "AgInternedIptcLocation",
    "AgInternedIptcState",
    "AgLibraryCollection",
    "AgLibraryCollectionImage",
    "AgLibraryFace",
    "AgLibraryFile",
    "AgLibraryFolder",
    "AgLibraryIPTC",
    "AgLibraryImageChangeCounter",
    "AgLibraryKeyword",
    "AgLibraryKeywordFace",
    "AgLibraryKeywordImage",
    "AgLibraryPublishedCollection",
    "AgLibraryPublishedCollectionImage",
    "AgLibraryRootFolder",
    "AgMetadataSearchIndex",
    "AgOzSpaceIds",
    "MigrationSchemaVersion",
];

// 1. First ingest

#[tokio::test]
async fn first_ingest_lands_every_table_and_row() -> Result<()> {
    let f = Fixture::new();
    let (stats, commit) = f.ingest().await?;

    assert_eq!(stats.tables, CATALOG_TABLES.len());
    assert_eq!(stats.columns_dropped, 0, "no filters configured");
    assert!(commit.is_some(), "a first ingest must produce a commit");

    let pool = f.mirror_pool().await?;
    for t in CATALOG_TABLES {
        let src = mirror::open_sqlite(&f.catalog, false).await?;
        let want = scalar_i64(&src, &format!("SELECT COUNT(*) FROM \"{t}\"")).await;
        src.close().await;
        let got = scalar_i64(&pool, &format!("SELECT COUNT(*) FROM \"{t}\"")).await;
        assert_eq!(got, want, "row count for {t}");
    }
    assert_eq!(
        stats.rows,
        4 + 2 + 4 + 2 + 2 + 6 + 6 + 5 + 5 + 4 + 3 + 2 + 4 + 12 + 5 + 10 + 2 + 1 + 1 + 4 + 2 + 1,
        "total rows mirrored"
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn indexes_and_triggers_are_not_mirrored() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;

    // `sqlite_autoindex_*` rows are excluded because they are the storage
    // engine's, not the source catalog's: doltlite reports an implicit
    // index for every non-INTEGER primary key, as stock SQLite does.
    // `problems_by_scope` is every raw store's own, on its `problems`.
    const NAMED_INDEXES_AND_TRIGGERS: &str = "SELECT COUNT(*) FROM sqlite_master \
           WHERE type IN ('index', 'trigger') \
             AND name NOT GLOB 'sqlite_autoindex_*' \
             AND name <> 'problems_by_scope'";

    // Prove the assertion below is not vacuous: the source really does
    // carry named indexes and a trigger for the mirror to drop.
    let src = mirror::open_sqlite(&f.catalog, false).await?;
    let in_source = scalar_i64(&src, NAMED_INDEXES_AND_TRIGGERS).await;
    src.close().await;
    assert!(
        in_source > 0,
        "the fixture catalog must define named indexes/triggers, else this \
         test cannot fail"
    );

    let pool = f.mirror_pool().await?;
    let n = scalar_i64(&pool, NAMED_INDEXES_AND_TRIGGERS).await;
    assert_eq!(
        n, 0,
        "the mirror keeps tables only — see lib.rs §What generic costs"
    );
    pool.close().await;
    Ok(())
}

const BY_FILE_FORMAT: MirrorIndex = MirrorIndex {
    name: "adobe_images_by_file_format",
    table: "Adobe_images",
    columns: &["fileFormat"],
    unique: false,
};

/// An index a provider names is made on its table, and made again by
/// the next run, which refills the table; a read by its column uses it.
#[tokio::test]
async fn an_index_a_provider_names_is_made_each_run() -> Result<()> {
    let f = Fixture::new();
    let with_index = || MirrorOptions {
        indexes: &[BY_FILE_FORMAT],
        ..f.options()
    };
    let plan = "EXPLAIN QUERY PLAN SELECT id_local FROM Adobe_images WHERE fileFormat = 'RAW'";
    for run in ["first", "second"] {
        if run == "second" {
            f.edit_catalog(&[
                "UPDATE Adobe_images SET rating = 1 WHERE id_global = 'IMAGE-0102-DATA'",
            ])
            .await?;
        }
        f.ingest_with(with_index()).await?;
        let pool = f.mirror_pool().await?;
        let held = scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'adobe_images_by_file_format'",
        )
        .await;
        let steps: Vec<(i64, i64, i64, String)> = Sql::dynamic(test_sql_id!(), plan)
            .query_as()
            .fetch_all(&pool)
            .await?;
        pool.close().await;
        assert_eq!(held, 1, "{run} run");
        assert!(
            steps
                .iter()
                .any(|s| s.3.contains("adobe_images_by_file_format")),
            "{run} run: {steps:?}"
        );
    }
    Ok(())
}

/// An index over a column the mirror leaves out cannot be made, and the
/// run says which.
#[tokio::test]
async fn an_index_over_a_column_left_out_is_refused() -> Result<()> {
    let f = Fixture::new();
    let opts = MirrorOptions {
        exclude_columns: vec!["Adobe_images.fileFormat".to_string()],
        indexes: &[BY_FILE_FORMAT],
        ..f.options()
    };
    let err = f.ingest_with(opts).await.expect_err("refused");
    assert!(
        format!("{err:#}").contains("names column \"fileFormat\""),
        "{err:#}"
    );
    Ok(())
}

#[tokio::test]
async fn dynamic_types_survive_the_copy() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    let pool = f.mirror_pool().await?;
    // `xmp` is an untyped column holding a BLOB. A mirror that decided
    // untyped columns "are TEXT" would round-trip this as a string.
    let ty = opt_string(
        &pool,
        "SELECT typeof(xmp) FROM Adobe_AdditionalMetadata WHERE image = 101",
    )
    .await;
    assert_eq!(ty.as_deref(), Some("blob"));
    // …and a NULL stays NULL rather than becoming an empty string.
    let n = scalar_i64(
        &pool,
        "SELECT COUNT(*) FROM Adobe_images WHERE rating IS NULL",
    )
    .await;
    assert_eq!(n, 1, "the unrated image keeps its NULL rating");
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn large_values_round_trip_byte_for_byte() -> Result<()> {
    // The regression test for a doltlite bug that this provider walked
    // straight into (dolthub/doltlite#2327, fixed upstream in v0.11.53):
    // `INSERT … SELECT` from an ATTACHed plain SQLite file into a table
    // whose primary key is not a rowid alias silently corrupted every
    // value over ~4 KB, giving each row after the first the *first*
    // row's bytes truncated to its own length.
    let f = Fixture::new();
    f.ingest().await?;

    let src = mirror::open_sqlite(&f.catalog, false).await?;
    let want: Vec<(String, String)> = test_sql!(
        "SELECT id_global, hex(xmp) AS h FROM Adobe_AdditionalMetadata ORDER BY id_global"
    )
    .query()
    .fetch_all(&src)
    .await?
    .iter()
    .map(|r| (r.get::<String, _>("id_global"), r.get::<String, _>("h")))
    .collect();
    src.close().await;

    let pool = f.mirror_pool().await?;
    let got: Vec<(String, String)> = test_sql!(
        "SELECT id_global, hex(xmp) AS h FROM Adobe_AdditionalMetadata ORDER BY id_global"
    )
    .query()
    .fetch_all(&pool)
    .await?
    .iter()
    .map(|r| (r.get::<String, _>("id_global"), r.get::<String, _>("h")))
    .collect();

    assert!(
        want.iter().all(|(_, h)| h.len() / 2 > 4057),
        "the fixture's packets must exceed the 4057-byte corruption \
         threshold or this test proves nothing (largest: {} bytes)",
        want.iter().map(|(_, h)| h.len() / 2).max().unwrap_or(0)
    );
    assert_eq!(
        want.len(),
        got.len(),
        "same number of rows on both sides before comparing bytes"
    );
    for ((iw, hw), (ig, hg)) in want.iter().zip(got.iter()) {
        assert_eq!(iw, ig);
        assert_eq!(
            hw, hg,
            "photo {iw}'s XMP packet does not match the source byte for byte"
        );
    }
    pool.close().await;
    Ok(())
}

// 2. Deduplication — the whole premise

#[tokio::test]
async fn unchanged_source_produces_no_commit() -> Result<()> {
    let f = Fixture::new();
    let (_, first) = f.ingest().await?;
    assert!(first.is_some());

    let pool = f.mirror_pool().await?;
    let before = commit_count(&pool).await;
    pool.close().await;

    // Second run rewrites every row of every table from an unchanged
    // catalog. Every row hashes to the chunk already at HEAD, so the
    // working tree comes back clean and there is nothing to commit.
    let (stats, second) = f.ingest().await?;
    assert!(stats.rows > 0, "the run really did rewrite every row");
    assert_eq!(stats.stale_tables_dropped, 0);
    // Every run drops and recreates every table, so this covers not
    // only "no row changed" but "no *schema* changed either". A
    // `CREATE TABLE` that differed in any way from the one at HEAD — a
    // stray NOT NULL, a type that didn't round-trip — would dirty the
    // tree and force a commit here.
    assert_eq!(
        second, None,
        "an unchanged catalog must not produce a commit — that is the deduplication"
    );

    let pool = f.mirror_pool().await?;
    assert_eq!(commit_count(&pool).await, before, "dolt_log did not grow");
    pool.close().await;
    Ok(())
}

// 3. Insert / update / delete

#[tokio::test]
async fn insert_update_and_delete_are_reflected_in_the_mirror() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;

    f.edit_catalog(&[
        // INSERT: a new photo.
        "INSERT INTO Adobe_images (id_local, id_global, captureTime, fileFormat, fileWidth, \
         fileHeight, rating, rootFile) VALUES \
         (105, 'IMAGE-0105-CRUSHER', '2364-03-15T11:00:00-07:00', 'RAW', 6000, 4000, 2, 11)",
        // UPDATE: re-rate an existing one.
        "UPDATE Adobe_images SET rating = 1 WHERE id_global = 'IMAGE-0102-DATA'",
        // DELETE: remove one.
        "DELETE FROM Adobe_images WHERE id_global = 'IMAGE-0103-TROI'",
    ])
    .await?;

    let (_, commit) = f.ingest().await?;
    let commit = commit.expect("an edited catalog must produce a commit");

    let pool = f.mirror_pool().await?;

    // Row-level state.
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_images").await,
        4,
        "4 originals + 1 inserted - 1 deleted"
    );
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM Adobe_images WHERE id_global = 'IMAGE-0105-CRUSHER'"
        )
        .await,
        1,
        "the inserted row is present"
    );
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT rating FROM Adobe_images WHERE id_global = 'IMAGE-0102-DATA'"
        )
        .await,
        1,
        "the update landed"
    );
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM Adobe_images WHERE id_global = 'IMAGE-0103-TROI'"
        )
        .await,
        0,
        "the deleted row is gone"
    );

    // …and dolt classified each edit correctly, which is what makes the
    // backup inspectable rather than merely correct.
    assert_eq!(
        diff_types(&pool, "Adobe_images", &commit).await,
        vec!["added", "modified", "removed"],
        "exactly one of each, and nothing else touched"
    );

    // Untouched tables contribute nothing to this commit.
    assert!(
        diff_types(&pool, "AgLibraryKeyword", &commit)
            .await
            .is_empty(),
        "a table the catalog didn't touch must not appear in the commit's diff"
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn edits_to_a_keyless_table_are_reflected() -> Result<()> {
    // `AgOzSpaceIds` has no primary key and no unique index. doltlite
    // still versions it, by hidden rowid — so by position, not content.
    let f = Fixture::new();
    f.ingest().await?;
    f.edit_catalog(&[
        "INSERT INTO AgOzSpaceIds (ozCatalogId, ozSpaceId, isPublic) \
         VALUES ('catalog-ncc-1701-d', 'space-gamma', 1)",
        "DELETE FROM AgOzSpaceIds WHERE ozSpaceId = 'space-beta'",
    ])
    .await?;

    let (_, commit) = f.ingest().await?;
    let commit = commit.expect("keyless edits must still commit");
    let pool = f.mirror_pool().await?;
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM AgOzSpaceIds").await,
        2
    );
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM AgOzSpaceIds WHERE ozSpaceId = 'space-gamma'"
        )
        .await,
        1
    );
    assert!(
        !diff_types(&pool, "AgOzSpaceIds", &commit).await.is_empty(),
        "the keyless table must appear in the commit's diff"
    );
    pool.close().await;
    Ok(())
}

// 4. History

#[tokio::test]
async fn history_is_preserved_across_runs() -> Result<()> {
    let f = Fixture::new();
    let (_, c1) = f.ingest().await?;
    let c1 = c1.expect("first commit");

    f.edit_catalog(&[
        "UPDATE Adobe_images SET rating = 1 WHERE id_global = 'IMAGE-0102-DATA'",
        "DELETE FROM Adobe_images WHERE id_global = 'IMAGE-0103-TROI'",
    ])
    .await?;
    let (_, c2) = f.ingest().await?;
    let c2 = c2.expect("second commit");
    assert_ne!(c1, c2);

    f.edit_catalog(&["UPDATE Adobe_images SET rating = 0 WHERE id_global = 'IMAGE-0102-DATA'"])
        .await?;
    let (_, c3) = f.ingest().await?;
    let c3 = c3.expect("third commit");

    let pool = f.mirror_pool().await?;

    // Three ingests that changed something ⇒ three commits on top of
    // whatever the store's own initialisation left behind.
    for c in [&c1, &c2, &c3] {
        assert_eq!(
            scalar_i64(
                &pool,
                &format!("SELECT COUNT(*) FROM dolt_log WHERE commit_hash = '{c}'")
            )
            .await,
            1,
            "commit {c} is in the log"
        );
    }

    // The edited row's every prior value is still readable.
    let ratings = test_sql!(
        "SELECT rating FROM dolt_history_Adobe_images \
         WHERE id_global = 'IMAGE-0102-DATA' ORDER BY rating"
    )
    .query()
    .fetch_all(&pool)
    .await?;
    let ratings: Vec<i64> = ratings.iter().map(|r| r.get::<i64, _>("rating")).collect();
    assert_eq!(
        ratings,
        vec![0, 1, 4],
        "history holds the original 4, the edit to 1, and the edit to 0 — \
         HEAD alone would only show 0"
    );

    // The deleted row is gone from HEAD but not from history.
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM Adobe_images WHERE id_global = 'IMAGE-0103-TROI'"
        )
        .await,
        0
    );
    assert!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM dolt_history_Adobe_images WHERE id_global = 'IMAGE-0103-TROI'"
        )
        .await
            > 0,
        "the deleted photo's row is still recoverable from history — the point of the backup"
    );
    pool.close().await;
    Ok(())
}

// 5. Key stability

#[tokio::test]
async fn stable_key_is_used_where_available_and_declared_key_elsewhere() -> Result<()> {
    let f = Fixture::new();
    let stats = f.ingest().await?.0;
    assert_eq!(
        stats.tables_restably_keyed, 6,
        "the six tables with id_global"
    );

    let pool = f.mirror_pool().await?;
    // Has `id_global UNIQUE NOT NULL` → keyed on it.
    assert_eq!(mirror_pk(&pool, "Adobe_images").await, vec!["id_global"]);
    // Has only `id_local INTEGER PRIMARY KEY` → keyed on that.
    assert_eq!(
        mirror_pk(&pool, "AgLibraryKeywordImage").await,
        vec!["id_local"]
    );
    // Has neither → keyless.
    assert!(mirror_pk(&pool, "AgOzSpaceIds").await.is_empty());
    pool.close().await;
    Ok(())
}

async fn mirror_key(pool: &SqlitePool, table: &str) -> Vec<String> {
    test_sql!("SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk")
        .query_scalar()
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("pragma_table_info({table}): {e}"))
}

/// Guards why a sole UNIQUE index becomes the key: keyed on it, a table
/// with no `PRIMARY KEY` diffs by key, so deleting its first row is one
/// removed row rather than every later row read as modified.
#[tokio::test]
async fn a_table_with_no_declared_key_keys_on_its_only_unique_index() -> Result<()> {
    let f = Fixture::new();
    f.edit_catalog(&[
        "CREATE TABLE Synced (image INTEGER, payloadKey TEXT, payload TEXT)",
        "CREATE UNIQUE INDEX index_Synced_primaryKey ON Synced(image, payloadKey)",
        // Partial: it constrains some rows only, so it is not a second
        // UNIQUE index competing with the first.
        "CREATE UNIQUE INDEX partial_only ON Synced(image) WHERE payloadKey = 'a'",
        "INSERT INTO Synced VALUES (1,'a','x'),(2,'a','y'),(3,'b','z')",
    ])
    .await?;
    f.ingest().await?;
    f.edit_catalog(&["DELETE FROM Synced WHERE image = 1"])
        .await?;
    let (_, commit) = f.ingest().await?;

    let pool = f.mirror_pool().await?;
    assert_eq!(mirror_key(&pool, "Synced").await, ["image", "payloadKey"]);
    let commit = commit.expect("the delete is a change");
    assert_eq!(diff_types(&pool, "Synced", &commit).await, ["removed"]);
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_unique_index_with_nulls_or_a_rival_leaves_the_table_keyless() -> Result<()> {
    let f = Fixture::new();
    f.edit_catalog(&[
        "CREATE TABLE Holey (a INTEGER, b TEXT)",
        "CREATE UNIQUE INDEX holey_key ON Holey(a, b)",
        "INSERT INTO Holey VALUES (1,'x'),(2,NULL)",
        "CREATE TABLE Rivals (a INTEGER, b TEXT)",
        "CREATE UNIQUE INDEX by_a ON Rivals(a)",
        "CREATE UNIQUE INDEX by_b ON Rivals(b)",
        "INSERT INTO Rivals VALUES (1,'x')",
    ])
    .await?;
    f.ingest().await?;

    let pool = f.mirror_pool().await?;
    assert!(
        mirror_key(&pool, "Holey").await.is_empty(),
        "a key holds no NULLs"
    );
    assert!(
        mirror_key(&pool, "Rivals").await.is_empty(),
        "neither index is more the key than the other"
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_run_reports_the_source_and_snapshot_sizes() -> Result<()> {
    let f = Fixture::new();
    // Free pages are in the source file but not in a `VACUUM INTO` copy,
    // so the two sizes differ.
    f.edit_catalog(&[
        "CREATE TABLE Bloat (x TEXT)",
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000) \
         INSERT INTO Bloat SELECT hex(randomblob(500)) FROM n",
        "DROP TABLE Bloat",
    ])
    .await?;
    let original = std::fs::metadata(&f.catalog)?.len();
    let (stats, _) = f.ingest().await?;
    assert_eq!(stats.source_bytes, original);
    assert!(
        stats.snapshot_bytes < original,
        "{} vs {original}",
        stats.snapshot_bytes
    );
    assert!(stats
        .summary()
        .contains(&format!("snapshot_bytes={}", stats.snapshot_bytes)));
    Ok(())
}

#[tokio::test]
async fn id_local_renumbering_is_a_modification_not_a_churn() -> Result<()> {
    // The scenario the `stable_key_columns` knob exists for: Lightroom
    // renumbers `id_local` (a rowid alias) on a catalog upgrade or
    // optimize, without any photo actually changing.
    let f = Fixture::new();
    f.ingest().await?;

    f.edit_catalog(&[
        "UPDATE Adobe_images SET id_local = id_local + 500",
        "UPDATE Adobe_AdditionalMetadata SET id_local = id_local + 500",
    ])
    .await?;
    let (_, commit) = f.ingest().await?;
    let commit = commit.expect("a renumbering does change stored bytes");

    let pool = f.mirror_pool().await?;
    let types = diff_types(&pool, "Adobe_images", &commit).await;
    assert_eq!(
        types,
        vec!["modified"; 4],
        "keyed on id_global, a renumbering is 4 one-column modifications; \
         keyed on id_local it would be 4 removals plus 4 additions"
    );
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_images").await,
        4
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn declared_keys_mode_keys_on_id_local() -> Result<()> {
    let f = Fixture::new();
    let mut opts = f.options();
    opts.stable_key_columns.clear();
    let stats = f.ingest_with(opts).await?.0;
    assert_eq!(stats.tables_restably_keyed, 0);

    let pool = f.mirror_pool().await?;
    assert_eq!(mirror_pk(&pool, "Adobe_images").await, vec!["id_local"]);
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_non_integer_primary_key_mirrors_as_the_key() -> Result<()> {
    // `MigrationSchemaVersion(version TEXT PRIMARY KEY)` — a key that is
    // not a rowid alias, so SQLite calls it nullable and dolt does not.
    let f = Fixture::new();
    f.ingest().await?;
    let pool = f.mirror_pool().await?;
    assert_eq!(
        mirror_pk(&pool, "MigrationSchemaVersion").await,
        vec!["version"]
    );
    assert_eq!(
        mirror_pk(&pool, "AgLibraryImageChangeCounter").await,
        vec!["image"]
    );
    assert_eq!(
        opt_string(&pool, "SELECT version FROM MigrationSchemaVersion").await,
        Some("11.0".to_string())
    );
    pool.close().await;
    Ok(())
}

// 6. Filters

#[tokio::test]
async fn skip_xmp_removes_the_column_rather_than_blanking_it() -> Result<()> {
    let f = Fixture::new();
    let mut opts = f.options();
    opts.exclude_columns = XMP_COLUMN_PATTERNS.iter().map(|s| s.to_string()).collect();
    let (stats, _) = f.ingest_with(opts).await?;

    // Adobe_AdditionalMetadata.xmp + AgMetadataSearchIndex's two indexes.
    assert_eq!(stats.columns_dropped, 3);

    let pool = f.mirror_pool().await?;
    let cols = mirror_columns(&pool, "Adobe_AdditionalMetadata").await;
    assert!(
        !cols.contains(&"xmp".to_string()),
        "xmp is absent, not empty"
    );
    assert!(
        cols.contains(&"internalXmpDigest".to_string()),
        "its neighbours survive"
    );
    // Rows are still there — only the one column went.
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_AdditionalMetadata").await,
        4
    );
    let search = mirror_columns(&pool, "AgMetadataSearchIndex").await;
    assert!(!search.contains(&"searchIndex".to_string()));
    assert!(!search.contains(&"exifSearchIndex".to_string()));
    assert!(search.contains(&"image".to_string()));
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn table_filters_select_what_is_mirrored() -> Result<()> {
    let f = Fixture::new();
    let mut opts = f.options();
    opts.include_tables = vec!["Ag*".to_string()];
    opts.exclude_tables = vec!["*Oz*".to_string()];
    let (stats, _) = f.ingest_with(opts).await?;
    let ag_not_oz: Vec<&str> = CATALOG_TABLES
        .iter()
        .copied()
        .filter(|t| t.starts_with("Ag") && !t.contains("Oz"))
        .collect();
    assert_eq!(
        stats.tables,
        ag_not_oz.len(),
        "the Ag* tables that aren't Oz"
    );

    let pool = f.mirror_pool().await?;
    let mut names: Vec<String> = test_sql!(
        // `sqlite_%` is SQLite's internal `sqlite_sequence`, which the
        // AUTOINCREMENT in the store's bookkeeping brings along; the
        // store's own tables (`doltlite_raw::SHARED_TABLES`) are
        // filtered below. Neither is mirrored content.
        "SELECT name FROM sqlite_master WHERE type = 'table' \
         AND name NOT LIKE 'sqlite_%' ORDER BY name"
    )
    .query()
    .fetch_all(&pool)
    .await?
    .iter()
    .map(|r| r.get::<String, _>("name"))
    .filter(|n| !datalib_etl::doltlite_raw::SHARED_TABLES.contains(&n.as_str()))
    .collect();
    names.sort();
    assert_eq!(names, ag_not_oz);
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_table_dropped_from_the_selection_is_dropped_from_the_mirror() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    let mut opts = f.options();
    opts.exclude_tables = vec!["AgOzSpaceIds".to_string()];
    let (stats, _) = f.ingest_with(opts).await?;
    assert_eq!(stats.stale_tables_dropped, 1);

    let pool = f.mirror_pool().await?;
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'AgOzSpaceIds'"
        )
        .await,
        0,
        "HEAD reflects the catalog as it is now"
    );
    pool.close().await;
    Ok(())
}

// 7. Schema evolution

#[tokio::test]
async fn source_gaining_a_column_is_mirrored_with_history_intact() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    f.edit_catalog(&[
        "ALTER TABLE Adobe_images ADD COLUMN aiEditStatus",
        "UPDATE Adobe_images SET aiEditStatus = 'clean' WHERE id_global = 'IMAGE-0101-PICARD'",
    ])
    .await?;

    let (_, commit) = f.ingest().await?;
    assert!(commit.is_some());

    let pool = f.mirror_pool().await?;
    assert!(mirror_columns(&pool, "Adobe_images")
        .await
        .contains(&"aiEditStatus".to_string()));
    assert_eq!(
        opt_string(
            &pool,
            "SELECT aiEditStatus FROM Adobe_images WHERE id_global = 'IMAGE-0101-PICARD'"
        )
        .await
        .as_deref(),
        Some("clean")
    );
    // The table was dropped and rebuilt to gain the column, and the
    // rows' earlier versions are still in history regardless.
    assert!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM dolt_history_Adobe_images WHERE id_global = 'IMAGE-0101-PICARD'"
        )
        .await
            >= 2
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn source_dropping_a_column_is_mirrored() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    // (`parentId` rather than one of the indexed columns: SQLite itself
    // refuses to drop a column an index still references, so that
    // variant would fail in the fixture rather than in the mirror.)
    f.edit_catalog(&["ALTER TABLE AgLibraryFolder DROP COLUMN parentId"])
        .await?;

    let (_, commit) = f.ingest().await?;
    assert!(commit.is_some());

    let pool = f.mirror_pool().await?;
    let cols = mirror_columns(&pool, "AgLibraryFolder").await;
    assert!(!cols.contains(&"parentId".to_string()));
    assert!(cols.contains(&"pathFromRoot".to_string()));
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM AgLibraryFolder").await,
        3,
        "the rows are re-copied under the new shape"
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_table_the_source_dropped_is_dropped_from_the_mirror() -> Result<()> {
    // The counterpart to discovery, and the case the rebuild loop alone
    // does NOT cover: that loop only visits tables the source still has,
    // so a table the catalog dropped would otherwise sit frozen at HEAD
    // forever. `drop_stale_tables` is the separate pass that catches it.
    let f = Fixture::new();
    let (before, _) = f.ingest().await?;
    let first = f.ingest().await?;
    assert_eq!(first.1, None, "sanity: the second ingest is a no-op");

    f.edit_catalog(&["DROP TABLE AgOzSpaceIds"]).await?;

    let (after, commit) = f.ingest().await?;
    assert_eq!(after.tables, before.tables - 1);
    assert_eq!(
        after.stale_tables_dropped, 1,
        "the table the catalog dropped must be dropped from the mirror too"
    );
    assert!(commit.is_some());

    let pool = f.mirror_pool().await?;
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'AgOzSpaceIds'"
        )
        .await,
        0,
        "HEAD reflects the catalog as it is now"
    );
    // Every other table is untouched — dropping one must not disturb the rest.
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_images").await,
        4
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_table_the_source_gained_is_discovered_and_mirrored() -> Result<()> {
    // The other half of "handles evolving schemas": a Lightroom upgrade
    // adds tables as well as columns. Discovery is per-run and
    // unconditional, so a new table needs no configuration — it simply
    // shows up.
    let f = Fixture::new();
    let (before, _) = f.ingest().await?;

    f.edit_catalog(&[
        "CREATE TABLE AgLibraryImageCullingScore (\
             id_local INTEGER PRIMARY KEY, \
             image INTEGER NOT NULL DEFAULT 0, \
             score DEFAULT 0)",
        "INSERT INTO AgLibraryImageCullingScore (id_local, image, score) \
         VALUES (401, 101, 0.87), (402, 102, 0.42)",
    ])
    .await?;

    let (after, commit) = f.ingest().await?;
    assert_eq!(after.tables, before.tables + 1);
    assert_eq!(after.stale_tables_dropped, 0);
    assert!(commit.is_some());

    let pool = f.mirror_pool().await?;
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM AgLibraryImageCullingScore").await,
        2
    );
    assert_eq!(
        mirror_pk(&pool, "AgLibraryImageCullingScore").await,
        vec!["id_local"],
        "no id_global, so it keeps its declared key"
    );
    // The pre-existing tables kept their history across the discovery.
    assert!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM dolt_history_Adobe_images").await >= 4,
        "the four photos are still in history"
    );
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn a_dropped_columns_values_survive_at_their_commit() -> Result<()> {
    // When the source drops a column, HEAD stops having it, and
    // `dolt_history_` / `dolt_diff_` project rows through HEAD's schema
    // — so the column is absent from *those* views too. It is NOT gone:
    // branching at an earlier commit restores the old schema and the old
    // values.
    let f = Fixture::new();
    let (_, before) = f.ingest().await?;
    let before = before.expect("first commit");

    f.edit_catalog(&["ALTER TABLE AgLibraryFolder DROP COLUMN parentId"])
        .await?;
    f.ingest().await?;

    let pool = f.mirror_pool().await?;
    // Gone from HEAD, as it should be — HEAD mirrors the catalog as it is.
    assert!(!mirror_columns(&pool, "AgLibraryFolder")
        .await
        .contains(&"parentId".to_string()));

    // …and recoverable by branching at the earlier commit. Both
    // statements must run on one connection: doltlite's active branch is
    // per-connection.
    let mut conn = pool.acquire().await?;
    test_sql!("SELECT dolt_branch(?, ?)")
        .query()
        .bind("before_drop")
        .bind(&before)
        .execute(&mut *conn)
        .await?;
    test_sql!("SELECT dolt_checkout(?)")
        .query()
        .bind("before_drop")
        .execute(&mut *conn)
        .await?;
    let recovered: i64 = test_sql!(
        "SELECT parentId FROM AgLibraryFolder WHERE id_global = 'FOLDER-0002-TENFORWARD'"
    )
    .query()
    .fetch_one(&mut *conn)
    .await
    .expect("the dropped column reads back on the pre-drop branch")
    .get(0);
    assert_eq!(recovered, 1, "the value the catalog held before the drop");

    // Leave the connection on `main` so the pool isn't handed back
    // pointing at the recovery branch.
    test_sql!("SELECT dolt_checkout(?)")
        .query()
        .bind("main")
        .execute(&mut *conn)
        .await?;
    drop(conn);
    pool.close().await;
    Ok(())
}

// 8. Snapshot

#[tokio::test]
async fn snapshot_yields_the_same_mirror_as_reading_in_place() -> Result<()> {
    let a = Fixture::new();
    let (with_snapshot, _) = a.ingest().await?;

    let b = Fixture::new();
    let mut opts = b.options();
    opts.snapshot = false;
    let (in_place, _) = b.ingest_with(opts).await?;

    assert_eq!(with_snapshot.tables, in_place.tables);
    assert_eq!(with_snapshot.rows, in_place.rows);
    assert_eq!(with_snapshot.snapshot_by, Some(SnapshotBy::VacuumInto));
    assert_eq!(in_place.snapshot_by, None);
    assert_eq!(
        with_snapshot.slowest_tables.len(),
        3.min(with_snapshot.tables)
    );
    Ok(())
}

#[tokio::test]
async fn snapshot_is_a_separate_readable_copy() -> Result<()> {
    let f = Fixture::new();
    let snap = mirror::snapshot(&f.catalog).await?;
    assert!(snap.is_copy());
    assert_ne!(snap.path(), f.catalog.as_path());
    let pool = mirror::open_sqlite(snap.path(), false).await?;
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_images").await,
        4
    );
    pool.close().await;

    let path: PathBuf = snap.path().to_path_buf();
    drop(snap);
    assert!(
        !Path::new(&path).exists(),
        "the snapshot cleans up after itself"
    );
    Ok(())
}

// Hostile catalogs

/// SQLite lets a column's declared *type* be a quoted name holding
/// anything, and `PRAGMA table_xinfo` reports it back with the quotes
/// gone — so the type text can carry SQL that would close the mirror's
/// `CREATE TABLE` early. The mirror quotes it, exactly as it quotes the
/// column name, so the statement stays one statement and the odd type is
/// mirrored as the odd type it is.
#[tokio::test]
async fn a_column_type_carrying_sql_is_quoted_not_executed() -> Result<()> {
    let f = Fixture::new();
    f.edit_catalog(&[concat!(
        "CREATE TABLE AgEvil (id_local INTEGER PRIMARY KEY, ",
        r#"a "INTEGER); DROP TABLE Adobe_images; --")"#
    )])
    .await?;

    f.ingest().await?;

    let pool = f.mirror_pool().await?;
    // The table the injected statement named still has its rows.
    assert!(scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_images").await > 0);
    // And the hostile type round-tripped as data rather than as SQL.
    assert_eq!(
        opt_string(
            &pool,
            "SELECT type FROM pragma_table_info('AgEvil') WHERE name = 'a'"
        )
        .await
        .as_deref(),
        Some("INTEGER); DROP TABLE Adobe_images; --")
    );
    assert_eq!(mirror_pk(&pool, "AgEvil").await, vec!["id_local"]);
    pool.close().await;
    Ok(())
}

/// Column DEFAULTs are not mirrored — literal or expression. The rows
/// still land, which is the whole point: a DEFAULT only applies to a row
/// inserted without a value for the column, and the mirror inserts a
/// value for every column of every row.
#[tokio::test]
async fn column_defaults_are_not_mirrored_and_the_rows_still_land() -> Result<()> {
    let f = Fixture::new();
    f.edit_catalog(&[
        "CREATE TABLE AgLibraryImportTime (\
             id_local INTEGER PRIMARY KEY, \
             imported TEXT DEFAULT (datetime('now')), \
             note TEXT DEFAULT 'unset')",
        "INSERT INTO AgLibraryImportTime (id_local, imported, note) \
         VALUES (901, '2387-06-11T09:00:00-07:00', 'first contact')",
    ])
    .await?;

    f.ingest().await?;

    let pool = f.mirror_pool().await?;
    assert_eq!(
        opt_string(
            &pool,
            "SELECT imported FROM AgLibraryImportTime WHERE id_local = 901"
        )
        .await
        .as_deref(),
        Some("2387-06-11T09:00:00-07:00"),
        "the copied value is what matters, not the default"
    );
    let ddl = opt_string(
        &pool,
        "SELECT sql FROM sqlite_master WHERE name = 'AgLibraryImportTime'",
    )
    .await
    .expect("mirror DDL");
    assert!(
        !ddl.contains("DEFAULT"),
        "neither the expression default nor the literal one is carried: {ddl}"
    );
    pool.close().await;
    Ok(())
}

// Nothing to mirror

/// The tables a mirror holds of its source, sorted: not the store's own.
async fn mirrored_tables(pool: &SqlitePool) -> Result<Vec<String>> {
    let names: Vec<String> =
        test_sql!("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .query_scalar()
            .fetch_all(pool)
            .await?;
    Ok(names
        .into_iter()
        .filter(|n| {
            !dr::SHARED_TABLES.contains(&n.as_str())
                && !n.starts_with("dolt")
                && !n.starts_with("sqlite_")
        })
        .collect())
}

/// What a run against `f.catalog` leaves of the mirror, and whether the
/// run failed; nothing is committed.
async fn mirror_after_run(f: &Fixture) -> Result<(Vec<String>, bool)> {
    let pool = mirror::open_mirror(&f.mirror).await?;
    let ran = mirror::run(&pool, &f.options(), &Progress::noop()).await;
    let tables = mirrored_tables(&pool).await?;
    pool.close().await;
    Ok((tables, ran.is_err()))
}

/// A 0-byte file opens as an empty database, so the run dropped every
/// mirrored table and refilled none: a source truncated, or replaced by
/// a placeholder, emptied the mirror.
#[tokio::test]
async fn a_zero_byte_source_drops_nothing() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    std::fs::write(&f.catalog, b"")?;
    let (tables, failed) = mirror_after_run(&f).await?;
    assert_eq!(tables, CATALOG_TABLES, "the mirror still holds the catalog");
    assert!(failed, "a source with nothing in it fails the run");
    Ok(())
}

/// A database with no tables left in it is the same nothing.
#[tokio::test]
async fn a_source_with_no_tables_drops_nothing() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    let drops: Vec<String> = CATALOG_TABLES
        .iter()
        .map(|t| format!("DROP TABLE \"{t}\""))
        .collect();
    f.edit_catalog(&drops.iter().map(String::as_str).collect::<Vec<_>>())
        .await?;
    let (tables, failed) = mirror_after_run(&f).await?;
    assert_eq!(tables, CATALOG_TABLES, "the mirror still holds the catalog");
    assert!(failed, "a source with nothing in it fails the run");
    Ok(())
}

/// A run inside a download's problem collector does not fail on a source
/// that is nothing: it leaves the mirror alone and says so.
#[tokio::test]
async fn nothing_to_mirror_is_a_problem_inside_a_collector() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    std::fs::write(&f.catalog, b"")?;
    let pool = mirror::open_mirror(&f.mirror).await?;
    let stop = datalib_etl::stop::StopFlag::new();
    let ran = datalib_etl::run_problems::collecting(
        &pool,
        &stop,
        &datalib_time::IsoOffsetTimestamp::now_local(),
        |found| {
            let (pool, opts) = (pool.clone(), f.options());
            async move { mirror::run_or_report(&pool, &opts, &Progress::noop(), &found).await }
        },
    )
    .await?;
    assert!(ran.is_none());
    assert_eq!(mirrored_tables(&pool).await?, CATALOG_TABLES);
    let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems")
        .query_scalar()
        .fetch_all(&pool)
        .await?;
    assert_eq!(keys, ["phase:source"]);
    pool.close().await;
    Ok(())
}

/// A source table named like the store's own `problems` failed the step
/// with nothing in the problems table, for every source but the two that
/// caught every error themselves. The same source without it mirrors
/// and says nothing.
#[tokio::test]
async fn a_colliding_table_is_a_problem_inside_a_collector() -> Result<()> {
    let f = Fixture::new();
    f.ingest().await?;
    let pool = mirror::open_mirror(&f.mirror).await?;
    let stop = datalib_etl::stop::StopFlag::new();
    let ran = datalib_etl::run_problems::collecting(
        &pool,
        &stop,
        &datalib_time::IsoOffsetTimestamp::now_local(),
        |found| {
            let (pool, opts) = (pool.clone(), f.options());
            async move { mirror::run_or_report(&pool, &opts, &Progress::noop(), &found).await }
        },
    )
    .await?;
    assert!(ran.is_some(), "a clean source mirrors");
    let clean: i64 = test_sql!("SELECT COUNT(*) FROM problems")
        .query_scalar()
        .fetch_one(&pool)
        .await?;
    assert_eq!(clean, 0);
    pool.close().await;

    f.edit_catalog(&["CREATE TABLE Problems (id INTEGER PRIMARY KEY, what TEXT)"])
        .await?;
    let pool = mirror::open_mirror(&f.mirror).await?;
    let stop = datalib_etl::stop::StopFlag::new();
    let ran = datalib_etl::run_problems::collecting(
        &pool,
        &stop,
        &datalib_time::IsoOffsetTimestamp::now_local(),
        |found| {
            let (pool, opts) = (pool.clone(), f.options());
            async move { mirror::run_or_report(&pool, &opts, &Progress::noop(), &found).await }
        },
    )
    .await?;
    assert!(ran.is_none());
    assert_eq!(mirrored_tables(&pool).await?, CATALOG_TABLES);
    let rows: Vec<(String, String)> = test_sql!("SELECT scope_key, sample FROM problems")
        .query_as()
        .fetch_all(&pool)
        .await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "phase:source");
    assert!(rows[0].1.contains("\"Problems\""), "{}", rows[0].1);
    pool.close().await;
    Ok(())
}

// Append-only

fn append_options(f: &Fixture) -> MirrorOptions {
    MirrorOptions {
        append_only: true,
        ..f.options()
    }
}

/// A source that evicts: what it deleted stays, what it edited is
/// replaced, what it added lands, and a table it dropped stays. An
/// unchanged source after that commits nothing.
#[tokio::test]
async fn append_only_keeps_what_the_source_dropped() -> Result<()> {
    let f = Fixture::new();
    f.ingest_with(append_options(&f)).await?;
    f.edit_catalog(&[
        "INSERT INTO Adobe_images (id_local, id_global, captureTime, fileFormat, fileWidth, \
         fileHeight, rating, rootFile) VALUES \
         (105, 'IMAGE-0105-CRUSHER', '2364-03-15T11:00:00-07:00', 'RAW', 6000, 4000, 2, 11)",
        "UPDATE Adobe_images SET rating = 1 WHERE id_global = 'IMAGE-0102-DATA'",
        "DELETE FROM Adobe_images WHERE id_global = 'IMAGE-0103-TROI'",
        "INSERT INTO AgOzSpaceIds (ozCatalogId, ozSpaceId, isPublic) \
         VALUES ('catalog-ncc-1701-d', 'space-gamma', 1)",
        "DELETE FROM AgOzSpaceIds WHERE ozSpaceId = 'space-beta'",
        "DROP TABLE AgLibraryImageChangeCounter",
    ])
    .await?;
    let (stats, commit) = f.ingest_with(append_options(&f)).await?;
    let commit = commit.expect("an edited source commits");
    assert_eq!(stats.stale_tables_dropped, 0);

    let pool = f.mirror_pool().await?;
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM Adobe_images").await,
        5,
        "4 originals + 1 inserted, the deleted one kept"
    );
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT rating FROM Adobe_images WHERE id_global = 'IMAGE-0102-DATA'"
        )
        .await,
        1
    );
    assert_eq!(
        diff_types(&pool, "Adobe_images", &commit).await,
        vec!["added", "modified"],
        "nothing removed"
    );
    assert_eq!(
        scalar_i64(&pool, "SELECT COUNT(*) FROM AgOzSpaceIds").await,
        3,
        "a keyless table keeps its rows and gains the new one"
    );
    assert_eq!(mirrored_tables(&pool).await?, CATALOG_TABLES);
    pool.close().await;

    let (_, again) = f.ingest_with(append_options(&f)).await?;
    assert_eq!(again, None, "an unchanged source commits nothing");
    Ok(())
}

/// A column the source gained is added, nullable, so the rows it no
/// longer has keep their place.
#[tokio::test]
async fn append_only_adds_a_column_the_source_gained() -> Result<()> {
    let f = Fixture::new();
    f.ingest_with(append_options(&f)).await?;
    f.edit_catalog(&[
        "ALTER TABLE Adobe_images ADD COLUMN cullScore INTEGER NOT NULL DEFAULT 0",
        "UPDATE Adobe_images SET cullScore = 1 WHERE id_global = 'IMAGE-0101-PICARD'",
        "DELETE FROM Adobe_images WHERE id_global = 'IMAGE-0104-WORF'",
    ])
    .await?;
    f.ingest_with(append_options(&f)).await?;
    let pool = f.mirror_pool().await?;
    assert!(mirror_columns(&pool, "Adobe_images")
        .await
        .contains(&"cullScore".to_string()));
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT cullScore FROM Adobe_images WHERE id_global = 'IMAGE-0101-PICARD'"
        )
        .await,
        1
    );
    assert_eq!(
        scalar_i64(
            &pool,
            "SELECT COUNT(*) FROM Adobe_images WHERE id_global = 'IMAGE-0104-WORF' \
             AND cullScore IS NULL"
        )
        .await,
        1
    );
    pool.close().await;
    Ok(())
}

/// The rows an append-only mirror kept are keyed by the key it chose
/// first; a run that would key a table otherwise fails before it writes.
#[tokio::test]
async fn append_only_refuses_to_re_key_a_table() -> Result<()> {
    let f = Fixture::new();
    f.ingest_with(append_options(&f)).await?;
    let rekeyed = MirrorOptions {
        stable_key_columns: Vec::new(),
        ..append_options(&f)
    };
    let err = f.ingest_with(rekeyed).await.unwrap_err();
    assert!(format!("{err:#}").contains("re-key"), "{err:#}");
    let pool = f.mirror_pool().await?;
    assert_eq!(mirror_pk(&pool, "Adobe_images").await, vec!["id_global"]);
    pool.close().await;
    Ok(())
}
