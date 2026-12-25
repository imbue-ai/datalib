//! A TNG account downloaded for real, over the synthesizer's tapes, then
//! organized into a render store: the raw reads (JSONB payloads, the diff
//! that narrows a run, what each conversation is recorded to have read)
//! are what the unit tests cannot reach.

use std::collections::BTreeMap;
use std::path::Path;

use datalib_etl::blob_cas::open_cas_for_render;
use datalib_etl::doltlite_raw::{self, commit_run};
use datalib_etl_discord::ingest::schema_raw::{full_ddl, message_key};
use datalib_etl_discord::ingest::{self, db_path_for, RawDb};
use datalib_etl_discord::synthesize::write_world;
use datalib_etl_discord_config::DiscordSync;
use datalib_etl_discord_render::ids;
use datalib_etl_discord_render::organize::Discord;
use datalib_etl_organize::{Limits, Report, Run, Source as _};
use datalib_etl_organize_replay::{commit, World};
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_etl_web::playback;
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql_id, Sql};
use serde_json::{json, Value};

const PICARD: &str = "1701";
const RIKER: &str = "1702";
const SERVER: &str = "7000";
const BRIDGE: &str = "7001";
const THREAD: &str = "1235000000000000500";
const DM: &str = "9001";
const REPLY: &str = "1235000000000000700";

fn user(id: &str, name: &str) -> Value {
    json!({"id": id, "username": name.to_lowercase(), "global_name": name, "discriminator": "0",
           "avatar": null, "banner": "x"})
}

fn message(channel: &str, id: &str, author: &Value, content: &str) -> Value {
    json!({"id": id, "channel_id": channel, "type": 0, "content": content, "author": author,
           "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
           "components": [], "edited_timestamp": null})
}

fn world(riker_is: &str, channel_is: &str) -> Value {
    let picard = user(PICARD, "Jean-Luc Picard");
    let riker = user(RIKER, riker_is);
    let thread = json!({"id": THREAD, "type": 11, "name": "Warp core", "guild_id": SERVER,
        "parent_id": BRIDGE, "last_message_id": "1235000000000000600",
        "thread_metadata": {"archived": true, "locked": false}});
    let mut starter = message(BRIDGE, THREAD, &riker, "The core is failing.");
    starter["thread"] = thread.clone();
    starter["attachments"] = json!([{"id": "5", "filename": "core.txt", "size": 4,
        "content_type": "text/plain",
        "url": "https://cdn.discordapp.com/attachments/1/5/core.txt?ex=7fffffff"}]);
    let mut reply = message(BRIDGE, REPLY, &picard, "Eject it, <@1702>.");
    reply["type"] = json!(19);
    reply["message_reference"] =
        json!({"type": 0, "channel_id": BRIDGE, "message_id": THREAD, "guild_id": SERVER});
    json!({
        "me": {"id": PICARD, "username": "jlpicard", "global_name": "Jean-Luc Picard",
               "email": "picard@enterprise.starfleet"},
        "guilds": [{"id": SERVER, "name": "USS Enterprise", "owner": true, "features": []}],
        "dms": [{"id": DM, "type": 1, "last_message_id": "1235000000000000800",
                 "recipients": [riker]}],
        "channels": {(SERVER): [{"id": BRIDGE, "type": 0, "name": channel_is,
            "guild_id": SERVER, "parent_id": null, "permission_overwrites": [],
            "last_message_id": REPLY}]},
        "roles": {(SERVER): []},
        "members": {(SERVER): {"roles": []}},
        "threads": {(BRIDGE): [thread]},
        "messages": {
            (BRIDGE): [starter, reply],
            (THREAD): [message(THREAD, "1235000000000000600", &riker, "Two minutes.")],
            (DM): [message(DM, "1235000000000000800", &picard, "Poker?")],
        },
    })
}

async fn download(root: &Path, name: &str, world: &Value) {
    let tape = root.join(name);
    let link = "https://cdn.discordapp.com/attachments/1/5/core.txt?ex=7fffffff";
    let files = BTreeMap::from([(link.to_string(), b"Hot!".to_vec())]);
    write_world(world, &files, &tape).unwrap();
    let db = RawDb::open(&db_path_for(&root.join("discord/ingest")))
        .await
        .unwrap();
    let now = datalib_time::parse_with_assumed_utc("2024-05-02T00:00:00Z").unwrap();
    let opts = ingest::FetchOptions {
        sync: DiscordSync {
            all_servers: true,
            list_every_hours: Some(0),
            refresh_every_minutes: Some(0),
            refresh_window_days: Some(3650),
            ..Default::default()
        },
        ..ingest::FetchOptions::new(db.clone(), now)
    };
    let s = playback::scope(&tape, ingest::fetch(opts)).await.unwrap();
    assert_eq!(s.conversations, 3, "{s:?}");
    let head = commit_run(db.pool(), name).await.unwrap();
    head.expect("a commit");
    db.close().await;
}

