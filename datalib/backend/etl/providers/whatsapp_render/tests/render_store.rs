//! Whatever order a backup's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_organize_replay::World;
use datalib_etl_whatsapp::schema_raw::{full_ddl, MSGSTORE_INDEXES};
use datalib_etl_whatsapp_render::{ids, organize::Whatsapp};

/// The slice of msgstore's schema this reads, as the mirror lays it down.
const MSGSTORE: &[&str] = &[
    "CREATE TABLE jid (_id INTEGER PRIMARY KEY, user TEXT, server TEXT, raw_string TEXT)",
    "CREATE TABLE chat (_id INTEGER PRIMARY KEY, jid_row_id INTEGER, subject TEXT, \
        last_read_message_sort_id INTEGER)",
    "CREATE TABLE message (_id INTEGER PRIMARY KEY, chat_row_id INTEGER, key_id TEXT, \
        from_me INTEGER, sender_jid_row_id INTEGER, timestamp INTEGER, message_type INTEGER, \
        text_data TEXT, sort_id INTEGER)",
    "CREATE TABLE message_media (message_row_id INTEGER PRIMARY KEY, file_path TEXT, \
        mime_type TEXT, file_size INTEGER, media_caption TEXT, media_name TEXT)",
    "CREATE TABLE message_add_on (_id INTEGER PRIMARY KEY, chat_row_id INTEGER, key_id TEXT, \
        from_me INTEGER, sender_jid_row_id INTEGER, parent_message_row_id INTEGER, \
        timestamp INTEGER)",
    "CREATE TABLE message_add_on_reaction (message_add_on_row_id INTEGER PRIMARY KEY, \
        reaction TEXT)",
];

/// What only a newer WhatsApp has.
const NEWER: &[&str] = &[
    "CREATE TABLE message_location (message_row_id INTEGER PRIMARY KEY, latitude REAL, \
        longitude REAL, place_name TEXT, place_address TEXT, url TEXT, \
        live_location_final_latitude REAL, live_location_final_longitude REAL)",
    "CREATE TABLE call_log (_id INTEGER PRIMARY KEY, jid_row_id INTEGER, video_call INTEGER, \
        duration INTEGER, group_jid_row_id INTEGER NOT NULL DEFAULT 0)",
    "CREATE TABLE message_call_log (message_row_id INTEGER PRIMARY KEY, \
        call_log_row_id INTEGER NOT NULL)",
    "CREATE TABLE jid_map (lid_row_id INTEGER PRIMARY KEY, jid_row_id INTEGER)",
    "CREATE TABLE lid_display_name (lid_row_id INTEGER PRIMARY KEY, display_name TEXT)",
];

const RIKER: &str = "17015550101@s.whatsapp.net";
const TROI: &str = "100000000000108@lid";
const BRIDGE: &str = "1701@g.us";

async fn of(tables: &[&[&str]]) -> World<Whatsapp> {
    let source = Whatsapp {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    let mut ddl: Vec<String> = tables.concat().iter().map(|s| s.to_string()).collect();
    if !tables.is_empty() {
        ddl.extend(MSGSTORE_INDEXES.iter().map(|index| index.create_sql()));
    }
    ddl.extend(full_ddl());
    World::new(source, &ddl).await
}

/// Riker's chat is 1 and the bridge's is 2, each the row number of its jid;
/// Troi, a linked id, is 3.
async fn world() -> World<Whatsapp> {
    let world = of(&[MSGSTORE, NEWER]).await;
    world
        .after(&[
            &format!(
                "INSERT INTO jid (_id, user, server, raw_string) VALUES \
                 (1, '17015550101', 's.whatsapp.net', '{RIKER}'), (2, '1701', 'g.us', '{BRIDGE}'), \
                 (3, '100000000000108', 'lid', '{TROI}')"
            ),
            "INSERT INTO chat (_id, jid_row_id, subject) VALUES (1, 1, NULL), (2, 2, 'Bridge')",
        ])
        .await;
    world
}

/// The message `id` of `kind` in `chat`: the account's own where `from` is
/// 0, else from that jid.
fn said(id: i64, chat: i64, from: i64, kind: i64, text: &str) -> String {
    let at = 1_700_000_000_000 + id * 1000;
    format!(
        "INSERT INTO message (_id, chat_row_id, key_id, from_me, sender_jid_row_id, timestamp, \
                              message_type, text_data, sort_id) \
         VALUES ({id}, {chat}, 'k{id}', {from} = 0, nullif({from}, 0), {at}, {kind}, \
                 nullif('{text}', ''), {id})"
    )
}

fn page(world: &World<Whatsapp>, jid: &str) -> String {
    world.page(&ids::chat("tng", jid).uuid)
}

fn set(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| s.to_string()).collect()
}

