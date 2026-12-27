//! The fixture `chat.db`, mirrored the way the ingest step mirrors it and
//! rendered the way the render step renders it. What is Messages-shaped
//! and so covered nowhere else: bodies read out of `attributedBody`,
//! tapbacks folded onto their messages and unfolded by a removal, the
//! join tables keyed on their UNIQUE pair, `skip_churn` making an
//! untouched database no commit at all, and the newest message read out
//! of `chat.db-wal`, where Messages leaves it.

use std::path::PathBuf;

use anyhow::Result;
use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl_apple_messages::processor::{mirror_options, open};
use datalib_etl_apple_messages_config::AppleMessagesConfig;
use datalib_etl_apple_messages_render::organize::AppleMessages;
use datalib_etl_apple_messages_render::render::chat_id;
use datalib_etl_organize_replay::{rendered, Followed};
use datalib_etl_sqlite_mirror::mirror;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::row_people::PersonRole;
use datalib_source_common::LocalPath;
use datalib_sql::{test_sql, test_sql_id, Sql};

const RIKER: &str = "iMessage;-;+14155550142";
const BRIDGE: &str = "iMessage;+;chat240603120915";

struct Fixture {
    _dir: tempfile::TempDir,
    messages: PathBuf,
    db: PathBuf,
    raw: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        // Laid out as `~/Library/Messages` is, since the folder is what
        // the wizard writes into the config.
        let messages = dir.path().join("Messages");
        std::fs::create_dir_all(&messages).expect("mkdir Messages");
        let db = messages.join("chat.db");
        stage_writable(&fixture_db(), &db);
        stage_writable(&wal_of(&fixture_db()), &wal_of(&db));
        let raw = dir.path().join("ingest");
        std::fs::create_dir_all(&raw).expect("mkdir ingest");
        Self {
            _dir: dir,
            messages,
            db,
            raw,
        }
    }

    async fn ingest(&self) -> Result<Option<String>> {
        let config = AppleMessagesConfig {
            messages: Some(LocalPath {
                path: self.messages.clone(),
            }),
            ..Default::default()
        };
        let pool = open(&self.raw).await?;
        let stats = mirror::run(&pool, &mirror_options(&config)?, &Progress::noop()).await?;
        let commit = dr::commit_run(&pool, &stats.summary()).await?;
        pool.close().await;
        Ok(commit)
    }

    async fn edit(&self, stmts: &[&str]) -> Result<()> {
        let pool = mirror::open_sqlite(&self.db, false).await?;
        for s in stmts {
            // Test: literal edits written by the test itself.
            Sql::dynamic(test_sql_id!(), *s)
                .query()
                .execute(&pool)
                .await?;
        }
        pool.close().await;
        Ok(())
    }

    /// The nodes made of the store, and kept up with it.
    fn followed(&self) -> Followed<AppleMessages> {
        let source_id = "messages".to_string();
        Followed::new(AppleMessages { source_id }, &self.raw)
    }
}

fn wal_of(db: &std::path::Path) -> PathBuf {
    let mut wal = db.as_os_str().to_os_string();
    wal.push("-wal");
    PathBuf::from(wal)
}

/// A Bazel runfile is read-only and `fs::copy` keeps the mode; the tests
/// play Messages writing to the database.
fn stage_writable(from: &std::path::Path, to: &std::path::Path) {
    std::fs::copy(from, to).unwrap_or_else(|e| panic!("stage {}: {e}", from.display()));
    let mut perms = std::fs::metadata(to).expect("stat").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(to, perms).expect("chmod");
}

fn fixture_db() -> PathBuf {
    let p = PathBuf::from(
        std::env::var("APPLE_MESSAGES_TNG_DB").expect("APPLE_MESSAGES_TNG_DB must be set"),
    );
    assert!(p.exists(), "fixture missing at {}", p.display());
    p
}

