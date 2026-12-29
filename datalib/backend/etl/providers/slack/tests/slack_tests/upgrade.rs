//! A store written while each thread's stamp was a `replies_pages` row
//! opens under this build with a `threads` row held at that stamp and
//! the old table gone: rung 1 of
//! `schema_raw::LADDER`. And one whose read marks sat in its sidecars
//! opens with them in `read_marks`: rung 2. And one from before `bots`
//! opens owing a `bots.info` for each bot its messages name: rung 3,
//! with its thread columns renamed: rung 5.

use datalib_etl::doltlite_raw::{self as dr, WirePayloadRow};
use datalib_etl::read_marks::{self, ReadMark};
use datalib_etl_slack::ingest::schema_raw::{
    slack_message_key, ChannelReadStateRow, MessageRow, LADDER, THREADS,
};
use datalib_etl_slack::ingest::{db_path_for, RawDb};
use datalib_etl_web::owed;
use datalib_sql::{test_sql, test_sql_id, Sql};

const STAMPS_DDL: &str = "CREATE TABLE IF NOT EXISTS replies_pages (
    id TEXT PRIMARY KEY, channel_id TEXT NOT NULL, thread_ts TEXT NOT NULL, latest_reply TEXT NULL
)";

/// The thread read whole, and the one only ever tried.
const READ: &str = "1.0";
const TRIED: &str = "5.0";

/// `messages` as it was before rung 5 renamed its thread columns.
fn messages_ddl_before_rung_5() -> String {
    MessageRow::ddl()
        .replace("thread_key", "thread_root_uuid")
        .replace("is_top_level", "is_thread_root")
}

