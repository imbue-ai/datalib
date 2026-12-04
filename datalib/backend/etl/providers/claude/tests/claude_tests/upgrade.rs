//! A store written while a conversation and a project were held by
//! their row's `updated_at`, a project's docs by a sweep marker alone
//! and an attachment by its edge's `blake3` opens under this build
//! holding everything it held and owing exactly what it had not
//! fetched: rung 1 of `schema_raw::LADDER`.

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, WirePayloadRow as _};
use datalib_etl_claude::ingest::schema_raw::{
    full_ddl, ConversationAttachmentRow, ConversationRow, CoworkEventRow, OrgRow, ProjectDocRow,
    ProjectRow, UserRow,
};
use datalib_etl_claude::ingest::{db, db_path_for, RawDb};
use datalib_etl_web::owed::{self, Listed};
use datalib_problems::Reason;
use datalib_sql::{test_sql, test_sql_id, Sql};

/// The sidecar as the build before `held_version` wrote it.
fn old_bookkeeping_ddl(table: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {table}_bookkeeping (id TEXT PRIMARY KEY, \
         fetched_at_utc TEXT NULL, attempt_count INTEGER NOT NULL, \
         last_attempt_at_utc TEXT NULL, last_error TEXT NULL, \
         volatile_payload TEXT NULL, tz_offset TEXT NULL)"
    )
}

async fn strings(pool: &sqlx::SqlitePool, sql: Sql) -> Vec<String> {
    sql.query_scalar::<String>().fetch_all(pool).await.unwrap()
}

