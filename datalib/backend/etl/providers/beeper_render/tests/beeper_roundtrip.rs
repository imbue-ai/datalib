//! The TNG fixture mirrored the way the ingest step mirrors it, and the
//! nodes made of it: after each change to the app's cache they are the ones
//! a run from nothing makes (`Followed`), and a cache read again commits
//! only what changed.

use std::path::{Path, PathBuf};

use anyhow::Result;
use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems;
use datalib_etl::stop::StopFlag;
use datalib_etl_beeper::ingest::{self, RawDb};
use datalib_etl_beeper_render::{ids, organize::Beeper};
use datalib_etl_organize_replay::{rendered, Followed, Rendered};
use datalib_etl_sqlite_mirror::mirror;
use datalib_sql::{test_sql, test_sql_id, Sql};

const DATA_IMAGE: &str = "$tng-data-003:ba_TNG.local-signal.localhost";
const SCHEMATIC: &str = "media/localhostlocal-signal/TNGART01";

struct Fixture {
    _dir: tempfile::TempDir,
    beeper: PathBuf,
    raw: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let beeper = dir.path().join("BeeperTexts");
        let staged = PathBuf::from(std::env::var("BEEPER_TNG_INDEX_DB").expect("set by BUILD"));
        copy_tree(staged.parent().expect("index.db's directory"), &beeper);
        let raw = dir.path().join("ingest");
        std::fs::create_dir_all(&raw).expect("mkdir ingest");
        Self {
            _dir: dir,
            beeper,
            raw,
        }
    }

    /// One download and its seal: the commit, `None` when nothing changed
    /// but the run's own `sync_runs` row.
    async fn ingest(&self) -> Result<Option<String>> {
        let db = RawDb::open(&dr::db_path_for(&self.raw)).await?;
        let before = dr::head_commit(db.pool()).await?;
        let store = &db;
        let fetched = run_problems::collecting(
            db.pool(),
            &StopFlag::new(),
            &datalib_time::IsoOffsetTimestamp::now_local(),
            |found| async move {
                ingest::fetch(&self.beeper, store, true, &Progress::noop(), &found).await
            },
        )
        .await;
        let moved = match fetched {
            Ok(_) => moved_beyond_its_run(&db, before).await,
            Err(e) => Err(e),
        };
        db.close().await;
        moved
    }

    fn source(&self, networks: Option<&[&str]>) -> Beeper {
        let named = |all: &[&str]| all.iter().map(|n| n.to_string()).collect();
        Beeper {
            source_id: "tng".into(),
            files_in: datalib_etl::blob_cas::step_of_store(&dr::db_path_for(&self.raw)),
            networks: networks.map(named),
        }
    }

    async fn render(&self) -> Result<Rendered> {
        rendered(&self.source(None), &self.raw).await
    }

    fn followed(&self) -> Followed<Beeper> {
        Followed::new(self.source(None), &self.raw)
    }

    /// Where a page finds the cached file at `rel` under `media/`.
    fn key(&self, rel: &str) -> String {
        let step = datalib_etl::blob_cas::step_of_store(&dr::db_path_for(&self.raw));
        datalib_blob_store::ref_address(&step, ingest::MEDIA_FILES, rel)
    }

    /// Whether the key of the cached file at `rel` resolves, with the
    /// blob store's keys filled as the next `--prepare` fills them: this
    /// fixture commits without a seal.
    async fn holds(&self, rel: &str) -> Result<bool> {
        use datalib_etl::blob_cas::{cas_path_for, edges_of, sync_refs, BlobCas, Since};
        let db_path = dr::db_path_for(&self.raw);
        let raw = dr::open_bare(&db_path).await?;
        let cas = BlobCas::open(&cas_path_for(&db_path)).await?;
        let edges = edges_of(&raw).await?;
        sync_refs(&raw, cas.pool(), &edges, Since::Everything).await?;
        cas.close().await;
        raw.close().await;
        let read =
            datalib_blob_store::read_ref(&cas_path_for(&db_path), ingest::MEDIA_FILES, rel, None)
                .await?;
        Ok(read.is_some())
    }

    async fn problems(&self) -> Result<Vec<(String, String)>> {
        let db = RawDb::open(&dr::db_path_for(&self.raw)).await?;
        let rows = test_sql!("SELECT scope_key, severity FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(db.pool())
            .await;
        db.close().await;
        Ok(rows?)
    }

    async fn edit_index(&self, stmts: &[&str]) -> Result<()> {
        let pool = mirror::open_sqlite(&self.beeper.join("index.db"), false).await?;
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
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read fixture dir") {
        let entry = entry.expect("fixture entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), &dest).expect("copy fixture file");
            // Runfiles are read-only, and the copy keeps their mode.
            let mut perms = std::fs::metadata(&dest).expect("stat").permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(&dest, perms).expect("chmod");
        }
    }
}