/// A person's name is on their card and on a chat with them, and in no
/// message: a message has their handle, which changes when the backup learns
/// the number a linked id stands for.
#[tokio::test(flavor = "multi_thread")]
async fn people_are_named_and_their_numbers_learned() {
    let world = world().await;
    let made = world
        .after(&[
            &said(1, 1, 1, 0, "Report."),
            &said(2, 2, 3, 0, "I sense it, @17015550101. @999?"),
        ])
        .await;
    assert!(made.contains("WhatsApp Chat +17015550101"), "{made:?}");
    assert!(made.contains("WhatsApp Chat Bridge"), "{made:?}");
    let troi = "datalib:handle/whatsapp/100000000000108";
    assert!(
        page(&world, BRIDGE).contains(troi),
        "{}",
        page(&world, BRIDGE)
    );
    assert!(page(&world, BRIDGE).contains("@999?"), "nobody's digits");
    assert!(page(&world, BRIDGE).contains("](tel:+17015550101"));

    let entry = |jid: &str, name: &str| {
        format!(
            "INSERT OR REPLACE INTO wa_db_contacts (jid, rows) \
             VALUES ('{jid}', '[{{\"display_name\": \"{name}\"}}]')"
        )
    };
    let made = world
        .after(&[
            &entry(RIKER, "Will Riker"),
            "INSERT INTO lid_display_name (lid_row_id, display_name) VALUES (3, 'Deanna')",
        ])
        .await;
    for node in [
        "WhatsApp Chat Will Riker",
        "Contact Will Riker < People",
        "Contact Deanna < People",
    ] {
        assert!(made.contains(node), "no {node} in {made:?}");
    }
    assert!(page(&world, RIKER).contains("[Will Riker](tel:+17015550101"));

    // Troi's linked id is a number's, and that number has an entry of its own.
    let number = "17015550108@s.whatsapp.net";
    let made = world
        .after(&[
            &format!("INSERT INTO jid (_id, raw_string) VALUES (4, '{number}')"),
            "INSERT INTO jid_map (lid_row_id, jid_row_id) VALUES (3, 4)",
            &entry(number, "Deanna Troi"),
        ])
        .await;
    assert!(made.contains("Contact Deanna Troi < People"), "{made:?}");
    assert!(!made.contains("Contact Deanna < People"), "{made:?}");
    assert!(page(&world, BRIDGE).contains("tel:+17015550108"));
    assert!(!page(&world, BRIDGE).contains(troi));
}

/// Every message is drawn from the tables that say more of it, however late
/// their rows come.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_drawn_from_its_own_tables() {
    let world = world().await;
    world
        .after(&[
            &said(1, 1, 1, 90, ""),
            &said(2, 1, 0, 90, ""),
            &said(3, 1, 1, 15, ""),
            &said(4, 1, 0, 15, ""),
            &said(5, 1, 1, 5, ""),
            &said(6, 1, 0, 16, ""),
            &said(7, 1, 1, 87, ""),
            &said(8, 1, 1, 1, ""),
            &said(9, 1, 1, 99, ""),
            "INSERT INTO call_log (_id, jid_row_id, video_call, duration) \
             VALUES (10, 1, 0, 0), (11, 1, 1, 252)",
            "INSERT INTO message_call_log (message_row_id, call_log_row_id) \
             VALUES (1, 10), (2, 11)",
        ])
        .await;
    let drawn = page(&world, RIKER);
    for line in [
        "Missed voice call from",
        "Video call to",
        ", 4:12",
        "deleted a message",
        "You deleted a message",
        "Location, not in this backup",
        "Live location, not in this backup",
        "a kind Datalib cannot show yet (type 87)",
        "Photo, not in this backup",
        "sent an album",
    ] {
        assert!(drawn.contains(line), "no {line:?} in {drawn}");
    }
    let odd = format!("uncovered_type of {}", ids::chat("tng", RIKER).uuid);
    assert_eq!(world.problems().await, set(&[&odd]));

    world
        .after(&[
            "UPDATE call_log SET duration = 61 WHERE _id = 10",
            "INSERT INTO message_location (message_row_id, latitude, longitude, place_name, \
                live_location_final_latitude, live_location_final_longitude) \
             VALUES (5, 37.8, -122.47, 'Starfleet Academy', NULL, NULL), \
                    (6, 37.8, -122.47, NULL, 37.81, -122.48)",
        ])
        .await;
    let drawn = page(&world, RIKER);
    for line in ["Voice call from", ", 1:01", "Starfleet Academy", "37.81"] {
        assert!(drawn.contains(line), "no {line:?} in {drawn}");
    }
    assert!(!drawn.contains("ocation, not in this backup"), "{drawn}");
}

