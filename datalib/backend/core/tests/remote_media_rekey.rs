//! A root whose remote media CAS is keyed by sha256, as every build from
//! #655 until the switch to blake3 left it, is carried forward when
//! `datalib-http` opens it.

use std::path::Path;

use app_schema::remote_media::allow;
use datalib_core::app_store::AppStore;
use datalib_core::layout;
use datalib_core::store::open_pool;
use datalib_sql::{test_sql, test_sql_id, Sql};
use datalib_store_meta::{Shape, StoreKind};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

/// The `remote_media` table as #655 made it.
const SHA256_MEDIA_DDL: &str = "CREATE TABLE IF NOT EXISTS remote_media (
    url TEXT NOT NULL,
    sha256 VARCHAR(64) NOT NULL,
    content_type VARCHAR(128) NOT NULL,
    byte_size BIGINT NOT NULL,
    fetched_at_utc VARCHAR(40) NOT NULL,
    tz_offset VARCHAR(8),
    PRIMARY KEY (url)
)";

const PIC: &[u8] = b"\x89PNG\r\n\x1a\nthe enterprise";
const LOST: &[u8] = b"\x89PNG\r\n\x1a\nnever kept";
const DAMAGED: &[u8] = b"\x89PNG\r\n\x1a\nas fetched";
const ORPHAN: &[u8] = b"\x89PNG\r\n\x1a\nno row names me";

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn blake3(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

async fn has_dolt(pool: &SqlitePool) -> bool {
    test_sql!("SELECT count(*) FROM pragma_function_list WHERE name = 'dolt_commit'")
        .query_scalar::<i64>()
        .fetch_one(pool)
        .await
        .unwrap()
        > 0
}

/// The store and its CAS as a sha256 build left them: four rows, and
/// beside them a file for `a` and `e` (the same bytes), none for `b`,
/// one for `c` whose bytes have changed since, and one no row names.
async fn sha256_root(root: &Path) {
    let pool = open_pool(&layout::remote_media_db(root)).await.unwrap();
    for ddl in [allow::DDL[0].1, SHA256_MEDIA_DDL] {
        Sql::dynamic(test_sql_id!(), ddl)
            .query()
            .execute(&pool)
            .await
            .unwrap();
    }
    datalib_store_meta::write(
        &pool,
        StoreKind::RemoteMedia,
        &Shape::of_tables(datalib_store_meta::schema_hash([
            allow::DDL[0].1,
            SHA256_MEDIA_DDL,
        ])),
    )
    .await
    .unwrap();
    for (name, bytes) in [("a", PIC), ("e", PIC), ("b", LOST), ("c", DAMAGED)] {
        test_sql!(
            "INSERT INTO remote_media \
             (url, sha256, content_type, byte_size, fetched_at_utc, tz_offset) \
             VALUES (?, ?, 'image/png', ?, '2026-10-01T00:00:00.000000Z', '+00:00')"
        )
        .query()
        .bind(format!("https://cdn.example/{name}.png"))
        .bind(sha256(bytes))
        .bind(bytes.len() as i64)
        .execute(&pool)
        .await
        .unwrap();
    }
    assert!(has_dolt(&pool).await, "this test links doltlite");
    test_sql!("SELECT dolt_commit('-Am', 'as a sha256 build left it')")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let cas = layout::remote_media_dir(root);
    std::fs::create_dir_all(&cas).unwrap();
    std::fs::write(cas.join(sha256(PIC)), PIC).unwrap();
    std::fs::write(cas.join(sha256(DAMAGED)), b"bytes changed on disk").unwrap();
    std::fs::write(cas.join(sha256(ORPHAN)), ORPHAN).unwrap();
}

async fn commits(pool: &SqlitePool) -> i64 {
    test_sql!("SELECT count(*) FROM dolt_log()")
        .query_scalar::<i64>()
        .fetch_one(pool)
        .await
        .unwrap()
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Every file is renamed to the blake3 of its bytes and every row says
/// so; the row whose file is gone, and the row whose file no longer
/// holds the bytes it was named for, are dropped, so the next view
/// fetches them again. The changed file is moved to `unmatched/`, and
/// the migration's commit names both rows and the file. A second open
/// changes nothing.
#[tokio::test]
async fn a_cas_keyed_by_sha256_is_rekeyed_by_blake3_on_open() {
    let td = tempfile::tempdir().unwrap();
    let root = td.path();
    sha256_root(root).await;

    let store = AppStore::open(root).await.unwrap();
    drop(store);

    let pool = open_pool(&layout::remote_media_db(root)).await.unwrap();
    let rows: Vec<(String, String)> =
        test_sql!("SELECT url, blake3 FROM remote_media ORDER BY url")
            .query_as()
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("https://cdn.example/a.png".to_string(), blake3(PIC)),
            ("https://cdn.example/e.png".to_string(), blake3(PIC)),
        ]
    );
    let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
    assert_eq!(meta.schema_version, 1);

    let cas = layout::remote_media_dir(root);
    let mut want = vec![blake3(PIC), blake3(ORPHAN), "unmatched".to_string()];
    want.sort();
    assert_eq!(names_in(&cas), want);
    assert_eq!(std::fs::read(cas.join(blake3(PIC))).unwrap(), PIC);
    assert_eq!(std::fs::read(cas.join(blake3(ORPHAN))).unwrap(), ORPHAN);
    assert_eq!(names_in(&cas.join("unmatched")), [sha256(DAMAGED)]);

    let messages: Vec<String> = test_sql!("SELECT message FROM dolt_log()")
        .query_scalar()
        .fetch_all(&pool)
        .await
        .unwrap();
    let rekey = messages
        .iter()
        .find(|m| m.contains("blake3"))
        .unwrap_or_else(|| panic!("no migration commit in {messages:?}"));
    for said in [
        "https://cdn.example/b.png",
        "https://cdn.example/c.png",
        &sha256(DAMAGED),
        &blake3(ORPHAN),
    ] {
        assert!(rekey.contains(said), "{said} not in {rekey:?}");
    }
    let before_reopen = commits(&pool).await;
    pool.close().await;

    drop(AppStore::open(root).await.unwrap());
    let pool = open_pool(&layout::remote_media_db(root)).await.unwrap();
    assert_eq!(
        commits(&pool).await,
        before_reopen,
        "a second open commits nothing"
    );
    pool.close().await;
    assert_eq!(names_in(&cas), want);
}
