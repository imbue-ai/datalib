//! Whatever order an account's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_google_chat::ingest::schema_raw::{full_ddl, message_key, GoogleChatAttachmentRow};
use datalib_etl_google_chat_render::{ids, organize::GoogleChat};
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World, ADDS_UP};
use serde_json::{json, Value};

const BRIDGE: &str = "spaces/AAAABridge";
const DM: &str = "spaces/YarDM0001";
const PICARD: &str = "users/1701";
const RIKER: &str = "users/1702";
/// Tasha Yar's account, deleted.
const YAR: &str = "users/1705";

async fn world() -> World<GoogleChat> {
    let source = GoogleChat {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn quoted(v: &Value) -> String {
    v.to_string().replace('\'', "''")
}

fn account(name: &str) -> String {
    format!("INSERT INTO account (id, payload) VALUES ('{name}', jsonb('{{}}'))")
}

fn row(table: &str, id: &str, said: Value) -> String {
    let said = quoted(&said);
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{said}'))")
}

fn space(id: &str, name: &str) -> String {
    let said = json!({"displayName": name, "spaceType": "SPACE"});
    row("spaces", id, said)
}

fn dm(id: &str) -> String {
    row("spaces", id, json!({"spaceType": "DIRECT_MESSAGE"}))
}

/// What Google calls whoever sent a message.
fn sender(user: &str, name: &str) -> String {
    row("users", user, json!({ "displayName": name }))
}

/// `who` is a person's name and address, either of which may be missing.
fn member(space: &str, user: &str, who: (&str, &str)) -> String {
    let said = quoted(&json!({"member": {"displayName": who.0, "email": who.1}}));
    let id = format!("{space}/members/{}", user.trim_start_matches("users/"));
    format!(
        "INSERT OR REPLACE INTO members (id, payload, space, user) \
         VALUES ('{id}', jsonb('{said}'), '{space}', '{user}')"
    )
}

/// The `n`th thing said in `space`, in a thread of its own.
fn says(space: &str, n: u64, user: &str, text: &str) -> String {
    message(space, n, user, json!({ "text": text }))
}

fn reply(n: u64, to: u64, user: &str, text: &str) -> String {
    let thread = json!({ "name": thread(BRIDGE, to) });
    message(
        BRIDGE,
        n,
        user,
        json!({"text": text, "thread": thread, "threadReply": true}),
    )
}

fn thread(space: &str, n: u64) -> String {
    format!("{space}/threads/t{n}")
}

fn key(space: &str, n: u64) -> String {
    message_key(space, n * 1_000_000, &format!("m{n}.m{n}"))
}

fn message(space: &str, n: u64, user: &str, more: Value) -> String {
    let name = format!("{space}/messages/m{n}.m{n}");
    let mut said = json!({"name": name, "sender": {"name": user},
                          "thread": {"name": thread(space, n)}});
    let fields = said.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    let (key, said) = (key(space, n), quoted(&said));
    format!(
        "INSERT OR REPLACE INTO messages (id, payload, space, name) \
         VALUES ('{key}', jsonb('{said}'), '{space}', '{name}')"
    )
}

async fn after(world: &World<GoogleChat>, change: &[String]) -> BTreeSet<String> {
    let change: Vec<&str> = change.iter().map(String::as_str).collect();
    world.after(&change).await
}

fn page(world: &World<GoogleChat>, space: &str) -> String {
    world.page(&ids::space("tng", space).uuid)
}

fn card(world: &World<GoogleChat>, handle: &str) -> String {
    world.page(&ids::user("tng", handle).uuid)
}

const PICARD_IS: (&str, &str) = ("Jean-Luc Picard", "picard@enterprise.starfleet");
const RIKER_IS: (&str, &str) = ("William Riker", "riker@enterprise.starfleet");
const PICARDS: &str = "email:picard@enterprise.starfleet";
const RIKERS: &str = "email:riker@enterprise.starfleet";

/// A named space is called by its name and one with none by who is in it
/// but the account, or, where it lists nobody (a direct message with a
/// deleted account refuses to), by who is in its messages. A space nothing
/// was said in is not there.
#[tokio::test(flavor = "multi_thread")]
async fn a_space_is_named_for_itself_or_for_its_people() {
    let world = world().await;
    let with_riker = "spaces/RikerDM01";
    let start = [
        account("picard@enterprise.starfleet"),
        space(BRIDGE, "Bridge Officers"),
        space("spaces/Empty01", "Holodeck 3"),
        dm(DM),
        dm(with_riker),
        member(BRIDGE, PICARD, PICARD_IS),
        member(with_riker, PICARD, PICARD_IS),
        member(with_riker, RIKER, RIKER_IS),
        says(BRIDGE, 1, PICARD, "Engage."),
        says(with_riker, 2, PICARD, "Poker tonight?"),
        says(DM, 3, YAR, "Drill at 0800."),
        says(DM, 4, PICARD, "Make it a surprise."),
        sender(PICARD, "Jean-Luc Picard"),
        sender(YAR, "Deleted User"),
    ];
    let made = after(&world, &start).await;
    let mut places: Vec<&str> = made.iter().map(String::as_str).collect();
    places.retain(|n| !n.starts_with("Google Chat Message"));
    assert_eq!(
        places,
        [
            "Contact Deleted User < People",
            "Contact Jean-Luc Picard < People",
            "Contact William Riker < People",
            "Google Chat Deleted User",
            "Google Chat Space Bridge Officers",
            "Google Chat William Riker",
            "People People",
        ]
    );
    let page = page(&world, DM);
    assert!(page.contains("datalib:handle/google/id/1705"), "{page}");

    let gone = format!("DELETE FROM messages WHERE space = '{with_riker}'");
    let made = after(&world, &[gone]).await;
    assert!(!made.contains("Google Chat William Riker"), "{made:?}");
    let made = after(&world, &[member(DM, RIKER, RIKER_IS)]).await;
    assert!(made.contains("Google Chat William Riker"), "{made:?}");
    assert!(!made.contains("Google Chat Deleted User"), "{made:?}");
}

/// A message names who sent it by handle, their address once a membership
/// gives one, so a new name is their card written again; a mention in the
/// text says the name, which is the new one too.
#[tokio::test(flavor = "multi_thread")]
async fn people_are_renamed_and_join() {
    let world = world().await;
    let said = json!({"formattedText": "<chat-user data-user=\"users/1702\"></chat-user>, hail.",
                      "markupSyntax": "MARKUP_SYNTAX_MARKDOWN",
                      "annotations": [{"userMention": {"user": {"name": RIKER}}}]});
    let start = [
        space(BRIDGE, "Bridge Officers"),
        message(BRIDGE, 1, PICARD, said),
        says(BRIDGE, 2, RIKER, "Aye."),
        sender(RIKER, "W. Riker"),
    ];
    after(&world, &start).await;
    let read = page(&world, BRIDGE);
    for want in [
        "## [users/1701](",
        "[@W. Riker](datalib:handle/google/id/1702",
    ] {
        assert!(read.contains(want), "no {want} in {read}");
    }

    let joined = [
        member(BRIDGE, PICARD, PICARD_IS),
        member(BRIDGE, RIKER, RIKER_IS),
    ];
    after(&world, &joined).await;
    let read = page(&world, BRIDGE);
    for want in ["## [Jean-Luc Picard](mailto:", "[@William Riker](mailto:"] {
        assert!(read.contains(want), "no {want} in {read}");
    }

    let renamed = [member(BRIDGE, RIKER, ("Number One", RIKER_IS.1))];
    after(&world, &renamed).await;
    let read = page(&world, BRIDGE);
    for want in ["## [Number One](mailto:", "[@Number One](mailto:"] {
        assert!(read.contains(want), "no {want} in {read}");
    }
    let left = ["DELETE FROM members".to_string()];
    after(&world, &left).await;
    assert!(page(&world, BRIDGE).contains("## [W. Riker](datalib:handle/google"));
}

/// A reply answers the message that started its thread, whichever of them
/// came first, and says who that was.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_in_a_thread_points_at_its_first_message() {
    let world = world().await;
    let start = [
        space(BRIDGE, "Bridge Officers"),
        member(BRIDGE, PICARD, PICARD_IS),
        reply(2, 1, RIKER, "Aye, sir."),
    ];
    after(&world, &start).await;
    assert!(!page(&world, BRIDGE).contains("In the thread"));
    assert!(world.replies().await.is_empty());

    after(&world, &[says(BRIDGE, 1, PICARD, "Engage.")]).await;
    assert_eq!(world.replies().await.len(), 1);
    let read = page(&world, BRIDGE);
    let started = "↪ *In the thread [Jean-Luc Picard](mailto:picard@enterprise.starfleet";
    assert!(read.contains(started), "{read}");
    after(
        &world,
        &["DELETE FROM messages WHERE id LIKE '%#m1.m1'".into()],
    )
    .await;
    assert!(world.replies().await.is_empty());
}

/// Everyone a membership or a message names has a card. The card of the address the account signs in as is marked as
/// the account, and is there though no membership gives that address.
#[tokio::test(flavor = "multi_thread")]
async fn everyone_has_a_card_and_the_accounts_is_marked() {
    let world = world().await;
    let start = [
        account("picard@enterprise.starfleet"),
        member(BRIDGE, RIKER, RIKER_IS),
        member(BRIDGE, "users/1708", ("Guinan", "")),
        member(BRIDGE, "users/1709", ("", "")),
        sender("users/1709", "Ship's Computer"),
    ];
    let made = after(&world, &start).await;
    for want in [
        "Contact Guinan < People",
        "Contact Ship's Computer < People",
    ] {
        assert!(made.contains(want), "{made:?}");
    }
    assert!(card(&world, RIKERS).contains("google/id/1702"));
    let me = card(&world, PICARDS);
    assert!(!me.contains("google/id"), "{me}");
    let accounts = |of: &BTreeSet<String>| of.iter().filter(|n| n.starts_with("Contact")).count();
    assert_eq!(accounts(&made), 4);

    let joined = [member(BRIDGE, PICARD, PICARD_IS)];
    let made = after(&world, &joined).await;
    assert_eq!(accounts(&made), 4, "{made:?}");
    assert!(card(&world, PICARDS).contains("google/id/1701"));
    // One latchkey names by something that is no address marks nobody.
    let renamed = "UPDATE account SET id = 'work'; DELETE FROM members WHERE user = 'users/1701'";
    let changes: Vec<String> = renamed.split("; ").map(String::from).collect();
    assert_eq!(accounts(&after(&world, &changes).await), 3);
}

/// A file is named by its key whether its bytes are held or not.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_there_before_its_bytes_are() {
    let world = world().await;
    let said = json!({"attachment": [{"contentName": "log.txt", "contentType": "text/plain",
                      "attachmentDataRef": {"resourceName": "AAAABridge/log-txt"}}]});
    let owner = key(BRIDGE, 1);
    let id = GoogleChatAttachmentRow::pk_recipe(&owner, "AAAABridge/log-txt");
    let edge = format!(
        "INSERT INTO google_chat_attachments (id, owner_id, name) \
         VALUES ('{id}', '{owner}', 'AAAABridge/log-txt')"
    );
    after(&world, &[message(BRIDGE, 1, PICARD, said), edge]).await;
    let read = page(&world, BRIDGE);
    let address = "/data/tng/ingest/ref/google_chat_attachments/";
    assert!(read.contains(address), "{read}");
    assert!(read.contains("log.txt"), "{read}");
}

