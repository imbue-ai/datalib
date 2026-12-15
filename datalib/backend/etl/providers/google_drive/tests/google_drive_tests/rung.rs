//! The raw store's ladder, on stores an earlier build wrote.

use datalib_etl_google_drive::ingest::schema_raw::{
    export_part, full_ddl, image_part, native_part, revision_export_part,
};
use datalib_etl_google_drive::ingest::RawDb;
use datalib_sql::test_sql;

/// An image part was named by its JSON pointer alone, which every file's
/// capture can name, so its key could resolve to another file's image.
/// Rung 1 names it by its file too, moving its row id, sidecar row and
/// problem rows.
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
                &datalib_etl::doltlite_raw::bookkeeping_ddl_for("captures"),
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
        test_sql!("UPDATE _datalib_meta SET value = '3' WHERE key = 'shared_schema_version'")
            .query()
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
            "SELECT id || '|' || name FROM capture_parts ORDER BY name"
        ))
        .await,
        [
            format!("{new_id}|{part}"),
            format!("1Picard#12#{0}|{0}", native_part("1Picard")),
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

/// A native part was `native.json.gz` and an export `export.<ext>`, in
/// every file's captures and every revision's exports alike, so as a key
/// in the blob store each answered whichever file was written last. Rung
/// 3 names each by its file, and a revision's export by its revision too,
/// moving its row id, sidecar row and problem rows.
#[tokio::test(flavor = "multi_thread")]
async fn rung_3_names_each_native_and_export_part_by_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entities.doltlite_db");
    let hash = |c: char| c.to_string().repeat(64);
    {
        let ddl = full_ddl();
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let pool = datalib_etl::doltlite_raw::open(&path, &ddl).await.unwrap();
        for query in [
            test_sql!(
                "INSERT INTO captures (id, file_id, version) \
                 VALUES ('1Picard#12', '1Picard', '12'), ('1Riker#30', '1Riker', '30')"
            )
            .query(),
            test_sql!(
                "INSERT INTO capture_parts VALUES \
                 ('1Picard#12#native.json.gz', '1Picard#12', 'native.json.gz', ?1), \
                 ('1Picard#12#export.pdf', '1Picard#12', 'export.pdf', ?2), \
                 ('1Riker#30#native.json.gz', '1Riker#30', 'native.json.gz', ?3), \
                 ('1Riker#30#export.pdf', '1Riker#30', 'export.pdf', NULL)"
            )
            .query()
            .bind(hash('a'))
            .bind(hash('b'))
            .bind(hash('c')),
            test_sql!(
                "INSERT INTO revision_exports VALUES \
                 ('1Picard#1#export.pdf', '1Picard#1', 'export.pdf', ?), \
                 ('1Picard#41#export.pdf', '1Picard#41', 'export.pdf', NULL)"
            )
            .query()
            .bind(hash('d')),
            test_sql!(
                "INSERT INTO capture_parts_bookkeeping (id, attempt_count) \
                 VALUES ('1Riker#30#export.pdf', 2)"
            )
            .query(),
            test_sql!(
                "INSERT INTO revision_exports_bookkeeping (id, attempt_count) \
                 VALUES ('1Picard#41#export.pdf', 2)"
            )
            .query(),
            test_sql!(
                "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, reason, \
                 scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) VALUES \
                 ('p1', 'drive', 'ingest', 'warning', 'skipped', 'too_large', 'record', \
                  'capture_parts:1Riker#30#export.pdf', 'pdf', '2026', '2026'), \
                 ('p2', 'drive', 'ingest', 'warning', 'skipped', 'not_found', 'record', \
                  'revision_exports:1Picard#41#export.pdf', '404', '2026', '2026'), \
                 ('p3', 'drive', 'ingest', 'warning', 'skipped', 'too_large', 'record', \
                  'files:1Riker', 'odp', '2026', '2026')"
            )
            .query(),
        ] {
            query.execute(&pool).await.unwrap();
        }
        datalib_etl::doltlite_raw::commit_run(&pool, "an older build's rows")
            .await
            .unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&path).await.expect("rung 3 carries it");
    let strings = |sql: datalib_sql::Sql| {
        let pool = db.pool().clone();
        async move { sql.query_scalar::<String>().fetch_all(&pool).await.unwrap() }
    };
    let row = |owner: &str, part: String| format!("{owner}#{part}|{part}");
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || name FROM capture_parts ORDER BY id"
        ))
        .await,
        [
            row("1Picard#12", export_part("1Picard", "pdf")),
            row("1Picard#12", native_part("1Picard")),
            row("1Riker#30", export_part("1Riker", "pdf")),
            row("1Riker#30", native_part("1Riker")),
        ]
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || name FROM revision_exports ORDER BY id"
        ))
        .await,
        [
            row("1Picard#1", revision_export_part("1Picard", "1", "pdf")),
            row("1Picard#41", revision_export_part("1Picard", "41", "pdf")),
        ]
    );
    let riker_pdf = format!("1Riker#30#{}", export_part("1Riker", "pdf"));
    let picard_41 = format!(
        "1Picard#41#{}",
        revision_export_part("1Picard", "41", "pdf")
    );
    assert_eq!(
        strings(test_sql!("SELECT id FROM capture_parts_bookkeeping")).await,
        std::slice::from_ref(&riker_pdf)
    );
    assert_eq!(
        strings(test_sql!("SELECT id FROM revision_exports_bookkeeping")).await,
        std::slice::from_ref(&picard_41)
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT scope_key FROM problems ORDER BY problem_uuid"
        ))
        .await,
        [
            format!("capture_parts:{riker_pdf}"),
            format!("revision_exports:{picard_41}"),
            "files:1Riker".to_string(),
        ]
    );
    db.close().await;
}