fn page(followed: &Followed<AppleMessages>, chat_guid: &str) -> String {
    followed.page(&chat_id("messages", chat_guid).uuid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bodies_tapbacks_and_attachments_render() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?.expect("first ingest commits");
    let source_id = "messages".to_string();
    let found = rendered(&AppleMessages { source_id }, &fx.raw).await?;
    assert_eq!(found.pages.len(), 2, "one document a chat");

    let of = |guid| &found.pages[&chat_id("messages", guid).uuid];
    let riker = of(RIKER);
    for body in [
        "Captain, the away team is ready.", // from attributedBody
        "Make it so.",                      // from the legacy `text` column
        "IMG_1701.jpeg",                    // the attachment, by name
        "❤️",                               // Picard's tapback on it
        "Number One, you have the bridge.", // a mutable attributedBody
        "👍",                               // Riker's tapback on it
        "Captain's log, supplemental.",     // a month later, on the same page
    ] {
        assert!(
            riker.contains(body),
            "Riker's page lacks {body:?}:\n{riker}"
        );
    }
    let bridge = of(BRIDGE);
    assert!(
        bridge.contains("You named the group “Bridge crew”"),
        "{bridge}"
    );
    assert!(
        !bridge.contains("👍"),
        "a removed tapback must not render:\n{bridge}"
    );
    // Troi's tapback is all she sends here: a node of the bridge crew's
    // document names her as a reactor.
    let bridge = Some(chat_id("messages", BRIDGE).uuid);
    let of_bridge = |n: &&DatalibNode| n.document_uuid == bridge;
    let people = found.nodes.iter().filter(of_bridge);
    let mut people = people.flat_map(|n| n.people().unwrap());
    let troi = Some("tel:+14155550199");
    assert!(people.any(|p| p.role == PersonRole::Reacted && p.handle.as_deref() == troi));

    let items = found.nodes.iter().filter(|r| r.kind == "Messages Message");
    let items: Vec<_> = items.collect();
    assert_eq!(items.len(), 9, "nine messages, no tapback among them");
    let picture = found.node("Messages Message", "A1B2C3D4-0003-4000-8000-000000000003");
    assert!(
        !picture.preview.contains('\u{fffc}'),
        "U+FFFC is not text: {:?}",
        picture.preview
    );
    // Every message someone else sent is to the account (`to:me`); the
    // account's own are not.
    let mut mine_and_theirs = (0, 0);
    for row in &items {
        let people = row.people().unwrap();
        let mut to = people.iter().filter(|p| p.role == PersonRole::To);
        let to_me = to.any(|p| p.handle.as_deref() == Some("me:self"));
        let sent_by_me = row.author.as_deref() == Some("Me");
        assert_eq!(to_me, !sent_by_me, "{:?}", row.upstream_id);
        match sent_by_me {
            true => mine_and_theirs.0 += 1,
            false => mine_and_theirs.1 += 1,
        }
    }
    assert!(
        mine_and_theirs.0 > 0 && mine_and_theirs.1 > 0,
        "{mine_and_theirs:?}"
    );
    Ok(())
}

/// The fixture has every message read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_unread_until_it_is_read() -> Result<()> {
    let fx = Fixture::new();
    let nodes = fx.followed();
    let unread = || {
        let bridge = page(&nodes, BRIDGE);
        bridge.matches("msg--chat unread").count()
    };
    fx.ingest().await?.expect("first ingest commits");
    nodes.catch_up().await;
    assert_eq!(unread(), 0);

    fx.edit(&["UPDATE message SET is_read = 0 WHERE ROWID = 5"])
        .await?;
    fx.ingest().await?.expect("a read flag commits");
    nodes.catch_up().await;
    assert_eq!(unread(), 1);

    // Picard's own messages are never unread, whatever the flag says.
    fx.edit(&[
        "UPDATE message SET is_read = 0 WHERE ROWID = 6",
        "UPDATE message SET is_read = 1 WHERE ROWID = 5",
    ])
    .await?;
    fx.ingest().await?.expect("the flags commit");
    nodes.catch_up().await;
    assert_eq!(unread(), 0);
    Ok(())
}

