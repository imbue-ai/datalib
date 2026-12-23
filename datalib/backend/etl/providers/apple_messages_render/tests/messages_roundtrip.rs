//! The fixture `chat.db`, mirrored the way the ingest step mirrors it and
//! rendered the way the render step renders it. What is Messages-shaped
//! and so covered nowhere else: bodies read out of `attributedBody`,
//! tapbacks folded onto their messages and unfolded by a removal, the
//! join tables keyed on their UNIQUE pair, `skip_churn` making an
//! untouched database no commit at all, and the newest message read out
//! of `chat.db-wal`, where Messages leaves it.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::Result;
use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl_apple_messages::processor::mirror_options;
use datalib_etl_apple_messages_config::AppleMessagesConfig;
use datalib_etl_apple_messages_render::render::{chat_uuid, render, Dropped, Rendered};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{RawRange, RenderUnit};
use datalib_etl_render::pages::PageSize;
use datalib_etl_render::section::join;
use datalib_etl_sqlite_mirror::mirror;
use datalib_schema::edges::EdgeKind;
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
        let pool = mirror::open_mirror(&dr::db_path_for(&self.raw)).await?;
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

    /// One render pass: the documents it emitted, the chats it named
    /// with nothing (gone), and what it consumed and dropped.
    async fn render(&self, cursor: Option<&str>) -> (Vec<RenderedDocument>, Vec<String>, Rendered) {
        self.render_in_pages(cursor, PageSize::DEFAULT).await
    }

    async fn render_in_pages(
        &self,
        cursor: Option<&str>,
        size: PageSize,
    ) -> (Vec<RenderedDocument>, Vec<String>, Rendered) {
        let (raw, cursor) = (self.raw.clone(), cursor.map(str::to_string));
        tokio::task::spawn_blocking(move || {
            let stale = HashSet::new();
            let range = RawRange {
                cursor: cursor.as_deref(),
                pin: None,
                stale: Some(&stale),
            };
            let mut docs = Vec::new();
            let mut units: Vec<RenderUnit> = Vec::new();
            let rendered = render(
                &raw,
                "messages",
                &Progress::noop(),
                range,
                size,
                &mut |md: RenderedDocument| {
                    docs.push(md);
                    Ok(())
                },
                &mut |page: &[RenderUnit]| {
                    units.extend_from_slice(page);
                    Ok(())
                },
            )
            .expect("render");
            let written: HashSet<&str> = units
                .iter()
                .filter(|b| !b.inputs.is_empty())
                .map(|b| b.key.as_str())
                .collect();
            let gone: Vec<String> = units
                .iter()
                .filter(|b| b.inputs.is_empty() && !written.contains(b.key.as_str()))
                .map(|b| b.key.clone())
                .collect();
            (docs, gone, rendered)
        })
        .await
        .expect("render joined")
    }

    /// The `ROWID`s of `chat.db`'s rows that `sql` selects.
    async fn ids(&self, sql: &'static str) -> Result<Vec<i64>> {
        let pool = mirror::open_sqlite(&self.db, false).await?;
        let rows: Vec<i64> = Sql::dynamic(test_sql_id!(), sql)
            .query_scalar()
            .fetch_all(&pool)
            .await?;
        pool.close().await;
        Ok(rows)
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

/// Every page rendered for one chat, concatenated.
fn pages(docs: &[RenderedDocument], chat_guid: &str) -> String {
    let mut out = String::new();
    for doc in docs
        .iter()
        .filter(|d| d.render_unit_key.as_deref() == Some(chat_guid))
    {
        out.push_str(&doc.markdown());
    }
    assert!(!out.is_empty(), "no document for {chat_guid}");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bodies_tapbacks_and_attachments_render() -> Result<()> {
    let fx = Fixture::new();
    let first = fx.ingest().await?.expect("first ingest commits");

    let (docs, gone, rendered) = fx.render(None).await;
    assert!(gone.is_empty());
    assert_eq!(rendered.new_head.as_deref(), Some(first.as_str()));
    assert_eq!(
        rendered.dropped,
        vec![],
        "every fixture message is in a chat"
    );
    // One document a chat.
    assert_eq!(
        docs.len(),
        2,
        "{:?}",
        docs.iter().map(|d| &d.document_uuid).collect::<Vec<_>>()
    );

    let riker = pages(&docs, RIKER);
    for body in [
        "Captain, the away team is ready.", // from attributedBody
        "Make it so.",                      // from the legacy `text` column
        "IMG_1701.jpeg",                    // the attachment, by name
        "❤️",                               // Picard's tapback on it
        "Number One, you have the bridge.", // a mutable attributedBody
        "👍",                               // Riker's tapback on it
    ] {
        assert!(
            riker.contains(body),
            "Riker's page lacks {body:?}:\n{riker}"
        );
    }
    let problems: Vec<_> = docs.iter().flat_map(|d| &d.problems).collect();
    assert!(problems.is_empty(), "{problems:?}");
    let bridge = pages(&docs, BRIDGE);
    assert!(
        bridge.contains("You named the group “Bridge crew”"),
        "{bridge}"
    );
    // Troi's tapback is all she sends here: a row of the bridge crew's
    // document names her as a reactor.
    assert!(
        docs.iter()
            .filter(|d| d.render_unit_key.as_deref() == Some(BRIDGE))
            .flat_map(|d| &d.rows)
            .flat_map(|r| r.people().unwrap())
            .any(
                |p| p.role == datalib_schema::row_people::PersonRole::Reacted
                    && p.handle.as_deref() == Some("tel:+14155550199")
            ),
        "the tapback's sender is named in the document"
    );
    assert!(
        !bridge.contains("👍"),
        "a removed tapback must not render:\n{bridge}"
    );

    let items: Vec<_> = docs
        .iter()
        .flat_map(|d| d.rows.iter())
        .filter(|r| r.kind == "Messages Message")
        .collect();
    assert_eq!(items.len(), 9, "nine messages, no tapback rows among them");
    let picture = items
        .iter()
        .find(|r| r.upstream_id.as_deref() == Some("A1B2C3D4-0003-4000-8000-000000000003"))
        .expect("the attachment message");
    assert!(
        !picture.preview.contains('\u{fffc}'),
        "U+FFFC is not text: {:?}",
        picture.preview
    );
    // Every message someone else sent is to the account (`to:me`); the
    // account's own are not.
    let mut mine_and_theirs = (0, 0);
    for row in &items {
        let to_me = row
            .people()
            .unwrap()
            .iter()
            .any(|p| p.role.as_str() == "to" && p.handle.as_deref() == Some("me:self"));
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

/// Marking a message unread in Messages re-renders its chat with the
/// message marked, and reading it takes the mark away again. The
/// fixture has every message read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn marking_a_message_unread_and_read_again_rerenders_its_chat() -> Result<()> {
    let fx = Fixture::new();
    let first = fx.ingest().await?.expect("first ingest commits");
    let (docs, _, _) = fx.render(None).await;
    assert!(!pages(&docs, BRIDGE).contains("unread"));

    fx.edit(&["UPDATE message SET is_read = 0 WHERE ROWID = 5"])
        .await?;
    let second = fx.ingest().await?.expect("a read flag commits");
    let (docs, _, _) = fx.render(Some(&first)).await;
    assert_eq!(docs.len(), 1, "only the bridge crew's chat moved");
    let bridge = pages(&docs, BRIDGE);
    assert_eq!(
        bridge
            .matches("msg--apple_messages msg--chat unread")
            .count(),
        1,
        "{bridge}"
    );

    // Picard's own messages never render unread, whatever the flag says.
    fx.edit(&["UPDATE message SET is_read = 0 WHERE ROWID = 6"])
        .await?;
    fx.edit(&["UPDATE message SET is_read = 1 WHERE ROWID = 5"])
        .await?;
    fx.ingest().await?.expect("the flags commit");
    let (docs, _, _) = fx.render(Some(&second)).await;
    assert!(!pages(&docs, BRIDGE).contains("unread"));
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
    let (docs, _, _) = fx.render(None).await;
    let bridge = pages(&docs, BRIDGE);
    assert!(bridge.contains(IN_WAL), "{bridge}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_run_renders_only_what_moved() -> Result<()> {
    let fx = Fixture::new();
    let first = fx.ingest().await?.expect("first ingest commits");
    let (docs, _, _) = fx.render(None).await;
    assert_eq!(docs.len(), 2);

    // Nothing happened, and the daemons' bookkeeping does not count.
    fx.edit(&[
        "UPDATE kvtable SET value = X'02' WHERE key = 'chatVersion'",
        "UPDATE message SET index_state = 1",
    ])
    .await?;
    assert_eq!(fx.ingest().await?, None, "churn alone must not commit");
    let (docs, gone, _) = fx.render(Some(&first)).await;
    assert!(docs.is_empty() && gone.is_empty(), "{docs:?} {gone:?}");

    // Data answers his own question: one chat moves.
    fx.edit(&[
        "INSERT INTO message (ROWID, guid, text, handle_id, date, is_from_me) \
         VALUES (11, 'A1B2C3D4-0011-4000-8000-000000000011', 'Recalibrating now.', 2, \
                 797075760000000000, 0)",
        "INSERT INTO chat_message_join (chat_id, message_id, message_date) \
         VALUES (2, 11, 797075760000000000)",
    ])
    .await?;
    let second = fx.ingest().await?.expect("a new message commits");
    let (docs, gone, rendered) = fx.render(Some(&first)).await;
    assert_eq!(rendered.new_head.as_deref(), Some(second.as_str()));
    assert!(gone.is_empty());
    assert_eq!(
        docs.len(),
        1,
        "{:?}",
        docs.iter().map(|d| &d.document_uuid).collect::<Vec<_>>()
    );
    assert_eq!(docs[0].render_unit_key.as_deref(), Some(BRIDGE));
    assert!(pages(&docs, BRIDGE).contains("Recalibrating now."));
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

/// A store the mirror has never filled — the `--prepare` run opened it, or
/// a download that then could not read `chat.db` — renders nothing and
/// consumes no commit, and the first mirror into it renders as a cold
/// start (#1251).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_the_mirror_never_filled_renders_nothing() -> Result<()> {
    let fx = Fixture::new();
    datalib_etl_apple_messages::processor::migrate(&fx.raw).await?;

    let (docs, gone, rendered) = fx.render(None).await;
    assert!(docs.is_empty() && gone.is_empty(), "{docs:?} {gone:?}");
    assert_eq!(rendered.new_head, None);

    fx.ingest().await?.expect("first ingest commits");
    let (docs, _, _) = fx.render(None).await;
    assert_eq!(docs.len(), 2);
    Ok(())
}

/// A message no chat holds is reported as a problem, not only as a debug
/// log line, and says which of the two ways it got there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_in_no_chat_is_reported() -> Result<()> {
    let fx = Fixture::new();
    let joins = fx
        .ids("SELECT message_id FROM chat_message_join ORDER BY message_id")
        .await?;
    let (unjoined, misjoined) = (joins[0], joins[1]);
    let no_such_chat = fx.ids("SELECT max(ROWID) + 100 FROM chat").await?[0];
    fx.edit(&[
        // chat.db declares the join's foreign key; only a damaged copy
        // gets past it.
        "PRAGMA foreign_keys = OFF",
        &format!("DELETE FROM chat_message_join WHERE message_id = {unjoined}"),
        &format!(
            "UPDATE chat_message_join SET chat_id = {no_such_chat} WHERE message_id = {misjoined}"
        ),
    ])
    .await?;
    fx.ingest().await?.expect("ingest commits");

    let (_, _, mut rendered) = fx.render(None).await;
    rendered.dropped.sort_by_key(|d| d.rowid);
    assert_eq!(
        rendered.dropped,
        vec![
            Dropped {
                rowid: unjoined,
                missing_chat: None,
            },
            Dropped {
                rowid: misjoined,
                missing_chat: Some(no_such_chat),
            },
        ]
    );
    assert_eq!(
        rendered.dropped[0].entity_id(),
        format!("message:{unjoined}")
    );
    Ok(())
}

/// Riker's chat spans two months. It is one document, keyed on the chat
/// itself, not one document a month minted from its month.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_spanning_two_months_is_one_document() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?.expect("first ingest commits");
    let (docs, _, _) = fx.render(None).await;
    let riker = chat_uuid("messages", RIKER);
    let riker_docs: Vec<_> = docs
        .iter()
        .filter(|d| d.render_unit_key.as_deref() == Some(RIKER))
        .collect();
    assert_eq!(riker_docs.len(), 1);
    assert_eq!(riker_docs[0].document_uuid, riker);
    let page = join(&riker_docs[0].sections);
    assert!(page.contains("Make it so."), "April's message: {page}");
    assert!(
        page.contains("Captain's log, supplemental."),
        "May's: {page}"
    );
    Ok(())
}

/// An inline reply names the first message of its thread in
/// `thread_originator_guid`; that is a reply edge between the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inline_reply_is_a_reply_edge_to_its_threads_first_message() -> Result<()> {
    const READY: &str = "A1B2C3D4-0001-4000-8000-000000000001";
    const MAKE_IT_SO: &str = "A1B2C3D4-0002-4000-8000-000000000002";
    let fx = Fixture::new();
    fx.edit(&[&format!(
        "UPDATE message SET thread_originator_guid = '{READY}' WHERE guid = '{MAKE_IT_SO}'"
    )])
    .await?;
    fx.ingest().await?.expect("first ingest commits");
    let (docs, _, _) = fx.render(None).await;
    let riker = chat_uuid("messages", RIKER);
    let doc = docs
        .iter()
        .find(|d| d.document_uuid == riker)
        .expect("Riker's chat");
    let uuid_of = |guid: &str| {
        doc.rows
            .iter()
            .find(|r| r.upstream_id.as_deref() == Some(guid))
            .map(|r| r.uuid.clone())
            .unwrap_or_else(|| panic!("no row for {guid}"))
    };
    let replies: Vec<_> = doc
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::ReplyTo.as_i64())
        .map(|e| (e.src_anchor_uuid.clone(), e.dst_anchor_uuid.clone()))
        .collect();
    assert_eq!(
        replies,
        [(Some(uuid_of(MAKE_IT_SO)), Some(uuid_of(READY)))],
        "{:?}",
        doc.edges
    );
    Ok(())
}

