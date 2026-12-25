//! Whatever order a backup's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_organize_replay::World;
use datalib_etl_sms_backup_restore::ingest::schema_raw::full_ddl;
use datalib_etl_sms_backup_restore_render::{ids, organize::Sms};
use serde_json::json;

const TROI: &str = "+12025550103";

async fn world() -> World<Sms> {
    let source = Sms {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn row(table: &str, id: &str, key: &str, payload: serde_json::Value) -> String {
    format!(
        "INSERT OR REPLACE INTO {table} (id, payload, conversation_key) \
         VALUES ('{id}', jsonb('{payload}'), '{key}')"
    )
}

/// A text from Troi, whom the phone shows as `shown`.
fn text(id: &str, date: Option<i64>, body: &str, shown: &str) -> String {
    let payload = json!({"date": date, "is_me": false, "address": TROI, "body": body,
                         "conversation_display": shown, "attachments": []});
    row("sms_messages", id, TROI, payload)
}

fn call(id: &str, date: i64, shown: &str) -> String {
    let payload = json!({"date": date, "call_type": "missed", "number": TROI, "duration": 0,
                         "conversation_display": shown});
    row("sms_calls", id, TROI, payload)
}

fn set(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| s.to_string()).collect()
}

fn page(world: &World<Sms>, key: &str) -> String {
    world.page(&ids::conversation("tng", key).uuid)
}

fn at(page: &str, what: &str) -> usize {
    page.find(what)
        .unwrap_or_else(|| panic!("no {what:?} in {page}"))
}

/// The texts and calls of a number are one conversation in time order, one
/// with no date first, called by the name whichever of them gives; it goes
/// with the last of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_is_all_that_shares_its_number() {
    let world = world().await;
    let made = world
        .after(&[
            &text("b", Some(3_000), "Counselor?", TROI),
            &text("a", None, "Sometime.", TROI),
        ])
        .await;
    let conversation = format!("SMS Conversation {TROI}");
    assert!(made.contains(&conversation), "{made:?}");
    // The one row that names her comes last, and is a call.
    let made = world.after(&[&call("c", 2_000, "Deanna Troi")]).await;
    assert!(made.contains("SMS Conversation Deanna Troi"), "{made:?}");
    let shown = page(&world, TROI);
    let order = ["Sometime.", "Missed call", "Counselor?"].map(|what| at(&shown, what));
    assert!(order.is_sorted(), "{shown}");
    let made = world.after(&["DELETE FROM sms_calls"]).await;
    assert!(made.contains(&conversation), "{made:?}");
    let left = world.after(&["DELETE FROM sms_messages"]).await;
    assert_eq!(left, set(&[]));
}

/// Who a group is, only its messages say.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_is_named_after_its_members_until_a_contact_names_it() {
    let key = "+1202555010312025550105";
    let mms = |id: &str, shown: &str| {
        let payload = json!({"date": 1_000, "is_me": true, "text": "Report.", "attachments": [],
                             "address": format!("{TROI}~+12025550105"),
                             "conversation_display": shown,
                             "addrs": [{"address": "+12025550100", "type": 137}]});
        row("sms_messages", id, key, payload)
    };
    let world = world().await;
    let made = world.after(&[&mms("a", key)]).await;
    let members = format!("SMS Conversation {TROI}, +12025550105");
    assert!(made.contains(&members), "{made:?}");
    let made = world.after(&[&mms("b", "Deanna, Geordi")]).await;
    assert!(made.contains("SMS Conversation Deanna, Geordi"), "{made:?}");
    let made = world
        .after(&["DELETE FROM sms_messages WHERE id = 'b'"])
        .await;
    assert!(made.contains(&members), "{made:?}");
}

/// A read mark and a file's bytes can come in a later run than their
/// message.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_mark_and_a_file_reach_their_message() {
    let world = world().await;
    let payload = json!({"date": 1_000, "is_me": false, "address": TROI, "text": "Look.",
                         "conversation_display": TROI, "attachments": ["a/image000001.gif"]});
    let unread = "INSERT INTO read_marks (id, read) VALUES ('a', 0)";
    world
        .after(&[&row("sms_messages", "a", TROI, payload), unread])
        .await;
    let shown = page(&world, TROI);
    at(&shown, " unread");
    // Where the file is does not wait for its bytes; that they are lost is
    // said.
    at(&shown, "/ref/sms_attachments/");
    assert_eq!(world.problems().await, set(&[]));
    world
        .after(&[
            "UPDATE read_marks SET read = 1",
            "INSERT INTO sms_attachments (id, owner_id, name, blake3) \
             VALUES ('a#a/image000001.gif', 'a', 'a/image000001.gif', \
                     printf('%064d', 0))",
        ])
        .await;
    let shown = page(&world, TROI);
    assert!(!shown.contains(" unread"), "{shown}");
    let found = world.problems().await;
    assert!(
        found.iter().any(|p| p.starts_with("blob_missing")),
        "{found:?}"
    );
}

/// A payload that is not JSON is said, and its message is not shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_that_does_not_read_is_a_problem() {
    let world = world().await;
    let made = world
        .after(&[
            &text("a", Some(1_000), "Counselor?", TROI),
            &text("b", Some(2_000), "Anyone?", TROI),
            "UPDATE sms_messages SET payload = 'no JSON' WHERE id = 'b'",
        ])
        .await;
    assert!(made.contains("SMS Message a < +12025550103"), "{made:?}");
    assert!(!made.iter().any(|n| n.starts_with("SMS Message b")));
    let unread = set(&["undeserializable of sms_messages:b"]);
    assert_eq!(world.problems().await, unread);
}