/// The revision a native file names was a column of `captures`, and
/// Google can name an unedited Doc's two ways. Rung 4 moves it to the
/// sidecar beside the image links, where the next capture still finds the
/// images it holds.
#[tokio::test(flavor = "multi_thread")]
async fn rung_4_moves_the_revision_id_to_the_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entities.doltlite_db");
    let image = image_part("1Riker", "/slides/0/contentUrl");
    {
        let ddl: Vec<String> = full_ddl()
            .into_iter()
            .map(|d| {
                d.replace(
                    "head_revision_id",
                    "native_revision_id TEXT NULL, head_revision_id",
                )
            })
            .collect();
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let pool = datalib_etl::doltlite_raw::open(&path, &ddl).await.unwrap();
        for query in [
            test_sql!(
                "INSERT INTO captures (id, file_id, version, native_revision_id) VALUES \
                 ('1Picard#12', '1Picard', '12', 'ALm37-log'), \
                 ('1Riker#30', '1Riker', '30', 'ALm37-deck'), \
                 ('1LaForge#7', '1LaForge', '7', NULL)"
            )
            .query(),
            test_sql!(
                "INSERT INTO captures_bookkeeping (id, attempt_count, volatile_payload) VALUES \
                 ('1Picard#12', 1, NULL), \
                 ('1Riker#30', 1, jsonb('{\"image_links\":{\"/slides/0/contentUrl\":\"https://x\"}}')), \
                 ('1LaForge#7', 1, NULL)"
            )
            .query(),
            test_sql!("INSERT INTO capture_parts VALUES ('1Riker#30#' || ?1, '1Riker#30', ?1, ?2)")
                .query()
                .bind(&image)
                .bind("a".repeat(64)),
        ] {
            query.execute(&pool).await.unwrap();
        }
        datalib_etl::doltlite_raw::commit_run(&pool, "rung 3's rows")
            .await
            .unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&path).await.expect("rung 4 carries it");
    let sidecars: Vec<(String, Option<String>)> =
        test_sql!("SELECT id, json(volatile_payload) FROM captures_bookkeeping ORDER BY id")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(
        sidecars,
        [
            ("1LaForge#7".to_string(), None),
            (
                "1Picard#12".to_string(),
                Some(r#"{"revision_id":"ALm37-log"}"#.to_string())
            ),
            (
                "1Riker#30".to_string(),
                Some(
                    r#"{"image_links":{"/slides/0/contentUrl":"https://x"},"revision_id":"ALm37-deck"}"#
                        .to_string()
                )
            ),
        ]
    );
    let captures: i64 = test_sql!("SELECT COUNT(*) FROM captures")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(captures, 3);
    let held = db.held_images(&["1Riker"]).await.unwrap();
    assert_eq!(
        held.get("1Riker", "ALm37-deck", &image),
        Some("a".repeat(64).as_str())
    );
    db.close().await;
}