/// The newest message is only in `chat.db-wal`, as Messages leaves it
/// while running. It reaches the page: a mirror that read `chat.db` alone
/// would drop it without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_newest_message_is_read_out_of_the_wal() -> Result<()> {
    const IN_WAL: &str = "Sensor recalibration complete, Captain.";

    // The fixture really does keep it out of the main file.
    let bare = tempfile::tempdir()?;
    let main_only = bare.path().join("chat.db");
    stage_writable(&fixture_db(), &main_only);
    let pool = mirror::open_sqlite(&main_only, false).await?;
    let without_wal: i64 = test_sql!("SELECT COUNT(*) FROM message WHERE ROWID = 12")
        .query_scalar()
        .fetch_one(&pool)
        .await?;
    pool.close().await;
    assert_eq!(without_wal, 0, "rowid 12 must be in the WAL alone");

    let fx = Fixture::new();
    fx.ingest().await?.expect("first ingest commits");
    let nodes = fx.followed();
    nodes.catch_up().await;
    let bridge = page(&nodes, BRIDGE);
    assert!(bridge.contains(IN_WAL), "{bridge}");
    Ok(())
}

/// The daemons' own bookkeeping is no change. A message, a chat's name, a
/// member and a tapback withdrawn each reach their nodes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_changes_in_messages_reaches_its_nodes() -> Result<()> {
    let fx = Fixture::new();
    let nodes = fx.followed();
    fx.ingest().await?.expect("first ingest commits");
    nodes.catch_up().await;

    fx.edit(&[
        "UPDATE kvtable SET value = X'02' WHERE key = 'chatVersion'",
        "UPDATE message SET index_state = 1",
    ])
    .await?;
    assert_eq!(fx.ingest().await?, None, "churn alone must not commit");

    // Data answers his own question.
    fx.edit(&[
        "INSERT INTO message (ROWID, guid, text, handle_id, date, is_from_me) \
         VALUES (11, 'A1B2C3D4-0011-4000-8000-000000000011', 'Recalibrating now.', 2, \
                 797075760000000000, 0)",
        "INSERT INTO chat_message_join (chat_id, message_id, message_date) \
         VALUES (2, 11, 797075760000000000)",
    ])
    .await?;
    fx.ingest().await?.expect("a new message commits");
    nodes.catch_up().await;
    assert!(page(&nodes, BRIDGE).contains("Recalibrating now."));

    // Riker takes back the thumb he put on Picard's message.
    let thumb = "associated_message_type = 2001 \
                 AND ROWID IN (SELECT message_id FROM chat_message_join WHERE chat_id = 1)";
    assert!(page(&nodes, RIKER).contains("👍"));
    fx.edit(&[
        &format!(
            "INSERT INTO message (ROWID, guid, handle_id, date, is_from_me, \
                                  associated_message_guid, associated_message_type) \
             SELECT 99, 'A1B2C3D4-0099-4000-8000-000000000099', handle_id, date + 1, 0, \
                    associated_message_guid, 3001 FROM message WHERE {thumb}"
        ),
        "INSERT INTO chat_message_join (chat_id, message_id, message_date) VALUES (1, 99, 0)",
        "UPDATE chat SET display_name = 'Senior staff' WHERE ROWID = 2",
    ])
    .await?;
    fx.ingest().await?.expect("a tapback commits");
    let tree = nodes.catch_up().await;
    assert!(!page(&nodes, RIKER).contains("👍"));
    assert!(tree.contains("Messages Chat Senior staff"), "{tree:?}");
    Ok(())
}

/// Messages names the message a tapback is on in three ways.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tapback_finds_its_message_however_it_names_it() -> Result<()> {
    let fx = Fixture::new();
    let nodes = fx.followed();
    for before in ["p:0/", "p:1/", "bp:", ""] {
        fx.edit(&[&format!(
            "UPDATE message SET associated_message_guid = \
                 '{before}' || substr(associated_message_guid, -36) \
             WHERE associated_message_type = 2001"
        )])
        .await?;
        fx.ingest().await?;
        nodes.catch_up().await;
        assert!(page(&nodes, RIKER).contains("👍"), "{before:?}");
    }
    Ok(())
}