/// Bring the render store up to date with the last download.
async fn render(root: &Path) -> Report {
    let db = db_path_for(&root.join("discord/ingest"));
    let raw = doltlite_raw::open_reader(&db, None).await.unwrap().unwrap();
    let files = open_cas_for_render(&db).await.unwrap();
    let source = Discord {
        source_id: "discord".into(),
        files_in: "discord/ingest".into(),
    };
    let store = IndexedMarkdownStore::open(&root.join(TREE), Provider::Discord)
        .unwrap()
        .with_now("2024-05-02T00:00:00+00:00");
    let run = Run {
        source: &source,
        params: &source.params(),
        raw: &raw,
        raw_db: &db,
        blobs: files.as_ref(),
        store: &store,
        limits: Limits::default(),
    };
    let ran = commit(&run).await.unwrap();
    store.close();
    raw.close().await;
    if let Some(files) = files {
        files.close().await;
    }
    assert_eq!(ran.failed, 0);
    ran
}

const TREE: &str = "discord/render_markdown";

fn text(root: &Path, channel: &str) -> String {
    let store = IndexedMarkdownStore::open_for_reading(&root.join(TREE), None);
    let store = store.unwrap().unwrap();
    let uuid = ids::conversation("discord", channel).uuid;
    let text = store.document_text(&uuid).unwrap().unwrap();
    store.close();
    text
}

async fn rows(root: &Path, sql: &str) -> Vec<(String, Option<String>)> {
    let db = path_for(&root.join(TREE));
    let reader = doltlite_raw::open_reader(&db, None).await.unwrap().unwrap();
    let rows = Sql::dynamic(test_sql_id!(), sql).query_as();
    let rows = rows.fetch_all(reader.pool()).await.unwrap();
    reader.close().await;
    rows
}

/// Every place and document but the cards, as its name and its parent's.
async fn tree(root: &Path) -> Vec<(String, Option<String>)> {
    let sql = "SELECT n.name, p.name FROM datalib_nodes n \
        LEFT JOIN datalib_nodes p ON p.uuid = n.parent_uuid \
        WHERE (n.is_place OR n.is_document) AND n.kind LIKE 'Discord%' ORDER BY 1, 2";
    rows(root, sql).await
}

fn named(name: &str, parent: Option<&str>) -> (String, Option<String>) {
    (name.to_string(), parent.map(String::from))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_conversation_is_a_document_and_what_it_read_is_recorded() {
    let d = tempfile::tempdir().unwrap();
    download(d.path(), "first", &world("Will Riker", "bridge")).await;
    let ran = render(d.path()).await;
    // Three conversations, and Picard's and Riker's cards.
    assert_eq!(ran.documents, 5);

    let md = text(d.path(), BRIDGE);
    for wanted in [
        "The core is failing.",
        "/data/discord/ingest/ref/discord_attachments/",
        "↪ [Will Riker](datalib:handle/discord/1702",
        "Eject it, @[Will Riker](datalib:handle/discord/1702",
    ] {
        assert!(md.contains(wanted), "no {wanted:?} in:\n{md}");
    }
    assert!(!md.contains("cdn.discordapp.com"), "a signed link: {md}");

    // The thread sits in the channel, which sits in the server, and a
    // direct message in neither.
    let mut want = [
        named("USS Enterprise", None),
        named("Will Riker", None),
        named("Warp core", Some("bridge")),
        named("bridge", Some("USS Enterprise")),
        named("bridge", Some("bridge")),
    ];
    want.sort();
    assert_eq!(tree(d.path()).await, want);
    let problems = rows(d.path(), "SELECT uuid, NULL FROM problem_nodes").await;
    assert_eq!(problems, []);

    // A row a node is made from and not recorded to be never makes it again.
    let read = rows(
        d.path(),
        "SELECT function || ' ' || unit || ' ' || table_name || ' ' || value, NULL FROM organize_reads",
    )
    .await;
    let read: Vec<&str> = read.iter().map(|(r, _)| r.as_str()).collect();
    let starter = message_key(BRIDGE, THREAD.parse().unwrap());
    let reply = message_key(BRIDGE, REPLY.parse().unwrap());
    let bridge = ids::conversation("discord", BRIDGE).uuid;
    for wanted in [
        format!("placed {THREAD} channels {THREAD}"),
        format!("placed {THREAD} channels {BRIDGE}"),
        format!("message {reply} organize_placed {BRIDGE}"),
        format!("message {reply} messages {starter}"),
        format!("conversation {BRIDGE} channels {BRIDGE}"),
        format!("conversation {BRIDGE} guilds {SERVER}"),
        format!("conversation {BRIDGE} datalib_nodes {bridge}"),
        format!("conversation {DM} users {RIKER}"),
    ] {
        assert!(read.contains(&wanted.as_str()), "no {wanted}: {read:?}");
    }
    let file = format!("message {starter} discord_attachments ");
    assert!(read.iter().any(|r| r.starts_with(&file)), "{read:?}");
    // What a person is called is on their card, and no message's to know.
    assert!(
        !read
            .iter()
            .any(|r| r.starts_with("message ") && r.contains(" users ")),
        "{read:?}"
    );
    // Only what a conversation is called is its own to know.
    let about = format!("message {reply} channels ");
    assert!(!read.iter().any(|r| r.starts_with(&about)), "{read:?}");
}

/// A person's new name builds their card and the direct message named for
/// them, and none of the messages they wrote or are mentioned in, which
/// read it off the card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_reaches_whatever_read_the_name() {
    let d = tempfile::tempdir().unwrap();
    download(d.path(), "first", &world("Will Riker", "bridge")).await;
    render(d.path()).await;
    let renamed = world("William T. Riker", "main-bridge");
    download(d.path(), "second", &renamed).await;
    let ran = render(d.path()).await;
    // The channel's own row and its thread's, for its new name, and the
    // direct message with him.
    let built = [("placed", 2), ("message", 0), ("conversation", 3)];
    assert_eq!(ran.built[..3], built);
    let rest = [("channel", 1), ("server", 0), ("people", 0), ("user", 1)];
    assert_eq!(ran.built[3..], rest);
    let md = text(d.path(), BRIDGE);
    // His message's header, the quote of it, and where the reply names him.
    assert_eq!(md.matches("[William T. Riker](").count(), 3, "{md}");
    assert!(!md.contains("Will Riker"), "{md}");
    let tree = tree(d.path()).await;
    assert!(tree.contains(&named("Warp core", Some("main-bridge"))));
    assert!(tree.contains(&named("William T. Riker", None)), "{tree:?}");
}

