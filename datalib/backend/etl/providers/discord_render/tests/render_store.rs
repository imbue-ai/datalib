//! A TNG account downloaded for real, over the synthesizer's tapes, then
//! organized into a render store: the raw reads (JSONB payloads, the diff
//! that narrows a run, what each conversation is recorded to have read)
//! are what the unit tests cannot reach.

use std::collections::BTreeMap;
use std::path::Path;

use datalib_etl::blob_cas::open_cas_for_render;
use datalib_etl::doltlite_raw::{self, commit_run};
use datalib_etl_discord::ingest::{self, db_path_for, RawDb};
use datalib_etl_discord::synthesize::write_world;
use datalib_etl_discord_config::DiscordSync;
use datalib_etl_discord_render::{ids, organize};
use datalib_etl_organize::{bring_up_to_date, Batch, Limits, Observer, Organized, Report};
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
    let mut reply = message(BRIDGE, "1235000000000000700", &picard, "Eject it, <@1702>.");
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
            "last_message_id": "1235000000000000700"}]},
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

struct Once;

#[async_trait::async_trait]
impl Observer for Once {
    fn batch(&mut self, _: Batch) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn seal(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Bring the render store up to date with the last download.
async fn render(root: &Path) -> Report {
    let db = db_path_for(&root.join("discord/ingest"));
    let raw = doltlite_raw::open_reader(&db, None).await.unwrap().unwrap();
    let files = open_cas_for_render(&db).await.unwrap();
    let source = organize::source("discord", "discord/ingest");
    let store = IndexedMarkdownStore::open(&root.join(TREE), Provider::Discord)
        .unwrap()
        .with_now("2024-05-02T00:00:00+00:00");
    let organized = Organized::beside(&store, &source).await.unwrap();
    let (limits, mut once) = (Limits::default(), Once);
    let ran = bring_up_to_date(&source, &raw, files.as_ref(), &organized, limits, &mut once);
    let ran = ran.await.unwrap();
    store.commit("rendered").unwrap();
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
        "Eject it, [@Will Riker](datalib:handle/discord/1702",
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

    // A row a document reads and is not recorded to have never draws it
    // again.
    let read = rows(
        d.path(),
        "SELECT unit || ' ' || tbl || ' ' || value, NULL FROM organize_reads \
          WHERE fn = 'conversation'",
    )
    .await;
    let read: Vec<&str> = read.iter().map(|(r, _)| r.as_str()).collect();
    for wanted in [
        format!("{BRIDGE} users 1702"),
        format!("{BRIDGE} channels 7001"),
        format!("{BRIDGE} guilds 7000"),
        format!("{THREAD} channels 7001"),
        format!("{THREAD} channels {THREAD}"),
        format!("{THREAD} users 1702"),
        format!("{DM} users 1702"),
        format!("{DM} channels 9001"),
    ] {
        assert!(read.contains(&wanted.as_str()), "no {wanted}: {read:?}");
    }
    let file = format!("{BRIDGE} discord_attachments ");
    assert!(read.iter().any(|r| r.starts_with(&file)), "{read:?}");
}

/// A person's new name moves no message; it reaches the documents that
/// read it, and their card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_reaches_whatever_read_the_name() {
    let d = tempfile::tempdir().unwrap();
    download(d.path(), "first", &world("Will Riker", "bridge")).await;
    render(d.path()).await;
    let renamed = world("William T. Riker", "main-bridge");
    download(d.path(), "second", &renamed).await;
    let ran = render(d.path()).await;
    let built = [("conversation", 3), ("channel", 1), ("server", 0)];
    assert_eq!(ran.built[..3], built);
    // Whether there is anyone at all is asked again for any user's change.
    assert_eq!(ran.built[3..], [("people", 1), ("user", 1)]);
    let md = text(d.path(), BRIDGE);
    assert!(md.contains("William T. Riker"), "{md}");
    let tree = tree(d.path()).await;
    assert!(tree.contains(&named("Warp core", Some("main-bridge"))));
    assert!(tree.contains(&named("William T. Riker", None)), "{tree:?}");
}

/// A new message names its own conversation and no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_message_renders_its_conversation_alone() {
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
    assert_eq!(ran.units(), 1, "{:?}", ran.built);
    assert!(text(d.path(), DM).contains("Deal me in."));
}