const DATA_ROOM: &str = "!tng-data:ba_TNG.local-signal.localhost";
const SLACK_ROOM: &str = "!tng-slack-bridge:beeper.com";
const RIKER_ROOM: &str = "!tng-gchat-riker:beeper.local";

fn page<'r>(of: &'r Rendered, room: &str) -> &'r str {
    let uuid = ids::room("tng", room).uuid;
    let page = of.pages.get(&uuid);
    page.unwrap_or_else(|| panic!("no page of {room}"))
}

/// A room is one document, however many months it runs over, with its
/// messages, the reactions on them and what they carry.
#[tokio::test(flavor = "multi_thread")]
async fn each_room_is_one_document() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    let made = fx.render().await?;
    // Data, Crusher, the bridge crew, Riker, #bridge; the `$space` thread
    // is no room.
    let label = |n: &&datalib_schema::datalib_nodes::DatalibNode| n.source_label != "Beeper";
    let rooms = made.nodes.iter().filter(|n| n.is_document).filter(label);
    assert_eq!(rooms.count(), 5);
    let uuid = ids::room("tng", DATA_ROOM).uuid;
    let inside = made.nodes.iter();
    let inside = inside.filter(|n| n.document_uuid.as_deref() == Some(&uuid));
    let months: std::collections::BTreeSet<_> = inside
        .filter_map(|n| Some(&n.created_at.as_deref()?[..7]))
        .collect();
    assert_eq!(
        months.into_iter().collect::<Vec<_>>(),
        ["2024-03", "2024-04"]
    );
    let slack = page(&made, SLACK_ROOM);
    assert!(
        slack.contains("href=\"https://slack.com/app_redirect?channel=C0BRIDGE&amp;team=T1701D\""),
        "{slack}"
    );
    assert!(slack.contains("> ↪ "), "{slack}");
    assert!(slack.contains(" Captain, a Romulan warbird"), "{slack}");
    assert!(!slack.contains("in reply to"), "{slack}");
    let data = page(&made, DATA_ROOM);
    for emoji in ["❤️", "🤔"] {
        let pill = format!("<span class=\"msg-reaction\">{emoji} 1<span class=\"msg-reactors\"> ");
        let reactors = data
            .split_once(&pill)
            .and_then(|(_, rest)| rest.split_once("</span></span>"))
            .map(|(reactors, _)| reactors);
        assert!(
            reactors.is_some_and(|r| r.contains("\">[Mr. Data](tel:+15551234001")),
            "{emoji}: {data}"
        );
    }
    assert!(data.contains("![iconian-schematic.png]"), "{data}");
    assert!(data.contains(&format!("external_id: \"{DATA_ROOM}\"")));
    let riker = page(&made, RIKER_ROOM);
    assert!(
        riker.contains("hidden: m.room.create") || riker.contains("hidden: m.bridge"),
        "{riker}"
    );
    Ok(())
}

/// The download mirrors every network; the nodes are of the ones named.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_networks_it_names_are_shown() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    let made = rendered(&fx.source(Some(&["signal"])), &fx.raw).await?;
    let rooms = made.nodes.iter().filter(|n| n.is_document);
    let rooms = rooms.filter(|n| n.source_label != "Beeper");
    let labels: Vec<&str> = rooms.map(|n| n.source_label.as_str()).collect();
    assert_eq!(labels, ["Beeper:Signal"; 3]);
    Ok(())
}