const T1: &str = "2369-01-01T00:00:00Z";
const T2: &str = "2369-01-02T00:00:00Z";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_from_before_the_sidecar_held_anything_opens_holding_what_it_had() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut ddl = vec![
        UserRow::ddl(),
        OrgRow::ddl(),
        ProjectRow::ddl(),
        ProjectDocRow::ddl(),
        ConversationRow::ddl(),
    ];
    ddl.extend(ConversationAttachmentRow::all_ddl());
    for table in [
        "users",
        "orgs",
        "projects",
        "project_docs",
        "conversations",
        "claude_attachments",
    ] {
        ddl.push(old_bookkeeping_ddl(table));
    }
    let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &ddl).await.unwrap();

    // c-picard fetched, with one file landed, one claude.ai no longer
    // has and one that failed; c-riker never fetched. p-bridge's docs
    // were listed; p-holo's listing failed, so it has no marker.
    test_sql!(
        "INSERT INTO conversations (id, org_uuid, updated_at, payload) \
         VALUES ('c-picard', 'org-a', ?, \
         jsonb('{\"chat_messages\": [{\"text\": \"![shield](https://cdn.example/shield.png)\"}]}'))"
    )
    .query()
    .bind(T1)
    .execute(&pool)
    .await
    .unwrap();
    for project in ["p-bridge", "p-holo"] {
        test_sql!(
            "INSERT INTO projects (id, org_uuid, updated_at, payload) \
             VALUES (?, 'org-a', ?, jsonb('{}'))"
        )
        .query()
        .bind(project)
        .bind(T2)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (file, blake3) in [
        ("f-log", Some("ab".repeat(32))),
        ("f-lost", None),
        ("f-fail", None),
    ] {
        test_sql!(
            "INSERT INTO claude_attachments (id, conversation_uuid, file_uuid, blake3) \
             VALUES (?, 'c-picard', ?, ?)"
        )
        .query()
        .bind(ConversationAttachmentRow::pk_recipe("c-picard", file))
        .bind(file)
        .bind(blake3)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    for (table, id) in [
        ("conversations", "c-picard"),
        ("projects", "p-bridge"),
        ("projects", "p-holo"),
        ("claude_attachments", "c-picard#f-log"),
    ] {
        dr::record_object_attempt(
            &mut tx,
            table,
            id,
            None,
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
    }
    dr::record_object_error(
        &mut tx,
        "conversations",
        "c-riker",
        "HTTP 500",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    dr::record_object_skipped(
        &mut tx,
        "claude_attachments",
        "c-picard#f-lost",
        Reason::NotFound,
        "HTTP 404, claude.ai no longer has it",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    dr::record_object_error(
        &mut tx,
        "claude_attachments",
        "c-picard#f-fail",
        "HTTP 500",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let swept = datalib_time::parse_strict("2369-02-01T00:00:00Z").unwrap();
    dr::upsert_scope_stamp(&pool, "claude:sweep:project_docs:p-bridge", &swept)
        .await
        .unwrap();
    dr::commit_run(&pool, "an earlier build").await.unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.expect("the rung carries it");
    let pool = db.pool();
    let keys = |l: Vec<Listed>| l.into_iter().map(|l| l.key).collect::<Vec<_>>();
    assert_eq!(
        keys(
            owed::owed(
                pool,
                "conversations",
                vec![
                    Listed::new("c-picard", Some(T1)),
                    Listed::new("c-riker", Some(T1))
                ]
            )
            .await
            .unwrap()
        ),
        ["c-riker"],
        "a conversation fetched is held at its updated_at"
    );
    let projects = vec![
        Listed::new("p-bridge", Some(T2)),
        Listed::new("p-holo", Some(T2)),
    ];
    assert!(
        owed::owed(pool, "projects", projects.clone())
            .await
            .unwrap()
            .is_empty(),
        "a project is held at its updated_at"
    );
    assert_eq!(
        keys(
            owed::owed(pool, "project_docs_listings", projects)
                .await
                .unwrap()
        ),
        ["p-holo"],
        "a docs listing with a marker is held at its project's stamp"
    );
    assert_eq!(
        keys(
            owed::owed(
                pool,
                "claude_attachments",
                db.attachments_listed().await.unwrap()
            )
            .await
            .unwrap()
        ),
        ["c-picard#f-fail"],
        "a file landed or gone is held; one that failed is owed"
    );
    // The same open creates the Cowork tables this store predates, and a
    // new table clears the store's cursors (etl/README.md §"Schema
    // self-healing"): each listing is due once more, and the docs
    // listings stay held, as asserted above.
    assert!(
        strings(
            pool,
            test_sql!("SELECT scope FROM sync_scope_state ORDER BY scope")
        )
        .await
        .is_empty(),
        "the open that adds a table clears the sweep markers"
    );
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
        )
        .await,
        [datalib_etl_claude::ingest::schema_raw::LADDER
            .len()
            .to_string()]
    );
    assert_eq!(
        strings(
            pool,
            test_sql!(
                "SELECT conversation_uuid || ' ' || url FROM claude_remote_media \
                 WHERE blake3 IS NULL"
            )
        )
        .await,
        ["c-picard https://cdn.example/shield.png"],
        "rung 3 lists the remote media each stored conversation loads"
    );
    db.close().await;
}

/// `cowork_events` as the builds before rung 2 declared it.
const COWORK_EVENTS_BY_ID: &str = "CREATE TABLE IF NOT EXISTS cowork_events (
    id             TEXT PRIMARY KEY,
    payload        TEXT NULL,
    session_id     TEXT NULL,
    sequence_num   INTEGER NULL
)";
const COWORK_EVENTS_SESSION_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS cowork_events_session ON cowork_events(session_id)";

/// Rung 2: a store whose Cowork events were keyed by their `event_id`
/// opens keyed `(session_id, id)`, holding every event, and a render
/// reads only the logs it asks for, each as one range of the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cowork_events_keyed_by_id_open_keyed_by_session() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let new_events = CoworkEventRow::ddl();
    let new_index = CoworkEventRow::index_ddls();
    let ddl: Vec<String> = full_ddl()
        .into_iter()
        .map(|sql| match sql {
            sql if sql == new_events => COWORK_EVENTS_BY_ID.to_string(),
            sql if new_index.contains(&sql) => COWORK_EVENTS_SESSION_INDEX.to_string(),
            sql => sql,
        })
        .collect();
    let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &ddl).await.unwrap();
    for session in ["cse-picard", "cse-riker"] {
        test_sql!("INSERT INTO cowork_sessions (id, payload) VALUES (?, jsonb('{}'))")
            .query()
            .bind(session)
            .execute(&pool)
            .await
            .unwrap();
    }
    test_sql!(
        "INSERT INTO cowork_events (id, payload, session_id, sequence_num) VALUES \
         ('ev-9', jsonb('{\"text\": \"Engage. ![v](https://cdn.example/v.png)\"}'), 'cse-picard', 2), \
         ('ev-1', jsonb('{\"text\": \"Make it so.\"}'), 'cse-riker', 1), \
         ('ev-3', jsonb('{\"text\": \"Set a course.\"}'), 'cse-picard', 1)"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    dr::commit_run(&pool, "events keyed by id").await.unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.expect("the rung carries it");
    let pool = db.pool();
    assert_eq!(
        dr::primary_key_columns(pool, "cowork_events")
            .await
            .unwrap(),
        ["session_id", "id"]
    );
    assert_eq!(
        strings(
            pool,
            test_sql!(
                "SELECT name || ':' || \"unique\" FROM pragma_index_list('cowork_events') \
             WHERE origin = 'c' ORDER BY name"
            ),
        )
        .await,
        ["cowork_events_by_id:1"],
        "the id index is unique and the old session index is gone"
    );
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT session_id || '/' || id FROM cowork_events ORDER BY session_id, id")
        )
        .await,
        ["cse-picard/ev-3", "cse-picard/ev-9", "cse-riker/ev-1"]
    );

    let mut picard: Vec<_> = db::load_cowork_sessions_from(pool)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.id == "cse-picard")
        .collect();
    db::load_cowork_events_into(pool, &mut picard)
        .await
        .unwrap();
    let texts: Vec<&str> = picard[0]
        .events
        .iter()
        .map(|e| e["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        ["Set a course.", "Engage. ![v](https://cdn.example/v.png)"],
        "one log, in order"
    );
    assert_eq!(
        strings(
            pool,
            test_sql!("SELECT conversation_uuid || ' ' || url FROM claude_remote_media")
        )
        .await,
        ["cse-picard https://cdn.example/v.png"],
        "rung 3 lists a Cowork task's remote media by the task"
    );

    // Audited: a constant statement of the crate under test.
    let explain = Sql::dynamic(
        test_sql_id!(),
        format!("EXPLAIN QUERY PLAN {}", db::LOAD_COWORK_EVENTS_SQL),
    );
    let plan: Vec<String> = explain
        .query()
        .bind("[]")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
        .collect();
    assert!(
        plan.iter()
            .any(|d| d.starts_with("SEARCH cowork_events USING")
                && d.contains("sqlite_autoindex_cowork_events_1 (session_id=?)")),
        "{plan:?}"
    );
    db.close().await;
}

/// A store from before `conversations_by_project` gains the index when it
/// is opened, over the rows it already held, with no rung and no refetch;
/// the render then lists the projects those conversations are in through
/// the index alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_from_before_the_project_index_lists_its_projects_once_opened() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = RawDb::open(&path).await.unwrap();
    test_sql!("DROP INDEX conversations_by_project")
        .query()
        .execute(db.pool())
        .await
        .expect("this build's DDL makes the index");
    for (id, payload) in [
        (
            "c-picard",
            r#"{"uuid": "c-picard", "project": {"uuid": "p-bridge"}}"#,
        ),
        (
            "c-riker",
            r#"{"uuid": "c-riker", "project": {"uuid": "p-bridge"}}"#,
        ),
        (
            "c-troi",
            r#"{"uuid": "c-troi", "project": {"uuid": "p-counsel"}}"#,
        ),
        ("c-data", r#"{"uuid": "c-data"}"#),
    ] {
        test_sql!("INSERT INTO conversations (id, payload) VALUES (?, jsonb(?))")
            .query()
            .bind(id)
            .bind(payload)
            .execute(db.pool())
            .await
            .unwrap();
    }
    dr::commit_run(db.pool(), "an earlier build").await.unwrap();
    db.close().await;

    let db = RawDb::open(&path).await.expect("the index is additive");
    dr::commit_run(db.pool(), "this build").await.unwrap();
    db.close().await;
    let parsed = datalib_etl_claude_render::render::parse::parse(
        d.path(),
        "src",
        datalib_etl_render::inputs::RawRange::cold(),
    )
    .unwrap();
    let projects: Vec<&str> = parsed
        .conversation_projects
        .iter()
        .map(|(p, _)| p.as_str())
        .collect();
    assert_eq!(projects, ["p-bridge", "p-counsel"]);
}
