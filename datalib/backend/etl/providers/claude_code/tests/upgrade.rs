//! A store written while records were keyed by their uuid alone opens
//! under this build holding every record, keyed `(transcript_id, id)`
//! and still upserted by id: rung 1 of `schema_raw::LADDER`. One that
//! kept its images' base64 opens with them in the blob store: rung 2.
//! Rung 3 lists the remote media its records load.

use datalib_etl::bulk::bulk_upsert_entity_in_tx;
use datalib_etl::doltlite_raw::{self as dr, WirePayload, WirePayloadRow as _};
use datalib_etl::store_handle::RawStoreHandle as _;
use datalib_etl_agent_sessions::{raw_ddl, RECORDS_BY_TRANSCRIPT};
use datalib_etl_claude_code::ingest::schema_raw::{RecordRow, TranscriptRow, LADDER};
use datalib_etl_claude_code::ingest::{db_path_for, RawDb};
use datalib_sql::{test_sql, Sql};

/// `records` as the builds before the rung declared it.
const RECORDS_BY_UUID: &str = "CREATE TABLE IF NOT EXISTS records (
    id             TEXT PRIMARY KEY,
    payload        TEXT NULL,
    transcript_id  TEXT NOT NULL
)";

async fn strings(pool: &sqlx::SqlitePool, sql: Sql) -> Vec<String> {
    sql.query_scalar::<String>().fetch_all(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_keyed_by_uuid_opens_keyed_by_transcript_holding_every_record() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old = raw_ddl(
        TranscriptRow::ddl(),
        RECORDS_BY_UUID.to_string(),
        vec![RECORDS_BY_TRANSCRIPT.to_string()],
    );
    let old: Vec<&str> = old.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &old).await.unwrap();
    test_sql!(
        "INSERT INTO records (id, payload, transcript_id) VALUES \
         ('r-2', jsonb('{\"uuid\": \"r-2\", \"text\": \"Engage.\"}'), 'picard'), \
         ('r-1', jsonb('{\"uuid\": \"r-1\", \"text\": \"Make it so.\"}'), 'riker'), \
         ('r-3', jsonb('{\"uuid\": \"r-3\", \"text\": \"Aye, sir.\"}'), 'picard')"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    dr::commit_run(&pool, "records keyed by uuid")
        .await
        .unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    let pool = db.pool();
    assert_eq!(
        strings(
            pool,
            test_sql!(
                "SELECT transcript_id || '/' || id || ' ' || json(payload) FROM records \
             ORDER BY transcript_id, id"
            ),
        )
        .await,
        [
            "picard/r-2 {\"uuid\":\"r-2\",\"text\":\"Engage.\"}",
            "picard/r-3 {\"uuid\":\"r-3\",\"text\":\"Aye, sir.\"}",
            "riker/r-1 {\"uuid\":\"r-1\",\"text\":\"Make it so.\"}",
        ]
    );
    assert_eq!(
        dr::primary_key_columns(pool, "records").await.unwrap(),
        ["transcript_id", "id"]
    );
    assert_eq!(
        strings(
            pool,
            test_sql!(
                "SELECT name || ':' || \"unique\" FROM pragma_index_list('records') \
             WHERE origin = 'c' ORDER BY name"
            ),
        )
        .await,
        ["records_by_id:1"],
        "the uuid index is unique and the old transcript index is gone"
    );

    // A write still lands on the record by its id.
    let mut tx = pool.begin().await.unwrap();
    bulk_upsert_entity_in_tx(
        &mut tx,
        &[RecordRow {
            id_and_payload: WirePayload {
                id: "r-1".into(),
                payload: "{\"uuid\": \"r-1\", \"text\": \"Make it so, Number One.\"}".into(),
            },
            transcript_id: "riker".into(),
        }],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT json(payload) ->> '$.text' FROM records WHERE id = 'r-1'")
        )
        .await,
        ["Make it so, Number One."]
    );
    assert_eq!(
        strings(pool, test_sql!("SELECT id FROM records"))
            .await
            .len(),
        3
    );
    db.close_all().await;
}

/// A store written while records kept their images' base64 opens under
/// this build with each image in the blob store and its record naming it
/// by ref: rung 2 of `schema_raw::LADDER`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_holding_base64_opens_with_its_images_in_the_blob_store() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let before = raw_ddl(
        TranscriptRow::ddl(),
        RecordRow::ddl(),
        RecordRow::index_ddls(),
    );
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    let pool = dr::open_migrating(&path, &before, &LADDER[..1])
        .await
        .unwrap();
    test_sql!(
        "INSERT INTO records (id, payload, transcript_id) VALUES \
         ('r-1', jsonb('{\"uuid\":\"r-1\",\"message\":{\"content\":[{\"type\":\"image\",\
\"source\":{\"type\":\"base64\",\"media_type\":\"image/png\",\"data\":\"iVBORw0KGgo=\"}}]}}'), 'picard'), \
         ('r-2', jsonb('{\"uuid\":\"r-2\",\"text\":\"No base64 here.\"}'), 'picard')"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    dr::commit_run(&pool, "records holding base64")
        .await
        .unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    let pool = db.pool();
    let png = datalib_etl::blob_cas::blake3_hex(b"\x89PNG\r\n\x1a\n");
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT id || ' ' || json(payload) FROM records ORDER BY id")
        )
        .await,
        [
            "r-1 {\"message\":{\"content\":[{\"source\":{\"datalib_ref\":\"r-1/image0\",\
\"media_type\":\"image/png\",\"type\":\"base64\"},\"type\":\"image\"}]},\"uuid\":\"r-1\"}",
            "r-2 {\"uuid\":\"r-2\",\"text\":\"No base64 here.\"}",
        ]
    );
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT transcript_id || ' ' || ref_id || ' ' || blake3 FROM record_blobs")
        )
        .await,
        [format!("picard r-1/image0 {png}")]
    );
    let blob = db.cas().get(&png).await.unwrap().expect("the bytes landed");
    assert_eq!(blob.bytes, b"\x89PNG\r\n\x1a\n");
    db.close_all().await;
}

/// A store from before remote media were listed opens with each
/// transcript's listed from the records it holds, not an image inside
/// code: rung 3 of `schema_raw::LADDER`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_opens_with_the_remote_media_its_records_load_listed() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let before: Vec<String> = raw_ddl(
        TranscriptRow::ddl(),
        RecordRow::ddl(),
        RecordRow::index_ddls(),
    )
    .into_iter()
    .filter(|ddl| !ddl.contains("record_remote_media"))
    .collect();
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    let pool = dr::open_migrating(&path, &before, &LADDER[..2])
        .await
        .unwrap();
    test_sql!(
        "INSERT INTO records (id, payload, transcript_id) VALUES \
         ('r-1', jsonb('{\"message\":{\"content\":[{\"type\":\"text\",\
\"text\":\"![viewscreen](https://cdn.example/v.png)\"}]}}'), 'picard'), \
         ('r-2', jsonb('{\"text\":\"`![not loaded](https://cdn.example/code.png)`\"}'), 'picard'), \
         ('r-3', jsonb('{\"toolUseResult\":\"<img src=https://cdn.example/r.png>\"}'), 'riker')"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    dr::commit_run(&pool, "records before remote media")
        .await
        .unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    assert_eq!(
        strings(
            db.pool(),
            test_sql!(
                "SELECT transcript_id || ' ' || url FROM record_remote_media \
                 WHERE blake3 IS NULL ORDER BY id"
            )
        )
        .await,
        [
            "picard https://cdn.example/v.png",
            "riker https://cdn.example/r.png"
        ]
    );
    db.close_all().await;
}
