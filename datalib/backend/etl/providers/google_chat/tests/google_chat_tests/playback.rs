//! One run after another over the tapes in [`crate::world`].

use std::path::Path;

use datalib_etl::doltlite_raw::commit_run;
use datalib_etl_google_chat::ingest::{self, db_path_for, schema_raw, FetchSummary, RawDb};
use datalib_etl_google_chat_config::GoogleChatSync;
use datalib_etl_web::http::LatchkeySettings;
use datalib_etl_web::playback;
use datalib_time::IsoOffsetTimestamp;
use serde_json::{json, Value};

use crate::world::{self, *};
use datalib_sql::{test_sql, test_sql_id, Sql};

/// Every table a run's result is compared on.
pub const TABLES: &[&str] = &[
    "account",
    "spaces",
    "members",
    "users",
    "messages",
    "google_chat_attachments",
    "coverage",
];

/// The latchkey account the TNG download signs in as: Picard's, named by
/// the address he signed in with, as latchkey names a browser sign-in.
pub const PICARDS_SIGN_IN: &str = "picard@enterprise.starfleet";

pub fn options(db: RawDb, sync: GoogleChatSync, now: IsoOffsetTimestamp) -> ingest::FetchOptions {
    ingest::FetchOptions {
        sync,
        latchkey: LatchkeySettings {
            account: Some(PICARDS_SIGN_IN.into()),
        },
        ..ingest::FetchOptions::new(db, now)
    }
}

async fn run_at(
    store: &Path,
    tape: &Path,
    sync: GoogleChatSync,
    now: IsoOffsetTimestamp,
) -> anyhow::Result<FetchSummary> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let r = playback::scope(tape, ingest::fetch(options(db.clone(), sync, now))).await;
    commit_run(db.pool(), "test").await.unwrap();
    db.close().await;
    r
}

async fn run(store: &Path, tape: &Path, now: IsoOffsetTimestamp) -> FetchSummary {
    run_at(store, tape, GoogleChatSync::default(), now)
        .await
        .unwrap()
}

async fn count(store: &Path, sql: Sql) -> i64 {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let n = sql.query_scalar().fetch_one(db.pool()).await.unwrap();
    db.close().await;
    n
}

async fn payload(store: &Path, table: &str, id: &str) -> Option<Value> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT json(payload) FROM {table} WHERE id = ?"),
    );
    let got: Option<String> = sql
        .query_scalar()
        .bind(id)
        .fetch_optional(db.pool())
        .await
        .unwrap();
    db.close().await;
    got.map(|s| serde_json::from_str(&s).unwrap())
}

async fn problems(store: &Path) -> Vec<String> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let got = test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    got
}

fn key(space: &str, minute: u64) -> String {
    let name = message_name(space, minute);
    let id = schema_raw::message_id(&name).unwrap().to_string();
    schema_raw::message_key(space, at(minute), &id)
}

async fn members_of(store: &Path, space: &str) -> i64 {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let n = test_sql!("SELECT COUNT(*) FROM members WHERE space = ?")
        .query_scalar()
        .bind(space)
        .fetch_one(db.pool())
        .await
        .unwrap();
    db.close().await;
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_copies_every_space_and_its_files() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let tape = World::before().tape(d.path(), "before");
    let s = run(&store, &tape, world::now()).await;

    assert_eq!((s.spaces, s.walked), (3, 3), "{s:?}");
    assert_eq!(s.messages, BRIDGE_MESSAGES + 2 + 1, "{s:?}");
    assert_eq!(s.files, 1, "{s:?}");
    assert_eq!(problems(&store).await, [] as [&str; 0]);

    let me = payload(&store, "account", PICARDS_SIGN_IN)
        .await
        .expect("the account");
    assert_eq!(me, json!({"latchkey_account": PICARDS_SIGN_IN}));

    let m = payload(&store, "messages", &key(BRIDGE, 0)).await.unwrap();
    assert_eq!(m["sender"], json!({"name": RIKER, "type": "HUMAN"}));
    let riker = payload(&store, "users", RIKER).await.unwrap();
    assert_eq!(riker["displayName"], "William Riker");
    assert_eq!(members_of(&store, BRIDGE).await, 3);
    let held = count(
        &store,
        test_sql!("SELECT COUNT(*) FROM google_chat_attachments WHERE blake3 IS NOT NULL"),
    );
    assert_eq!(held.await, 1, "the upload, and no edge for the Drive file");
    let edges = count(
        &store,
        test_sql!("SELECT COUNT(*) FROM google_chat_attachments"),
    );
    assert_eq!(edges.await, 1);
    let feeds = count(
        &store,
        test_sql!("SELECT COUNT(DISTINCT scope) FROM coverage WHERE scope LIKE 'events:%'"),
    );
    assert_eq!(
        feeds.await,
        3,
        "each space's changes start from its first read"
    );
}