/// A reaction is on its message as long as the backup has it, and a file is
/// named by its path, held or not.
#[tokio::test(flavor = "multi_thread")]
async fn reactions_and_files_come_and_go() {
    let world = world().await;
    let path = "Media/WhatsApp Images/IMG-1701.jpg";
    world
        .after(&[
            &said(1, 1, 1, 1, ""),
            &format!(
                "INSERT INTO message_media (message_row_id, file_path, mime_type) \
                 VALUES (1, '{path}', 'image/jpeg')"
            ),
            "INSERT INTO message_add_on (_id, chat_row_id, key_id, from_me, \
                parent_message_row_id, timestamp) VALUES (5, 1, 'r5', 1, 1, 1700000005000)",
            "INSERT INTO message_add_on_reaction VALUES (5, '🖖')",
        ])
        .await;
    assert!(page(&world, RIKER).contains("🖖"));
    let missing = format!("fetch_failed of {}", ids::chat("tng", RIKER).uuid);
    assert_eq!(world.problems().await, set(&[&missing]));

    let folder = "Media/WhatsApp Images";
    world
        .after(&[
            "DELETE FROM message_add_on",
            "DELETE FROM message_add_on_reaction",
            &format!(
                "INSERT INTO wa_media_files (id, owner_id, name, blake3) \
                 VALUES ('{folder}#{path}', '{folder}', '{path}', '{}')",
                "5e".repeat(32)
            ),
        ])
        .await;
    assert!(!page(&world, RIKER).contains("🖖"));
    assert!(page(&world, RIKER).contains("IMG-1701.jpg"));
}

/// A caption is what its message says, whether or not the backup names the
/// file, and it was once drawn as the file's address.
#[tokio::test(flavor = "multi_thread")]
async fn a_caption_is_its_messages_text() {
    let world = world().await;
    world
        .after(&[
            &said(1, 2, 1, 1, ""),
            &said(2, 2, 1, 3, ""),
            &said(3, 2, 1, 1, "Its own words."),
            "INSERT INTO message_media (message_row_id, file_path, media_caption) VALUES \
             (1, NULL, 'The viewscreen, @100000000000108.'), \
             (2, 'Media/warp-core.mp4', 'Before the shudder.'), \
             (3, NULL, 'Its caption.')",
        ])
        .await;
    let drawn = page(&world, BRIDGE);
    assert!(drawn.contains("The viewscreen, "), "{drawn}");
    assert!(
        drawn.contains("datalib:handle/whatsapp/100000000000108"),
        "a caption names people too: {drawn}"
    );
    assert!(drawn.contains("Before the shudder."), "{drawn}");
    assert!(drawn.contains("Its own words."), "{drawn}");
    assert!(!drawn.contains("Its caption."), "{drawn}");
    assert!(!drawn.contains("(source: "), "{drawn}");

    world
        .after(&["UPDATE message_media SET media_caption = 'After it.' WHERE message_row_id = 2"])
        .await;
    let drawn = page(&world, BRIDGE);
    assert!(drawn.contains("After it."), "{drawn}");
    assert!(!drawn.contains("Before the shudder."), "{drawn}");
}