const BRIDGE_MESSAGES: &str = "SELECT message_id FROM chat_message_join WHERE chat_id = 2";

/// A pass that re-renders one chat reads that chat's messages and no
/// other's, so what it holds follows what changed rather than the whole
/// database. Reading every message and then narrowing, as the render
/// once did, reads Riker's too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_narrowed_pass_reads_only_the_messages_of_the_chats_it_renders() -> Result<()> {
    let fx = Fixture::new();
    let first = fx.ingest().await?.expect("first ingest commits");
    fx.edit(&["UPDATE message SET is_read = 0 WHERE ROWID = 5"])
        .await?;
    fx.ingest().await?.expect("a read flag commits");
    let bridge = fx.ids(BRIDGE_MESSAGES).await?.len() as u64;
    let all = fx.ids("SELECT ROWID FROM message").await?.len() as u64;
    assert!(bridge > 0 && bridge < all, "{bridge} of {all}");

    let recording = datalib_sql_work::record_under(&fx.raw);
    let (docs, _, _) = fx.render(Some(&first)).await;
    let ran = recording.take();
    assert_eq!(docs.len(), 1, "only the bridge crew's chat moved");
    let bodies_read: u64 = ran
        .iter()
        .filter(|r| r.sql.contains("attributedBody"))
        .map(|r| r.work.rows)
        .sum();
    assert_eq!(bodies_read, bridge, "{ran:#?}");
    Ok(())
}