/// Two join tables are declared `UNIQUE` but not `PRIMARY KEY`; the
/// mirror keys them on that pair, so `dolt_diff` names their rows rather
/// than diffing them by position.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_join_tables_are_keyed_on_their_unique_pair() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?.expect("first ingest commits");
    let pool = mirror::open_sqlite(&dr::db_path_for(&fx.raw), false).await?;
    for (table, key) in [
        ("chat_handle_join", ["chat_id", "handle_id"]),
        ("message_attachment_join", ["message_id", "attachment_id"]),
    ] {
        let got: Vec<String> =
            test_sql!("SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk")
                .query_scalar()
                .bind(table)
                .fetch_all(&pool)
                .await?;
        assert_eq!(got, key, "{table}");
    }
    pool.close().await;
    Ok(())
}

/// A store the mirror has never filled holds nothing: the `--prepare` run
/// opened it, or a download that then could not read `chat.db` (#1251). The
/// first mirror into it is read whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_the_mirror_never_filled_holds_nothing() -> Result<()> {
    let fx = Fixture::new();
    datalib_etl_apple_messages::processor::migrate(&fx.raw).await?;
    let nodes = fx.followed();
    assert!(nodes.catch_up().await.is_empty());

    fx.ingest().await?.expect("first ingest commits");
    nodes.catch_up().await;
    assert!(page(&nodes, RIKER).contains("Make it so."));
    Ok(())
}

/// A message no chat holds is a problem that says which of the two ways it
/// got there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_in_no_chat_is_reported() -> Result<()> {
    let fx = Fixture::new();
    fx.edit(&[
        // chat.db declares the join's foreign key; only a damaged copy
        // gets past it.
        "PRAGMA foreign_keys = OFF",
        "DELETE FROM chat_message_join WHERE message_id = 1",
        "UPDATE chat_message_join SET chat_id = 102 WHERE message_id = 2",
    ])
    .await?;
    fx.ingest().await?.expect("ingest commits");
    let nodes = fx.followed();
    nodes.catch_up().await;
    let found = nodes.problems().await;
    let lost = ["no_identity of message:1", "no_identity of message:2"];
    assert_eq!(found, lost.map(String::from).into());
    Ok(())
}

/// An inline reply names the first message of its thread in
/// `thread_originator_guid`; that is a reply edge between the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inline_reply_is_a_reply_to_its_threads_first_message() -> Result<()> {
    let fx = Fixture::new();
    fx.edit(&[
        "UPDATE message SET thread_originator_guid = 'A1B2C3D4-0001-4000-8000-000000000001' \
         WHERE guid = 'A1B2C3D4-0002-4000-8000-000000000002'",
    ])
    .await?;
    fx.ingest().await?.expect("first ingest commits");
    let nodes = fx.followed();
    nodes.catch_up().await;
    let reply = "Make it so. -> Captain, the away team is ready.";
    assert_eq!(nodes.replies().await, [reply.to_string()].into());
    Ok(())
}

/// A message a damaged `chat.db` joins to two chats is the later chat's,
/// once: a node cannot be in two documents.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_in_two_chats_is_in_the_later() -> Result<()> {
    const READY: &str = "Captain, the away team is ready.";
    let fx = Fixture::new();
    fx.ingest().await?.expect("first ingest commits");
    let nodes = fx.followed();
    nodes.catch_up().await;
    assert!(page(&nodes, RIKER).contains(READY));
    fx.edit(&[
        "INSERT INTO chat_message_join (chat_id, message_id, message_date) VALUES (2, 1, 0)",
    ])
    .await?;
    fx.ingest().await?.expect("the join commits");
    nodes.catch_up().await;
    assert_eq!(nodes.problems().await, [].into());
    assert!(!page(&nodes, RIKER).contains(READY));
    assert!(page(&nodes, BRIDGE).contains(READY));
    Ok(())
}
