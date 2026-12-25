//! Whatever order a backup's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_organize_replay::World;
use datalib_etl_signal::ingest::schema_raw::full_ddl;
use datalib_etl_signal_render::{ids, organize::Signal};
use datalib_signal_backup::backup::{self, chat_item::Item};

const RIKER: &str = "e164:+17015550101";
const BRIDGE: &str = "group:1701";

async fn world() -> World<Signal> {
    let source = Signal {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn recipient(id: &str, name: &str, phone: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO recipients (id, payload, display_name, phone) \
         VALUES ('{id}', jsonb('{{}}'), '{name}', nullif('{phone}', ''))"
    )
}

fn chat() -> String {
    format!(
        "INSERT INTO chats (id, payload, recipient_id) VALUES ('{BRIDGE}', jsonb('{{}}'), '{BRIDGE}')"
    )
}

fn message(author: &str, sent: i64, text: &str, quotes: Option<u64>) -> String {
    let quote = quotes.map(|sent| backup::Quote {
        target_sent_timestamp: Some(sent),
        ..Default::default()
    });
    let said = Item::StandardMessage(backup::StandardMessage {
        text: Some(backup::Text {
            body: text.into(),
            ..Default::default()
        }),
        quote,
        ..Default::default()
    });
    let frame = serde_json::to_string(&backup::ChatItem {
        item: Some(said),
        ..Default::default()
    });
    format!(
        "INSERT INTO chat_items (id, payload, chat_id, author_id, date_sent) \
         VALUES ('{BRIDGE}#{author}#{sent}', jsonb('{}'), '{BRIDGE}', '{author}', {sent})",
        frame.unwrap()
    )
}

fn set(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| s.to_string()).collect()
}

fn page(world: &World<Signal>) -> String {
    world.page(&ids::chat("tng", BRIDGE).uuid)
}

/// A name is on the card alone, and a chat's own on the chat: neither is in
/// a message, except of someone who has nothing else to go by.
#[tokio::test(flavor = "multi_thread")]
async fn people_and_chats_are_renamed() {
    let world = world().await;
    let made = world
        .after(&[
            &recipient(RIKER, "Will Riker", "+17015550101"),
            &recipient("pni:0a", "Q", ""),
            &recipient(BRIDGE, "Bridge", ""),
            &chat(),
            &message(RIKER, 1_000, "Report.", None),
            &message("pni:0a", 2_000, "Mon capitaine!", None),
        ])
        .await;
    assert!(made.contains("Contact Will Riker < People"), "{made:?}");
    assert!(page(&world).contains("Q"));
    let renamed = world
        .after(&[
            &recipient(RIKER, "Number One", "+17015550101"),
            &recipient("pni:0a", "The Q", ""),
            &recipient(BRIDGE, "Main Bridge", ""),
        ])
        .await;
    assert!(renamed.contains("Contact Number One < People"));
    assert!(renamed.contains("Signal Chat Main Bridge"), "{renamed:?}");
    assert!(page(&world).contains("The Q"));
}

/// A quote held before the message it answers is linked once that comes,
/// and not once another was sent at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn a_quote_finds_its_message_whenever_that_comes() {
    let world = world().await;
    let start = [
        recipient(BRIDGE, "Bridge", ""),
        chat(),
        message(RIKER, 2_000, "As I said.", Some(1_000)),
    ];
    let linked = set(&["As I said. -> Status?"]);
    world.after(&start.each_ref().map(String::as_str)).await;
    assert_eq!(world.replies().await, set(&[]));
    world
        .after(&[&message(RIKER, 1_000, "Status?", None)])
        .await;
    assert_eq!(world.replies().await, linked);
    world.after(&[&message("self", 1_000, "Well?", None)]).await;
    assert_eq!(world.replies().await, set(&[]));
    world
        .after(&["DELETE FROM chat_items WHERE author_id = 'self'"])
        .await;
    assert_eq!(world.replies().await, linked);
    world
        .after(&["DELETE FROM chat_items WHERE date_sent = 1000"])
        .await;
    assert_eq!(world.replies().await, set(&[]));
}

/// Messages of a chat the backup does not hold are not shown, and that is
/// a problem until it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_that_is_missing_is_a_problem() {
    let world = world().await;
    let made = world
        .after(&[
            &recipient(BRIDGE, "Bridge", ""),
            &message(RIKER, 1_000, "Anyone?", None),
        ])
        .await;
    assert!(!made.iter().any(|n| n.starts_with("Signal")), "{made:?}");
    let missing = set(&["no_identity of chats:group:1701"]);
    assert_eq!(world.problems().await, missing);
    let made = world.after(&[&chat()]).await;
    assert!(made.contains("Signal Chat Bridge"), "{made:?}");
    assert_eq!(world.problems().await, set(&[]));
}

/// A frame this build cannot read, and an ACI that is none, are said.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_is_a_problem() {
    let world = world().await;
    let bad_aci = r#"{"destination":{"Contact":{"aci":[1,2,3]}}}"#;
    world
        .after(&[
            &recipient(BRIDGE, "Bridge", ""),
            &chat(),
            &recipient(RIKER, "Will Riker", "+17015550101"),
            &format!("UPDATE recipients SET payload = jsonb('{bad_aci}') WHERE id = '{RIKER}'"),
            &message(RIKER, 1_000, "Report.", None),
            "UPDATE chat_items SET payload = jsonb('{\"item\":7}')",
        ])
        .await;
    let found = world.problems().await;
    assert!(
        found.contains(&format!("coercion_failed of recipients:{RIKER}")),
        "{found:?}"
    );
    let frame = format!("undeserializable of chat_items:{BRIDGE}#{RIKER}#1000");
    assert!(found.contains(&frame), "{found:?}");
}