/// An account is named for its network, and for its login too once there is
/// another on that network. A chat on an account no bridge here reads is
/// shown nowhere, and a warning says so, for Beeper's own `hungryserv` as
/// for a bridge this does not know. It names the bridge, never the login in
/// the account's id.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_is_on_its_account_or_on_record() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    let store = fx.followed();
    let made = store.catch_up().await;
    assert!(made.contains("Beeper Account Signal"), "{made:?}");
    assert!(made.contains("Signal Chat Mr. Data < Signal"), "{made:?}");
    assert!(store.problems().await.is_empty());

    fx.edit_index(&["UPDATE threads SET accountID = 'local-signal_ba_RIKER' \
                     WHERE threadID LIKE '!tng-crusher%'"])
        .await?;
    fx.ingest().await?;
    let made = store.catch_up().await;
    let data = "Signal Chat Mr. Data < Signal ba_TNG";
    assert!(made.contains(data), "{made:?}");
    assert!(made.contains("Beeper Account Signal ba_RIKER"), "{made:?}");

    fx.edit_index(&[
        "UPDATE threads SET accountID = 'hungryserv' WHERE threadID LIKE '!tng-data%'",
        "UPDATE threads SET accountID = 'matrix_ba_picard' \
         WHERE threadID NOT LIKE '%local-signal%'",
    ])
    .await?;
    fx.ingest().await?;
    let made = store.catch_up().await;
    assert!(!made.contains(data), "{made:?}");
    let found = store.problems().await;
    let found: Vec<&str> = found.iter().map(String::as_str).collect();
    assert_eq!(
        found,
        [
            "uncovered_type of unlisted_bridges:hungryserv",
            "uncovered_type of unlisted_bridges:matrix",
        ]
    );
    Ok(())
}

/// A reaction to a message the store lacks is under a node that stands for
/// it, until the message comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_reaction_waits_for_its_message() -> Result<()> {
    let fx = Fixture::new();
    let event = format!("eventID = '{DATA_IMAGE}'");
    fx.edit_index(&[
        &format!("CREATE TABLE kept AS SELECT * FROM mx_room_messages WHERE {event}"),
        &format!("DELETE FROM mx_room_messages WHERE {event}"),
    ])
    .await?;
    fx.ingest().await?;
    let store = fx.followed();
    let stand_in = "Part A message not in this mirror < Mr. Data";
    let made = store.catch_up().await;
    assert!(made.contains(stand_in), "{made:?}");
    let page = store.page(&ids::room("tng", DATA_ROOM).uuid);
    assert!(page.contains(DATA_IMAGE) && page.contains("🤔"), "{page}");

    fx.edit_index(&["INSERT INTO mx_room_messages SELECT * FROM kept"])
        .await?;
    fx.ingest().await?;
    let made = store.catch_up().await;
    assert!(!made.contains(stand_in), "{made:?}");
    Ok(())
}

/// The store keeps an event whose JSON will not parse, indexed by what is in
/// that JSON or not, and the render says so on the event.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_that_is_not_json_is_kept_and_is_a_problem() -> Result<()> {
    let fx = Fixture::new();
    let torn = |kind: &str| {
        format!(
            "UPDATE mx_room_messages SET message = 'not json', type = '{kind}' \
             WHERE eventID = '{DATA_IMAGE}'"
        )
    };
    let store = fx.followed();
    for kind in ["TEXT", "REACTION"] {
        fx.edit_index(&[&torn(kind)]).await?;
        fx.ingest().await?;
        store.catch_up().await;
        let of = format!("undeserializable of mx_room_messages:{DATA_IMAGE}");
        assert!(store.problems().await.contains(&of), "{kind}");
    }
    Ok(())
}

/// A bridge's own id for a message is what finds it again in a phone's
/// backup of the same chat, so every bridge's `message` rows are kept.
#[tokio::test(flavor = "multi_thread")]
async fn the_bridges_message_ids_are_kept() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    let db = RawDb::open(&dr::db_path_for(&fx.raw)).await?;
    let ids: Vec<(String, String)> =
        test_sql!("SELECT mxid, id FROM message WHERE bridge_id = 'local-signal'")
            .query_as()
            .fetch_all(db.pool())
            .await?;
    db.close().await;
    assert_eq!(ids.len(), 11);
    assert!(ids.contains(&(
        "$tng-data-001:ba_TNG.local-signal.localhost".to_string(),
        "tng-picard-account-uuid|1710493200000".to_string()
    )));
    Ok(())
}

