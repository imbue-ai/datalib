//! A store written while lines kept their images' `data:` URLs opens
//! under this build with each image in the blob store and its line
//! naming it by ref: rung 1 of `schema_raw::LADDER`.

use datalib_etl::doltlite_raw as dr;
use datalib_etl::store_handle::RawStoreHandle as _;
use datalib_etl_codex::ingest::schema_raw::full_ddl;
use datalib_etl_codex::ingest::{db_path_for, RawDb};
use datalib_sql::{test_sql, Sql};

async fn strings(pool: &sqlx::SqlitePool, sql: Sql) -> Vec<String> {
    sql.query_scalar::<String>().fetch_all(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_holding_data_urls_opens_with_its_images_in_the_blob_store() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let before: Vec<String> = full_ddl()
        .into_iter()
        .filter(|ddl| !ddl.contains("record_blobs"))
        .collect();
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &before).await.unwrap();
    test_sql!(
        "INSERT INTO records (id, payload, transcript_id, line_no) VALUES \
         ('t1#4', jsonb('{\"payload\":{\"content\":[{\"type\":\"input_image\",\
\"image_url\":\"data:image/png;base64,iVBORw0KGgo=\"}]}}'), 't1', 4), \
         ('t1#5', jsonb('{\"payload\":{\"text\":\"No image here.\"}}'), 't1', 5)"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    dr::commit_run(&pool, "lines holding data URLs")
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
            "t1#4 {\"payload\":{\"content\":[{\"image_url\":{\"datalib_ref\":\"t1#4/image0\",\
\"media_type\":\"image/png\"},\"type\":\"input_image\"}]}}",
            "t1#5 {\"payload\":{\"text\":\"No image here.\"}}",
        ]
    );
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT transcript_id || ' ' || ref_id || ' ' || blake3 FROM record_blobs")
        )
        .await,
        [format!("t1 t1#4/image0 {png}")]
    );
    let blob = db.cas().get(&png).await.unwrap().expect("the bytes landed");
    assert_eq!(blob.bytes, b"\x89PNG\r\n\x1a\n");
    db.close_all().await;
}
