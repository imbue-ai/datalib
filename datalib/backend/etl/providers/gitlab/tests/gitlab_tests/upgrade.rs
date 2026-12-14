//! A store written while an MR was held by having a payload and no
//! `last_error`, each listing scope kept a cursor, and a cap wrote what
//! it left as skipped opens under this build holding what it held,
//! owing what it had not fetched whole, listing on from where the
//! cursors stood, and with the cap's rows gone: rung 1 of
//! `schema_raw::LADDER`. A store from before the images were listed opens
//! with every image its merge requests load listed: rung 2.

use datalib_etl::bulk::bulk_upsert;
use datalib_etl::doltlite_raw::{self as dr, WirePayloadRow as _};
use datalib_etl_gitlab::ingest::schema_raw::{
    full_ddl, mr_pk_recipe, DiscussionRow, MergeRequestRow, ATTACHMENTS,
    DISCUSSIONS_BY_MR_INDEX_DDL, LADDER, REMOTE_MEDIA,
};
use datalib_etl_gitlab::ingest::{db_path_for, RawDb};
use datalib_etl_web::owed;

use crate::support::*;
use datalib_sql::{test_sql, Sql};

/// The sidecar as the build before `held_version` wrote it.
fn old_bookkeeping_ddl(table: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {table}_bookkeeping (id TEXT PRIMARY KEY, \
         fetched_at_utc TEXT NULL, attempt_count INTEGER NOT NULL, \
         last_attempt_at_utc TEXT NULL, last_error TEXT NULL, \
         volatile_payload TEXT NULL, tz_offset TEXT NULL)"
    )
}

/// An index the build before it was dropped made.
const MERGE_REQUESTS_BY_PROJ_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS merge_requests_by_proj ON merge_requests(project_full_path, mr_iid)";

const T1: &str = "2369-04-10T00:00:00.000Z";
const T2: &str = "2369-04-12T00:00:00.000Z";