/// A new message is all that is built, but for its conversation's own row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_message_is_built_alone() {
    let d = tempfile::tempdir().unwrap();
    let mut w = world("Will Riker", "bridge");
    download(d.path(), "first", &w).await;
    render(d.path()).await;
    w["messages"][DM].as_array_mut().unwrap().push(message(
        DM,
        "1235000000000000900",
        &user(RIKER, "Will Riker"),
        "Deal me in.",
    ));
    w["dms"][0]["last_message_id"] = json!("1235000000000000900");
    download(d.path(), "second", &w).await;
    let ran = render(d.path()).await;
    // Where its conversation is, itself, and what the conversation adds up to.
    assert_eq!(ran.units(), 3, "{:?}", ran.built);
    assert_eq!(ran.nodes, 2);
    assert!(text(d.path(), DM).contains("Deal me in."));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_channel_is_a_place_while_a_message_is_in_it() {
    let source = Discord {
        source_id: "discord".into(),
        files_in: "discord/ingest".into(),
    };
    let w = World::new(source, &full_ddl()).await;
    let message = |channel: &str, id: u64| {
        format!(
            "INSERT INTO messages (id, channel_id, payload) VALUES ('{}', '{channel}', \
              '{{\"id\":\"{id}\",\"content\":\"Engage\",\"author\":{{\"id\":\"5\",\"username\":\"picard\"}}}}')",
            message_key(channel, id)
        )
    };
    let at_first = w
        .after(&[
            r#"INSERT INTO guilds (id, payload) VALUES ('9', '{"id":"9","name":"Enterprise"}')"#,
            r#"INSERT INTO channels (id, payload) VALUES
                ('7', '{"id":"7","type":0,"guild_id":"9","name":"bridge"}'),
                ('8', '{"id":"8","type":11,"guild_id":"9","parent_id":"7","name":"warp"}')"#,
            &message("8", 175928847299117063),
        ])
        .await;
    assert!(
        at_first.contains("Discord Channel bridge < Enterprise"),
        "{at_first:#?}"
    );
    assert!(
        at_first.contains("Discord Chat warp < bridge"),
        "{at_first:#?}"
    );

    let renamed = w
        .after(&[r#"UPDATE channels SET payload = '{"id":"7","type":0,"guild_id":"9","name":"ops"}' WHERE id = '7'"#])
        .await;
    assert!(renamed.contains("Discord Chat warp < ops"), "{renamed:#?}");

    let gone = w.after(&["DELETE FROM messages"]).await;
    assert!(gone.is_empty(), "{gone:#?}");
}