/// A direct message with a deleted account: its messages read, from
/// "Deleted User", and it refuses its members without a problem.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_message_with_a_deleted_account_keeps_its_messages() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let tape = World::before().tape(d.path(), "before");
    run(&store, &tape, world::now()).await;
    let m = payload(&store, "messages", &key(YAR_DM, 500))
        .await
        .unwrap();
    assert_eq!(m["text"], "Security drill at 0800, Captain.");
    assert_eq!(m["sender"]["name"], YAR);
    let yar = payload(&store, "users", YAR).await.unwrap();
    assert_eq!(yar["displayName"], "Deleted User");
    assert_eq!(members_of(&store, YAR_DM).await, 0);
    assert_eq!(problems(&store).await, [] as [&str; 0]);

    // A day on, its change feed refuses too, and its newest messages are
    // read again instead, still without a problem.
    let s = run(&store, &World::after().tape(d.path(), "after"), later()).await;
    assert_eq!(problems(&store).await, [] as [&str; 0], "{s:?}");
    assert!(payload(&store, "messages", &key(YAR_DM, 500))
        .await
        .is_some());
}

/// A direct message the other person has not joined listed only the
/// account, since Google lists an invited member only when asked, so it
/// was named after the account alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_is_invited_and_has_not_joined_is_copied() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let mut w = World::before();
    let mut data = member(RIKER_DM, DATA);
    data["state"] = json!("INVITED");
    w.value["members"][RIKER_DM]
        .as_array_mut()
        .unwrap()
        .push(data);
    run(&store, &w.tape(d.path(), "invited"), world::now()).await;
    let id = format!("{RIKER_DM}/members/{}", DATA.trim_start_matches("users/"));
    let data = payload(&store, "members", &id)
        .await
        .expect("the invited membership");
    assert_eq!(data["state"], "INVITED");
    assert_eq!(members_of(&store, RIKER_DM).await, 3);
}

/// Nothing new: the spaces are listed, and nothing else is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_sync_with_nothing_new_only_lists() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let tape = World::before().tape(d.path(), "before");
    run(&store, &tape, world::now()).await;
    let s = run(&store, &tape, world::now()).await;
    assert_eq!((s.walked, s.messages, s.requests), (0, 0, 1), "{s:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_sync_reads_what_is_new_and_the_changes_from_the_feed() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(
        &store,
        &World::before().tape(d.path(), "before"),
        world::now(),
    )
    .await;
    let tape = World::after().tape(d.path(), "after");
    let s = run(&store, &tape, later()).await;

    assert_eq!(s.pruned, 1, "{s:?}");
    assert_eq!(payload(&store, "messages", &key(BRIDGE, 225)).await, None);
    let edited = payload(&store, "messages", &key(BRIDGE, 220))
        .await
        .unwrap();
    assert_eq!(edited["text"], "Log entry 220, corrected.");
    let reacted = payload(&store, "messages", &key(BRIDGE, 10)).await.unwrap();
    assert_eq!(reacted["emojiReactionSummaries"][0]["reactionCount"], 2);
    let newest = 31 * 24 * 60 + 720;
    assert!(payload(&store, "messages", &key(BRIDGE, newest))
        .await
        .is_some());
    assert_eq!(members_of(&store, BRIDGE).await, 4, "Data joined");
    assert_eq!(problems(&store).await, [] as [&str; 0]);

    // An hour later, nothing is due.
    let soon = datalib_time::parse_with_assumed_utc("2364-06-02T01:00:00Z").unwrap();
    let s = run(&store, &tape, soon).await;
    assert_eq!((s.walked, s.events, s.requests), (0, 0, 1), "{s:?}");
}