async fn thread_root(pool: &sqlx::SqlitePool, ts: &str, latest_reply: &str) {
    let payload = format!(
        r#"{{"ts":"{ts}","thread_ts":"{ts}","reply_count":2,"latest_reply":"{latest_reply}"}}"#
    );
    test_sql!(
        "INSERT INTO messages (id, payload, team_id, channel_id, ts, thread_ts, \
         thread_root_uuid, is_thread_root) VALUES (?, jsonb(?), 'T1', 'C1', ?, ?, ?, 1)"
    )
    .query()
    .bind(slack_message_key("T1", "C1", ts))
    .bind(payload)
    .bind(ts)
    .bind(ts)
    .bind(slack_message_key("T1", "C1", ts))
    .execute(pool)
    .await
    .unwrap();
    test_sql!("INSERT INTO messages_bookkeeping (id, attempt_count) VALUES (?, 1)")
        .query()
        .bind(slack_message_key("T1", "C1", ts))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_with_thread_stamps_opens_holding_each_thread_at_its_stamp() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ddl = [
        messages_ddl_before_rung_5(),
        dr::bookkeeping_ddl_for("messages"),
        STAMPS_DDL.to_string(),
        dr::bookkeeping_ddl_for("replies_pages"),
    ];
    let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &ddl).await.unwrap();
    thread_root(&pool, READ, "3.0").await;
    thread_root(&pool, TRIED, "7.0").await;
    // The stamp a whole read wrote, with the sidecar the upsert gave it.
    let mut tx = pool.begin().await.unwrap();
    test_sql!("INSERT INTO replies_pages VALUES (?, 'C1', ?, '3.0')")
        .query()
        .bind(slack_message_key("T1", "C1", READ))
        .bind(READ)
        .execute(&mut *tx)
        .await
        .unwrap();
    dr::record_object_attempt(
        &mut tx,
        "replies_pages",
        &slack_message_key("T1", "C1", READ),
        None,
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    // The stub a failed read left, with its problem row.
    test_sql!("INSERT INTO replies_pages VALUES (?, 'C1', ?, NULL)")
        .query()
        .bind(slack_message_key("T1", "C1", TRIED))
        .bind(TRIED)
        .execute(&mut *tx)
        .await
        .unwrap();
    dr::record_object_error(
        &mut tx,
        "replies_pages",
        &slack_message_key("T1", "C1", TRIED),
        "internal_error",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    dr::commit_run(&pool, "an earlier build").await.unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    let held: Vec<(String, bool, Option<String>, Option<String>)> = test_sql!(
        "SELECT t.id, b.fetched_at_utc IS NOT NULL, b.held_version, b.last_error \
         FROM threads t JOIN threads_bookkeeping b ON b.id = t.id ORDER BY t.id"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        held,
        [
            (
                slack_message_key("T1", "C1", READ),
                true,
                Some("3.0".to_string()),
                None
            ),
            (
                slack_message_key("T1", "C1", TRIED),
                false,
                None,
                Some("internal_error".to_string())
            ),
        ]
    );
    let owed: Vec<String> = owed::owed(db.pool(), THREADS, db.threads_listed("C1").await.unwrap())
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.key)
        .collect();
    // The stamp is a bare `latest_reply`, the version before the reply
    // count joined it, so the thread read whole is read once more.
    assert_eq!(
        owed,
        [
            slack_message_key("T1", "C1", READ),
            slack_message_key("T1", "C1", TRIED)
        ],
        "a thread held at a bare latest_reply is fetched again, and the one only tried"
    );
    let problems: Vec<String> = test_sql!("SELECT scope_key FROM problems")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(problems, [format!("threads:T1#C1#{TRIED}")]);
    let tables: Vec<String> = test_sql!(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'replies_pages%'"
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(tables.is_empty(), "{tables:?}");
    let version: String = test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(version, LADDER.len().to_string());
    db.close().await;
}

/// A store from before `read_marks` kept a conversation's mark in its
/// read state's sidecar and a followed thread's in its root's: rung 2
/// moves both into `read_marks` and out of the sidecars, leaving the
/// rest of each sidecar as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_with_read_marks_in_its_sidecars_opens_with_them_in_read_marks() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ddl = [
        messages_ddl_before_rung_5(),
        dr::bookkeeping_ddl_for("messages"),
        ChannelReadStateRow::ddl(),
        dr::bookkeeping_ddl_for("channel_read_states"),
    ];
    let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &ddl).await.unwrap();
    thread_root(&pool, READ, "3.0").await;
    thread_root(&pool, TRIED, "7.0").await;
    let sidecars = [
        (
            "messages_bookkeeping",
            slack_message_key("T1", "C1", READ),
            r#"{"last_read":"2.0","subscribed":true,"blocks":[{"block_id":"Ab1"}]}"#,
        ),
        (
            "messages_bookkeeping",
            slack_message_key("T1", "C1", TRIED),
            r#"{"blocks":[{"block_id":"Zz9"}]}"#,
        ),
    ];
    for (table, id, volatile) in sidecars {
        Sql::dynamic(
            test_sql_id!(),
            format!("UPDATE {table} SET volatile_payload = jsonb(?) WHERE id = ?"),
        )
        .query()
        .bind(volatile)
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (channel, volatile) in [
        (
            "C1",
            r#"{"last_read":"1.5","latest":"3.0","has_unreads":true}"#,
        ),
        ("C2", r#"{"latest":"9.0"}"#),
    ] {
        test_sql!("INSERT INTO channel_read_states (id, payload) VALUES (?, jsonb(?))")
            .query()
            .bind(channel)
            .bind(format!(r#"{{"id":"{channel}"}}"#))
            .execute(&pool)
            .await
            .unwrap();
        test_sql!(
            "INSERT INTO channel_read_states_bookkeeping (id, attempt_count, volatile_payload) \
             VALUES (?, 0, jsonb(?))"
        )
        .query()
        .bind(channel)
        .bind(volatile)
        .execute(&pool)
        .await
        .unwrap();
    }
    dr::commit_run(&pool, "an earlier build").await.unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    let marks = read_marks::load(db.pool()).await.unwrap();
    assert_eq!(
        marks.into_iter().collect::<Vec<_>>(),
        [
            ("C1".to_string(), ReadMark::Through("1.5".into())),
            (
                slack_message_key("T1", "C1", READ),
                ReadMark::Through("2.0".into())
            ),
        ]
    );
    let left: Vec<(String, Option<String>)> = test_sql!(
        "SELECT id, json(volatile_payload) FROM channel_read_states_bookkeeping \
         UNION ALL SELECT id, json(volatile_payload) FROM messages_bookkeeping ORDER BY id"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        left,
        [
            (
                "C1".to_string(),
                Some(r#"{"latest":"3.0","has_unreads":true}"#.to_string())
            ),
            ("C2".to_string(), Some(r#"{"latest":"9.0"}"#.to_string())),
            (
                slack_message_key("T1", "C1", READ),
                Some(r#"{"subscribed":true,"blocks":[{"block_id":"Ab1"}]}"#.to_string())
            ),
            (
                slack_message_key("T1", "C1", TRIED),
                Some(r#"{"blocks":[{"block_id":"Zz9"}]}"#.to_string())
            ),
        ]
    );
    let read_states = datalib_etl_slack_loaded::read_states(&db).await.unwrap();
    assert_eq!(read_states[0]["last_read"], "1.5", "{read_states:?}");
    db.close().await;
}

/// A store from before `bots` holds messages from bots it never named:
/// rung 3 lists each bot once, owed a `bots.info`, and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_from_before_bots_opens_owing_each_bot_its_messages_name() {
    let d = tempfile::tempdir().unwrap();
    let path = db_path_for(d.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ddl = [
        messages_ddl_before_rung_5(),
        dr::bookkeeping_ddl_for("messages"),
    ];
    let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
    let pool = dr::open(&path, &ddl).await.unwrap();
    for (ts, payload) in [
        (
            "1.0",
            r#"{"ts":"1.0","bot_id":"B_SENSORS","subtype":"bot_message"}"#,
        ),
        (
            "2.0",
            r#"{"ts":"2.0","bot_id":"B_SENSORS","username":"Red Alert"}"#,
        ),
        ("3.0", r#"{"ts":"3.0","bot_id":"B_ROSTER","user":"U2"}"#),
        ("4.0", r#"{"ts":"4.0","user":"U1"}"#),
    ] {
        test_sql!(
            "INSERT INTO messages (id, payload, team_id, channel_id, ts, \
             thread_root_uuid, is_thread_root) VALUES (?, jsonb(?), 'T1', 'C1', ?, ?, 1)"
        )
        .query()
        .bind(slack_message_key("T1", "C1", ts))
        .bind(payload)
        .bind(ts)
        .bind(slack_message_key("T1", "C1", ts))
        .execute(&pool)
        .await
        .unwrap();
    }
    dr::commit_run(&pool, "an earlier build").await.unwrap();
    pool.close().await;

    let db = RawDb::open(&path).await.unwrap();
    let mut conn = db.pool().acquire().await.unwrap();
    let owed: Vec<String> = db
        .bots_owed(&mut conn)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.key)
        .collect();
    drop(conn);
    assert_eq!(owed, ["B_ROSTER", "B_SENSORS"]);
    let threads: Vec<(String, i64)> =
        test_sql!("SELECT thread_key, is_top_level FROM messages ORDER BY ts")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    let keys: Vec<(String, i64)> = ["1.0", "2.0", "3.0", "4.0"]
        .iter()
        .map(|ts| (slack_message_key("T1", "C1", ts), 1))
        .collect();
    assert_eq!(
        threads, keys,
        "rung 5 renames the thread columns and keeps their values"
    );
    let version: String = test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(version, LADDER.len().to_string());
    db.close().await;
}