/// A row that will not parse is a problem, and the rest is there.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_is_a_problem() {
    let world = world().await;
    let odd = "UPDATE messages SET payload = '{\"text\": ' WHERE id LIKE '%#m2.m2'";
    let start = [
        says(BRIDGE, 1, PICARD, "Engage."),
        says(BRIDGE, 2, PICARD, "Belay that."),
        odd.to_string(),
        member(BRIDGE, PICARD, PICARD_IS),
        "UPDATE members SET payload = '{'".to_string(),
    ];
    after(&world, &start).await;
    let found = world.problems().await;
    let message = format!("undeserializable of messages:{}", key(BRIDGE, 2));
    let member = format!("undeserializable of members:{BRIDGE}/members/1701");
    assert_eq!(found, BTreeSet::from([message, member]));
    let read = page(&world, BRIDGE);
    assert!(
        read.contains("Engage.") && !read.contains("Belay"),
        "{read}"
    );
}

/// One message costs what it costs, however much its space holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_costs_the_same_in_a_larger_space() {
    let held = |i: usize| {
        let first = [
            account("me"),
            space(BRIDGE, "Bridge"),
            sender(RIKER, "Will Riker"),
        ];
        let first = first.into_iter().filter(|_| i == 0);
        first
            .chain([says(BRIDGE, i as u64 + 1, RIKER, "Status?")])
            .collect()
    };
    let change = [says(BRIDGE, 9_000, RIKER, "Nominal.")];
    costs_the_same_in_a_larger_store([world().await, world().await], held, &change, ADDS_UP).await;
}
