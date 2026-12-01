//! Rung 1 of the raw store's ladder, on a store an earlier build wrote.

use datalib_etl_google_drive::ingest::schema_raw::image_part;
use datalib_etl_google_drive::ingest::RawDb;
use datalib_sql::test_sql;

/// An image part was named by its JSON pointer alone, which every file's
/// capture can name, so its key could resolve to another file's image.
/// Rung 1 names it by its file too, moving its row id, sidecar row and
/// problem rows; the native and export parts keep their names.
#[tokio::test(flavor = "multi_thread")]
async fn rung_1_names_each_image_part_by_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entities.doltlite_db");
    let pointer = "/inlineObjects/kix.enterprise/inlineObjectProperties/\
                   embeddedObject/imageProperties/contentUri";
    let old_id = format!("1Picard#12#image:{pointer}");
    let hash = "a".repeat(64);
    {
        let pool = datalib_etl::doltlite_raw::open(
            &path,
            &[
                "CREATE TABLE captures( id TEXT PRIMARY KEY, file_id TEXT NOT NULL, \
                 version TEXT NOT NULL, modified_time TEXT NULL, \
                 native_revision_id TEXT NULL, head_revision_id TEXT NULL)",
                "CREATE TABLE capture_parts( id TEXT PRIMARY KEY, capture_id TEXT NOT NULL, \
                 part TEXT NOT NULL, blake3 TEXT NULL, \
                 CHECK(blake3 IS NULL OR length(blake3) = 64))",
                &datalib_etl::doltlite_raw::bookkeeping_ddl_for("capture_parts"),
            ],
        )
        .await
        .unwrap();
        test_sql!(
            "INSERT INTO captures (id, file_id, version) VALUES ('1Picard#12', '1Picard', '12')"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        test_sql!(
            "INSERT INTO capture_parts VALUES (?1, '1Picard#12', ?2, ?3), \
             ('1Picard#12#native.json.gz', '1Picard#12', 'native.json.gz', ?3)"
        )
        .query()
        .bind(&old_id)
        .bind(format!("image:{pointer}"))
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
        test_sql!("INSERT INTO capture_parts_bookkeeping (id, attempt_count) VALUES (?, 3)")
            .query()
            .bind(&old_id)
            .execute(&pool)
            .await
            .unwrap();
        test_sql!(
            "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, reason, \
             scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) \
             VALUES ('p1', 'drive', 'ingest', 'warning', 'skipped', 'too_large', 'record', \
             ?, 'kix.enterprise', '2026', '2026')"
        )
        .query()
        .bind(format!("capture_parts:{old_id}"))
        .execute(&pool)
        .await
        .unwrap();
        datalib_etl::doltlite_raw::commit_run(&pool, "rung 0's rows")
            .await
            .unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&path).await.expect("rung 1 carries it");
    let strings = |sql: datalib_sql::Sql| {
        let pool = db.pool().clone();
        async move { sql.query_scalar::<String>().fetch_all(&pool).await.unwrap() }
    };
    let part = image_part("1Picard", pointer);
    let new_id = format!("1Picard#12#{part}");
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || part FROM capture_parts ORDER BY part"
        ))
        .await,
        [
            format!("{new_id}|{part}"),
            "1Picard#12#native.json.gz|native.json.gz".to_string()
        ]
    );
    assert_eq!(
        strings(test_sql!("SELECT id FROM capture_parts_bookkeeping")).await,
        std::slice::from_ref(&new_id)
    );
    assert_eq!(
        strings(test_sql!("SELECT scope_key FROM problems")).await,
        [format!("capture_parts:{new_id}")]
    );
    db.close().await;
}