async fn strings(pool: &sqlx::SqlitePool, sql: Sql) -> Vec<String> {
    sql.query_scalar::<String>().fetch_all(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_from_before_the_listing_opens_holding_what_it_had() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut ddl = vec![
        "CREATE TABLE IF NOT EXISTS self_identity (id TEXT PRIMARY KEY, payload TEXT NULL, \
         username TEXT NULL, web_url TEXT NULL)"
            .to_string(),
        MergeRequestRow::ddl(),
        MERGE_REQUESTS_BY_PROJ_INDEX_DDL.to_string(),
        DiscussionRow::ddl(),
        DISCUSSIONS_BY_MR_INDEX_DDL.to_string(),
    ];
    ddl.extend(
        ["self_identity", "merge_requests", "discussions"]
            .iter()
            .map(|t| old_bookkeeping_ddl(t)),
    );
    let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &ddl).await.unwrap();
    let key = |n: u32| mr_pk_recipe(PROJECT, n);
    // MR 1 fetched whole; MR 2 stored, then its discussions would not
    // list; MR 3 never came at all; MR 4 was past a run's cap.
    for (iid, at) in [(1, T1), (2, T2)] {
        bulk_upsert(
            &pool,
            &[
                MergeRequestRow::from_payload(
                    PROJECT,
                    iid,
                    &mr(iid as u64, at, "Safety protocols"),
                )
                .unwrap(),
            ],
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    dr::record_object_error(
        &mut tx,
        "merge_requests",
        &key(2),
        "could not list its discussions: HTTP 500",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    dr::record_object_error(
        &mut tx,
        "merge_requests",
        &key(3),
        "HTTP 500",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    dr::record_object_skipped(
        &mut tx,
        "merge_requests",
        &key(4),
        datalib_problems::Reason::OverSizeLimit,
        "over this run's cap of 1 MRs",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let at = datalib_time::parse_strict("2369-04-15T00:00:00.000000+00:00").unwrap();
    dr::upsert_scope_stamp(&pool, "reviewer", &at)
        .await
        .unwrap();
    // The table an older build declared, and its record.
    test_sql!("CREATE TABLE IF NOT EXISTS sync_scope_config (scope TEXT PRIMARY KEY, config TEXT NOT NULL, updated_at_utc TEXT NOT NULL, tz_offset TEXT NULL)").query()
        .execute(&pool)
        .await
        .unwrap();
    test_sql!("INSERT INTO sync_scope_config VALUES ('gitlab:download', '{\"refresh_window_days\":30}', '2369-04-15T00:00:00Z', NULL)").query()
    .execute(&pool)
    .await
    .unwrap();
    dr::commit_run(&pool, "an earlier build").await.unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.expect("the rung carries it");
    let pool = db.pool();
    let held: Vec<(String, bool, Option<String>)> = test_sql!(
        "SELECT id, fetched_at_utc IS NOT NULL, held_version \
         FROM merge_requests_bookkeeping ORDER BY id"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        held,
        [
            (key(1), true, Some(T1.to_string())),
            (key(2), true, None),
            (key(3), false, None),
            (key(4), false, None),
        ],
        "an MR fetched whole is held at the updated_at its record carries; a stale one is not"
    );
    let listed: Vec<(String, Option<String>)> =
        test_sql!("SELECT id, version FROM listed_change_requests ORDER BY id")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        listed,
        [
            (key(1), Some(T1.to_string())),
            (key(2), Some(T2.to_string())),
            (key(3), None),
            (key(4), None),
        ],
        "every MR the store knew of is listed, a stub at no version"
    );
    let owed: Vec<String> = owed::owed(
        pool,
        "merge_requests",
        listed
            .into_iter()
            .map(|(id, at)| owed::Listed::new(id, at))
            .collect(),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|l| l.key)
    .collect();
    assert_eq!(owed, [key(2), key(3), key(4)]);
    let spans: Vec<(String, String, String)> =
        test_sql!("SELECT scope, lo, hi FROM coverage ORDER BY scope")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        spans,
        [(
            "search:reviewer".to_string(),
            String::new(),
            "2369-04-15T00:00:00.000Z".to_string()
        )],
        "the cursor is the top of a span from the beginning of time"
    );
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
        )
        .await,
        [
            format!("merge_requests:{}", key(2)),
            format!("merge_requests:{}", key(3)),
        ],
        "what a cap left needs no row; what failed keeps its row"
    );
    assert!(
        strings(pool, test_sql!("SELECT scope FROM sync_scope_state"))
            .await
            .is_empty()
    );
    let retired: i64 = test_sql!(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'sync_scope_config'"
    )
    .query_scalar()
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(retired, 0, "the retired table is dropped on open");
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
        )
        .await,
        [LADDER.len().to_string()]
    );
    db.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_opens_with_the_images_its_merge_requests_load_listed() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let before: Vec<String> = full_ddl()
        .into_iter()
        .filter(|ddl| !ddl.contains(ATTACHMENTS) && !ddl.contains(REMOTE_MEDIA))
        .collect();
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    let pool = dr::open_migrating(&path, &before, &LADDER[..1])
        .await
        .unwrap();
    let secret = "0123456789abcdef0123456789abcdef";
    let mr = serde_json::json!({
        "id": 1_701_001,
        "iid": 1,
        "description": format!("Warp field ![shot](/uploads/{secret}/core.png)"),
    });
    bulk_upsert(
        &pool,
        &[MergeRequestRow::from_payload(PROJECT, 1, &mr).unwrap()],
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    let discussion = serde_json::json!({
        "id": "d1",
        "notes": [{"id": 11, "body": "<img src=\"https://cdn.example/bridge.png\">"}],
    });
    bulk_upsert(
        &pool,
        &[DiscussionRow::from_payload(PROJECT, 1, &discussion).unwrap()],
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    dr::commit_run(&pool, "merge requests before their images")
        .await
        .unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    let mr = mr_pk_recipe(PROJECT, 1);
    assert_eq!(
        strings(
            db.pool(),
            test_sql!("SELECT owner_id || ' ' || name FROM gitlab_attachments")
        )
        .await,
        [format!(
            "{mr} https://gitlab.com/{PROJECT}/uploads/{secret}/core.png"
        )]
    );
    assert_eq!(
        strings(
            db.pool(),
            test_sql!("SELECT owner_id || ' ' || name FROM gitlab_remote_media")
        )
        .await,
        [format!("{mr} https://cdn.example/bridge.png")]
    );
    db.close().await;
}