/// Each chat has a mark, in the order WhatsApp keeps its messages in, and
/// nobody's own message is unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_is_unread_past_its_mark() {
    let world = world().await;
    let mark = |at: &str| format!("UPDATE chat SET last_read_message_sort_id = {at} WHERE _id = 1");
    let unread = || {
        let page = page(&world, RIKER);
        let messages = page.lines().filter(|line| line.contains("class=\"msg "));
        messages.filter(|line| line.contains(" unread")).count()
    };
    world
        .after(&[
            &said(2, 1, 1, 0, "Report."),
            &said(3, 1, 1, 0, "Red alert."),
            &said(4, 1, 0, 0, "On my way."),
        ])
        .await;
    assert_eq!(unread(), 0, "a chat with no mark");
    world.after(&[&mark("1")]).await;
    assert_eq!(unread(), 2);
    world.after(&[&mark("2")]).await;
    assert_eq!(unread(), 1);
    world.after(&[&mark("4")]).await;
    assert_eq!(unread(), 0);
}

/// A chat whose subject is stored blank, not NULL, had a blank name, and
/// the Library titled it by its messages.
#[tokio::test(flavor = "multi_thread")]
async fn a_blank_subject_is_no_name() {
    for blank in ["", "  "] {
        let world = world().await;
        let made = world
            .after(&[
                &format!("UPDATE chat SET subject = '{blank}' WHERE _id = 1"),
                &said(1, 1, 1, 0, "Report."),
            ])
            .await;
        assert!(made.contains("WhatsApp Chat +17015550101"), "{made:?}");
    }
}

/// What no chat holds is said, and a chat the phone deleted is gone.
#[tokio::test(flavor = "multi_thread")]
async fn what_has_no_place_is_a_problem() {
    let world = world().await;
    let made = world
        .after(&[
            &said(1, 1, 1, 0, "Engage."),
            // Msgstore's seed row, a message and a notice of a chat that is
            // gone, and one in a chat with no jid.
            "INSERT INTO message (_id, chat_row_id, key_id) VALUES (20, -1, '-1')",
            &said(2, 99, 1, 0, "Red alert."),
            &said(3, 99, 0, 7, ""),
            "INSERT INTO chat (_id, jid_row_id, subject) VALUES (4, 77, 'Ten Forward')",
            &said(4, 4, 1, 0, "Tea."),
            // A second row with the first message's own key.
            &said(5, 1, 1, 0, "Engage, again."),
            "UPDATE message SET key_id = 'k1', timestamp = 1700000001000 WHERE _id = 5",
            &said(6, 1, 0, 7, ""),
            // On a message that is gone, and in a chat that is.
            "INSERT INTO message_add_on (_id, chat_row_id, key_id, from_me, \
                parent_message_row_id) VALUES (1, 1, 'r1', 1, 42), (2, 99, 'r2', 1, 1)",
            "INSERT INTO message_add_on_reaction VALUES (1, '🖖'), (2, '🖖')",
        ])
        .await;
    assert!(!made.iter().any(|n| n.contains("Ten Forward")), "{made:?}");
    let found = world.problems().await;
    let found: Vec<&str> = found.iter().map(String::as_str).collect();
    assert_eq!(
        found,
        [
            "deliberate_loss of message:3",
            "ignored of message:5",
            "no_identity of chat:4",
            "no_identity of message:2",
            "no_identity of message:4",
            "no_identity of message_add_on:1",
            "no_identity of message_add_on:2",
        ]
    );
    assert!(page(&world, RIKER).contains("Engage."));

    let made = world
        .after(&[
            "DELETE FROM message WHERE chat_row_id = 1",
            "DELETE FROM chat WHERE _id = 1",
        ])
        .await;
    assert!(!made.iter().any(|n| n.starts_with("WhatsApp")), "{made:?}");
}

/// A store no backup was mirrored into has the download's own tables and
/// none of msgstore's; an older WhatsApp's msgstore lacks a few.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_may_lack_msgstores_tables() {
    assert_eq!(of(&[]).await.after(&[]).await, set(&["People People"]));
    let older = of(&[MSGSTORE]).await;
    let made = older
        .after(&[
            &format!("INSERT INTO jid (_id, raw_string) VALUES (1, '{RIKER}')"),
            "INSERT INTO chat (_id, jid_row_id) VALUES (1, 1)",
            &said(1, 1, 1, 0, "Report."),
        ])
        .await;
    assert!(made.contains("WhatsApp Chat +17015550101"), "{made:?}");
}