/// Every run reads the whole cache again, so reading an unchanged one
/// must change nothing but its own `sync_runs` row.
#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_cache_read_again_commits_only_its_run() -> Result<()> {
    let fx = Fixture::new();
    assert!(fx.ingest().await?.is_some());
    assert_eq!(fx.ingest().await?, None);
    Ok(())
}

/// The desktop app evicts from its cache; what it let go stays here.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_app_evicts_is_kept() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    std::fs::remove_file(fx.beeper.join(SCHEMATIC))?;
    fx.edit_index(&["DELETE FROM mx_room_messages WHERE eventID LIKE '$tng-bev-%'"])
        .await?;
    assert_eq!(fx.ingest().await?, None, "an eviction changes nothing");

    let made = fx.render().await?;
    assert!(page(&made, DATA_ROOM).contains("iconian-schematic.png"));
    assert!(fx.holds(SCHEMATIC.strip_prefix("media/").unwrap()).await?);
    Ok(())
}

/// The app numbers its messages with a local `id`, which a message it
/// deletes and fetches again does not keep; a message is its Matrix event
/// in its room.
#[tokio::test(flavor = "multi_thread")]
async fn renumbered_messages_commit_only_the_run() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    fx.edit_index(&["UPDATE mx_room_messages SET id = id + 1000"])
        .await?;
    assert_eq!(fx.ingest().await?, None);
    Ok(())
}

/// A file the app caches after a run is copied by the next one, and the
/// attachment that named it gets its bytes. The attachment is linked by
/// its key, its path under `media/`, before the file is held and after.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_cached_later_is_copied_by_the_next_run() -> Result<()> {
    let fx = Fixture::new();
    let schematic = fx.beeper.join(SCHEMATIC);
    let kept = fx._dir.path().join("TNGART01");
    let rel = SCHEMATIC.strip_prefix("media/").unwrap();
    let key = fx.key(rel);
    std::fs::rename(&schematic, &kept)?;
    fx.ingest().await?;
    let before = fx.render().await?;
    let before = page(&before, DATA_ROOM);
    assert!(before.contains("iconian-schematic.png"), "{before}");
    assert!(before.contains(&key), "linked by its key: {before}");
    assert!(!fx.holds(rel).await?, "not held yet");

    std::fs::rename(&kept, &schematic)?;
    assert!(fx.ingest().await?.is_some());
    let after = fx.render().await?;
    assert_eq!(page(&after, DATA_ROOM), before, "linked by the same key");
    assert!(fx.holds(rel).await?, "and the key resolves");
    Ok(())
}

/// A bridge database that will not read keeps the ids an earlier run
/// mirrored, and says so until it reads again.
#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_database_that_will_not_read_is_a_phase_problem() -> Result<()> {
    let fx = Fixture::new();
    let bridge = fx.beeper.join("local-signal/megabridge.db");
    let good = std::fs::read(&bridge)?;
    std::fs::write(&bridge, b"not a database, Number One")?;
    fx.ingest().await?;
    assert_eq!(
        fx.problems().await?,
        [(
            "phase:megabridge local-signal".to_string(),
            "error".to_string()
        )]
    );

    std::fs::write(&bridge, good)?;
    fx.ingest().await?;
    assert!(fx.problems().await?.is_empty());
    Ok(())
}

/// An attachment with no id, or one whose id names no file this build
/// knows where to find, is a problem on its message.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_with_no_place_is_a_problem() -> Result<()> {
    let fx = Fixture::new();
    fx.edit_index(&[
        "UPDATE mx_room_messages SET message = json_set(message, '$.attachments', \
         json('[{\"fileName\": \"orders.txt\"}]')) \
         WHERE eventID = '$tng-data-001:ba_TNG.local-signal.localhost'",
        "UPDATE mx_room_messages SET message = json_set(message, '$.attachments', \
         json('[{\"id\": \"https://example.com/warp.png\", \"fileName\": \"warp.png\"}]')) \
         WHERE eventID = '$tng-data-002:ba_TNG.local-signal.localhost'",
    ])
    .await?;
    fx.ingest().await?;
    let store = fx.followed();
    store.catch_up().await;
    let room = ids::room("tng", DATA_ROOM).uuid;
    let found: Vec<String> = store.problems().await.into_iter().collect();
    assert_eq!(
        found,
        [
            format!("no_identity of {room}"),
            format!("uncovered_type of {room}")
        ]
    );
    Ok(())
}