/// Last read further back than the feed reaches: the space's messages
/// from a week before that are read again, and one not returned was
/// deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_feed_out_of_reach_is_read_as_messages_instead() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    // The deleted message is older than the space's newest, which a
    // re-read reads whatever its window.
    let (recent, newer) = (29 * 24 * 60, 30 * 24 * 60 + 720);
    let mut w = World::before();
    let bridge = w.value["messages"][BRIDGE].as_array_mut().unwrap();
    bridge.push(message(BRIDGE, recent, RIKER, "Shields up."));
    bridge.push(message(BRIDGE, newer, TROI, "Red alert."));
    w.value["spaces"][0]["lastActiveTime"] = json!(stamp(at(newer)));
    run(&store, &w.tape(d.path(), "before"), world::now()).await;
    assert!(payload(&store, "messages", &key(BRIDGE, recent))
        .await
        .is_some());

    let bridge = w.value["messages"][BRIDGE].as_array_mut().unwrap();
    bridge.retain(|m| m["text"] != "Shields up.");
    let tape = w.tape(d.path(), "month");
    let month = datalib_time::parse_with_assumed_utc("2364-07-01T00:00:00Z").unwrap();
    let s = run(&store, &tape, month).await;
    assert_eq!((s.events, s.pruned), (0, 1), "{s:?}");
    assert_eq!(
        payload(&store, "messages", &key(BRIDGE, recent)).await,
        None
    );
    assert_eq!(problems(&store).await, [] as [&str; 0]);
}

/// With no Chat app in the OAuth client's project, no feed answers: one
/// warning says how to mend it, and each space's newest messages are
/// read again instead, which finds what was made since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_chat_app_the_newest_messages_are_read_again() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(
        &store,
        &World::before().tape(d.path(), "before"),
        world::now(),
    )
    .await;
    let mut w = World::after();
    for feed in w.value["feeds"].as_array_mut().unwrap() {
        feed["no_chat_app"] = json!(true);
    }
    let s = run(&store, &w.tape(d.path(), "no_app"), later()).await;
    let found = problems(&store).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("changes"), "{found:?}");
    let newest = 31 * 24 * 60 + 720;
    assert!(payload(&store, "messages", &key(BRIDGE, newest))
        .await
        .is_some());
    assert_eq!(s.events, 0, "{s:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spaces_not_named_are_not_copied() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let tape = World::before().tape(d.path(), "before");
    let sync = GoogleChatSync {
        spaces: Some(vec!["bridge officers".into(), "Ten Forward".into()]),
        ..Default::default()
    };
    let s = run_at(&store, &tape, sync, world::now()).await.unwrap();
    assert_eq!(s.spaces, 1, "{s:?}");
    assert_eq!(payload(&store, "spaces", RIKER_DM).await, None);
    let found = problems(&store).await;
    assert_eq!(found.len(), 1, "Ten Forward: {found:?}");
}

/// A file over the limit is a warning on it, and is fetched once the
/// limit is raised.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_over_the_limit_waits_for_a_higher_one() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let tape = World::before().tape(d.path(), "before");
    for (limit, files, rows) in [(Some(5), 0, 1), (None, 1, 0)] {
        let db = RawDb::open(&db_path_for(&store)).await.unwrap();
        let opts = ingest::FetchOptions {
            size_limit: datalib_etl_web::owed_files::SizeLimit::bytes(limit),
            ..options(db.clone(), GoogleChatSync::default(), world::now())
        };
        let s = playback::scope(&tape, ingest::fetch(opts)).await.unwrap();
        commit_run(db.pool(), "test").await.unwrap();
        db.close().await;
        assert_eq!(s.files, files, "{limit:?}");
        assert_eq!(problems(&store).await.len(), rows, "{limit:?}");
    }
}

/// A store made before the account table: the first rung makes it, and
/// the members' listing ages are kept, where an open making it would
/// have cleared them and listed every space's members again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_rung_makes_the_account_table_and_keeps_the_cursors() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let path = db_path_for(&store);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let ddl: Vec<String> = schema_raw::full_ddl()
            .into_iter()
            .filter(|sql| !sql.contains(schema_raw::ACCOUNT))
            .collect();
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let pool = datalib_etl::doltlite_raw::open(&path, &ddl).await.unwrap();
        ingest::db::SWEEPS
            .record(&pool, &format!("members:{BRIDGE}"), &world::now())
            .await
            .unwrap();
        commit_run(&pool, "before the account").await.unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&path).await.unwrap();
    let age = ingest::db::SWEEPS
        .age(db.pool(), &format!("members:{BRIDGE}"), &world::now())
        .await
        .unwrap();
    assert_eq!(age.map(|a| a.num_seconds()), Some(0), "the cursor is kept");
    let accounts: i64 = test_sql!("SELECT COUNT(*) FROM account")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(accounts, 0);
    db.close().await;
}