/// Each document by its uuid, with everything it holds.
fn by_document(docs: &[RenderedDocument]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = docs
        .iter()
        .map(|d| (d.document_uuid.clone(), format!("{:?}", d)))
        .collect();
    out.sort();
    out
}

/// Rendered a chat a page, the documents are the ones a single page
/// renders.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_a_page_renders_what_one_page_does() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?.expect("first ingest commits");
    let (whole, _, _) = fx.render(None).await;
    let one_chat = PageSize {
        render_units: 1,
        ..PageSize::DEFAULT
    };
    let (paged, _, _) = fx.render_in_pages(None, one_chat).await;
    assert_eq!(whole.len(), 2);
    assert_eq!(by_document(&paged), by_document(&whole));
    Ok(())
}

/// A message a damaged `chat.db` joins to two chats is the later chat's,
/// once, even when the two are on different pages: one item cannot be in
/// two documents.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_in_two_chats_renders_once_in_the_later() -> Result<()> {
    const READY: &str = "Captain, the away team is ready.";
    let fx = Fixture::new();
    fx.edit(&[
        "INSERT INTO chat_message_join (chat_id, message_id, message_date) VALUES (2, 1, 0)",
    ])
    .await?;
    fx.ingest().await?.expect("first ingest commits");
    let one_chat = PageSize {
        render_units: 1,
        ..PageSize::DEFAULT
    };
    for size in [PageSize::DEFAULT, one_chat] {
        let (docs, _, rendered) = fx.render_in_pages(None, size).await;
        assert_eq!(rendered.dropped, vec![]);
        assert!(!pages(&docs, RIKER).contains(READY), "{size:?}");
        assert!(pages(&docs, BRIDGE).contains(READY), "{size:?}");
    }
    Ok(())
}