/// A person is written by a handle the rest of Datalib shares: a Slack
/// user by their Slack id (the owner too, by the user the room was
/// bridged for), anyone else by a number or address Beeper lists. Each such
/// handle is a card, with their avatar where the app had cached it and the
/// blob store holds it.
#[tokio::test(flavor = "multi_thread")]
async fn people_are_cards_by_their_handles() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    let made = fx.render().await?;
    let slack = page(&made, SLACK_ROOM);
    assert!(slack.contains("[Worf](slack://user?team=T1701D&id=U0WORF"));
    assert!(slack.contains("id=U0PICARD"), "{slack}");
    let data = page(&made, DATA_ROOM);
    assert!(data.contains("[Mr. Data](tel:+15551234001"), "{data}");
    assert!(page(&made, RIKER_ROOM).contains("(mailto:riker@enterprise.org"));

    let card = |handle: &str| {
        let uuid = ids::user("tng", handle).uuid;
        let page = made.pages.get(&uuid);
        page.unwrap_or_else(|| panic!("no card for {handle}"))
    };
    let edge = ingest::MEDIA_FILES;
    for (handle, name, avatar) in [
        (
            "slack:T1701D/U0WORF",
            "Worf",
            Some("local.beeper.com/TNGAVWORF"),
        ),
        (
            "tel:+15551234001",
            "Mr. Data",
            Some("localhostlocal-signal/TNGAVDATA"),
        ),
        ("email:riker@enterprise.org", "Riker", None),
        ("slack:T1701D/U0PICARD", "Jean-Luc Picard", None),
    ] {
        let card = card(handle);
        assert!(card.contains(name), "{card}");
        match avatar {
            Some(file) => {
                assert!(card.contains(&fx.key(file)), "{card}");
                assert!(fx.holds(file).await?, "and the key resolves");
            }
            None => assert!(!card.contains(edge), "{card}"),
        }
    }
    let store = fx.followed();
    let made = store.catch_up().await;
    assert!(made.contains("Contact Mr. Data < People"), "{made:?}");

    // A name is on the card and the chat called by it, and their handle is
    // what the app next lists for them.
    fx.edit_index(&[
        "UPDATE participants SET full_name = 'Lt. Cmdr. Data' WHERE id LIKE '@signal_+15551234001%'",
        "UPDATE participant_identifiers SET identifier = '+15551234009' \
          WHERE participant_id LIKE '@signal_+15551234001%'",
    ])
    .await?;
    fx.ingest().await?;
    let made = store.catch_up().await;
    assert!(made.contains("Contact Lt. Cmdr. Data < People"), "{made:?}");
    assert!(made.contains("Signal Chat Lt. Cmdr. Data < Signal"));
    Ok(())
}

/// A message that answers another is a reply edge from it to the one it
/// answers, not only a line that quotes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_is_an_edge_to_the_message_it_answers() -> Result<()> {
    let fx = Fixture::new();
    fx.ingest().await?;
    let store = fx.followed();
    store.catch_up().await;
    let replies: Vec<String> = store.replies().await.into_iter().collect();
    let [slack, data] = replies.as_slice() else {
        panic!("one in Data's room and one in #bridge: {replies:?}");
    };
    assert!(data.contains("a quantum lattice.\"}] -> Mr. Data, regarding"));
    assert!(slack.contains("Red alert.\"}] -> Captain, a Romulan warbird"));
    Ok(())
}

async fn moved_beyond_its_run(db: &RawDb, before: Option<String>) -> Result<Option<String>> {
    let after = dr::commit_run(db.pool(), "test: beeper download")
        .await?
        .expect("every run commits its sync_runs row");
    let moved = match before {
        None => true,
        Some(before) => dr::tables_changed(db.pool(), &before, &after).await? != ["sync_runs"],
    };
    Ok(moved.then_some(after))
}
