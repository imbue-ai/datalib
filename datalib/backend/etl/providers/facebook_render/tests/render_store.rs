//! Whatever order an export's records come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl::doltlite_raw::wire_payload_table_ddl;
use datalib_etl_facebook::ingest::schema_raw::{
    store_ddl, ALBUMS_TABLE, COMMENTS_TABLE, FRIENDS_TABLE, GROUPS_JOINED_TABLE, GROUP_POSTS_TABLE,
    MESSENGER_MESSAGES_TABLE, MESSENGER_THREADS_TABLE, POSTS_TABLE, POST_EDITS_TABLE,
    PROFILE_TABLE, REACTIONS_TABLE,
};
use datalib_etl_facebook_render::ids;
use datalib_etl_facebook_render::organize::Facebook;
use datalib_etl_facebook_render::raw::{OtherFile, NAMED};
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

/// 2369-03, in seconds.
const MARCH: i64 = 12_598_000_000;
const SEARCHES: &str = "logged_information_search_your_search_history";
const COOKIES: &str = "security_and_login_information_device_login_cookies";

async fn world() -> World<Facebook> {
    let others = [SEARCHES, COOKIES];
    let tables = NAMED.iter().map(|t| t.name).chain(others);
    let ddl = tables.map(|name| wire_payload_table_ddl(name, &[]));
    let ddl: Vec<String> = store_ddl().into_iter().chain(ddl).collect();
    let others = others.map(OtherFile::named).to_vec();
    let source = Facebook::of("tng".into(), "tng/ingest".into(), others);
    World::new(source, &ddl).await
}

fn row(table: &str, id: &str, payload: Value) -> String {
    let payload = payload.to_string().replace('\'', "''");
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{payload}'))")
}

fn delete(table: &str, id: &str) -> String {
    format!("DELETE FROM {table} WHERE id = '{id}'")
}

/// `table` was read from the file `path`.
fn read_from(table: &str, path: &str) -> String {
    format!(
        "INSERT INTO ingested_files (scope, rel_path, blake3, size_bytes, last_finished_at_utc) \
         VALUES ('facebook/{table}', '{path}', 'x', 1, '2369-03-01T00:00:00Z')"
    )
}

fn owner(name: &str) -> String {
    let profile = json!({"profile_v2": {"name": {"full_name": name}}});
    row(PROFILE_TABLE, "me", profile)
}

fn post(id: &str, at: i64, said: &str) -> String {
    let said = json!({"timestamp": at, "data": [{"post": said}]});
    row(POSTS_TABLE, id, said)
}

fn edit(id: &str, at: i64, said: &str) -> String {
    let said = json!({"timestamp": at, "label_values": [{"label": "Text", "value": said}]});
    row(POST_EDITS_TABLE, id, said)
}

fn thread(id: &str, folder: &str, participants: &[&str]) -> String {
    let listed: Vec<Value> = participants.iter().map(|n| json!({"name": n})).collect();
    let thread = json!({"title": participants[0], "participants": listed});
    let said = json!({"thread_id": id, "folder": folder, "thread": thread});
    row(MESSENGER_THREADS_TABLE, id, said)
}

fn message(id: &str, by: &str, said: &str) -> String {
    let (thread, at) = id.split_once(':').expect("a message id");
    let at: i64 = at.split_once(':').expect("a message id").0.parse().unwrap();
    let said = json!({"sender_name": by, "content": said, "timestamp_ms": at});
    let said = json!({"thread_id": thread, "message": said});
    row(MESSENGER_MESSAGES_TABLE, id, said)
}

fn set(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|s| s.to_string()).collect()
}

fn at(page: &str, what: &str) -> usize {
    page.find(what)
        .unwrap_or_else(|| panic!("no {what:?} in {page}"))
}

/// The places in `made`.
fn places(made: &BTreeSet<String>) -> Vec<&str> {
    let places = [
        "Facebook Inbox ",
        "Facebook Group ",
        "Facebook Export Folder ",
    ];
    let is_place = |n: &&str| places.iter().any(|p| n.starts_with(p));
    made.iter().map(String::as_str).filter(is_place).collect()
}

/// An edit names no post, so one that comes later, and a post that goes,
/// change what is folded where.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_is_above_the_post_it_is_of_and_outlives_it() {
    let world = world().await;
    let now = "Tea in Ten Forward, Earl Grey, hot.";
    world
        .after(&[&owner("Jean-Luc Picard"), &post("p", MARCH, now)])
        .await;
    let page = || world.page(&ids::post("tng", "p").uuid);
    assert!(!page().contains("Another version"));
    world
        .after(&[
            &edit("e1", MARCH, "Tea in Ten Forward, Earl Grey."),
            &edit("e2", MARCH + 60, now).replace("{\"label_", "{\"mood\":\"calm\",\"label_"),
        ])
        .await;
    let shown = page();
    let (_, body) = shown.split_once("</h1>").expect("a heading");
    assert!(at(body, "Earl Grey.") < at(body, now), "{body}");
    assert_eq!(body.matches(now).count(), 1, "{body}");
    // Not shown, for it is the text now; what it says that is not read is.
    let unread = format!("uncovered_type of {}", ids::post("tng", "p").uuid);
    assert_eq!(world.problems().await, set(&[&unread]));

    let made = world.after(&[&delete(POSTS_TABLE, "p")]).await;
    let posts = made.iter().filter(|n| n.starts_with("Facebook Post Tea"));
    assert_eq!(posts.count(), 1, "{made:?}");
    let gone = world.page(&ids::post("tng", "e2").uuid);
    at(
        &gone,
        "The last saved version of a post the export no longer has.",
    );
    assert!(at(&gone, "Another version") < at(&gone, "The last saved"));

    let left = world
        .after(&[&format!("DELETE FROM {POST_EDITS_TABLE}")])
        .await;
    assert_eq!(left, set(&[]));
}

/// The one record that names the account.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_name_is_on_everything_the_account_wrote() {
    let world = world().await;
    let comment = json!({"timestamp": MARCH, "data": [{"comment": {"comment": "Agreed."}}]});
    world
        .after(&[
            &owner("Jean-Luc Picard"),
            &post("p", MARCH, "Engage."),
            &row(COMMENTS_TABLE, "c", comment),
        ])
        .await;
    world.after(&[&owner("Locutus")]).await;
    for document in [ids::post("tng", "p"), ids::feed("tng", "comments")] {
        let shown = world.page(&document.uuid);
        at(&shown, "Locutus");
        assert!(!shown.contains("Picard"), "{shown}");
    }
}

/// A group post names its group in a sentence, and the group is known by a
/// record of another file, which can come later.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_post_goes_to_its_group_once_the_group_is_known() {
    let world = world().await;
    let said = json!({"timestamp": MARCH, "data": [{"post": "Saurian brandy, anyone?"}],
                      "title": "Jean-Luc Picard posted in Ten Forward Regulars."});
    let joined = |name: &str| json!({"data": [{"name": name}]});
    let made = world.after(&[&row(GROUP_POSTS_TABLE, "g", said)]).await;
    assert_eq!(places(&made), Vec::<&str>::new());
    let document = ids::post("tng", "g").uuid;
    let nowhere = set(&[&format!("not_found of {document}")]);
    assert_eq!(world.problems().await, nowhere);

    let forward = row(GROUPS_JOINED_TABLE, "1", joined("Ten Forward"));
    let made = world.after(&[&forward]).await;
    assert_eq!(places(&made), ["Facebook Group Ten Forward"]);
    // The longest name the sentence has is the group's.
    let regulars = row(GROUPS_JOINED_TABLE, "2", joined("Ten Forward Regulars"));
    let made = world.after(&[&regulars]).await;
    assert_eq!(places(&made), ["Facebook Group Ten Forward Regulars"]);
    let held = "Facebook Post Saurian brandy, anyone? < Ten Forward Regulars";
    assert!(made.contains(held), "{made:?}");
    assert_eq!(world.problems().await, set(&[]));
}

/// The export has one reaction in two files, the sentence in one and the
/// link in the other.
#[tokio::test(flavor = "multi_thread")]
async fn the_records_of_one_reaction_are_one_node() {
    let world = world().await;
    let labels = json!({"timestamp": MARCH, "label_values": [
        {"label": "Reaction", "value": "Like"},
        {"label": "URL", "value": "https://www.facebook.com/will.riker/posts/1"},
    ]});
    let title = "Jean-Luc Picard liked William Riker's post.";
    let data = json!({"timestamp": MARCH, "title": title,
                      "data": [{"reaction": {"reaction": "LIKE"}}]});
    let feed = ids::feed("tng", "reactions").uuid;
    let made = world.after(&[&row(REACTIONS_TABLE, "1", labels)]).await;
    assert_eq!(made.len(), 2, "the feed and the reaction: {made:?}");
    assert!(!world.page(&feed).contains(title));
    let made = world.after(&[&row(REACTIONS_TABLE, "2", data)]).await;
    assert_eq!(made.len(), 2, "{made:?}");
    let shown = world.page(&feed);
    at(&shown, title);
    at(&shown, "will.riker/posts/1");
    world.after(&[&delete(REACTIONS_TABLE, "1")]).await;
    assert!(!world.page(&feed).contains("will.riker"));
    let left = world.after(&[&delete(REACTIONS_TABLE, "2")]).await;
    assert_eq!(left, set(&[]), "no reactions, no feed");
}

#[tokio::test(flavor = "multi_thread")]
async fn comments_are_in_the_order_they_were_made() {
    let comment = |id: &str, at: Option<i64>, said: &str| {
        let said = json!({"timestamp": at, "data": [{"comment": {"comment": said}}]});
        row(COMMENTS_TABLE, id, said)
    };
    let world = world().await;
    world
        .after(&[
            &comment("a", None, "Sometime."),
            &comment("b", Some(MARCH + 60), "Aye."),
        ])
        .await;
    world.after(&[&comment("c", Some(MARCH), "Engage.")]).await;
    let shown = world.page(&ids::feed("tng", "comments").uuid);
    let order = ["Engage.", "Aye.", "Sometime."].map(|said| at(&shown, said));
    assert!(order.is_sorted(), "{shown}");
}

/// A photo can be listed before its file is stored.
#[tokio::test(flavor = "multi_thread")]
async fn an_albums_photo_shows_its_file_once_there_is_one() {
    let world = world().await;
    let album = json!({"name": "Ten Forward Nights", "mood": "calm",
                       "photos": [{"uri": "m/1.png", "creation_timestamp": MARCH}]});
    let edge = |blake3: &str| {
        format!(
            "INSERT OR REPLACE INTO media_blobs (id, owner_id, name, blake3) \
             VALUES ('a#m/1.png', 'a', 'm/1.png', {blake3})"
        )
    };
    world
        .after(&[&row(ALBUMS_TABLE, "a", album), &edge("NULL")])
        .await;
    let document = ids::album("tng", "a").uuid;
    let page = || world.page(&document);
    assert!(!page().contains("blob_missing"));
    let unread = format!("uncovered_type of {document}");
    assert_eq!(world.problems().await, set(&[&unread]));
    world.after(&[&edge("printf('%064d', 0)")]).await;
    let lost = format!("blob_missing of {document}");
    assert_eq!(world.problems().await, set(&[&unread, &lost]));
}

/// A message is in a conversation by its id, and the conversation's record
/// says where that is and who the deleted accounts in it are.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_waits_for_its_conversation() {
    let world = world().await;
    let later = message("7:0000000002000:0", "Facebook user", "Second.");
    let made = world.after(&[&later]).await;
    assert!(!made.iter().any(|n| n.contains("Second.")), "{made:?}");
    let lost = "not_found of messenger_messages:7:0000000002000:0";
    assert_eq!(world.problems().await, set(&[lost]));

    world
        .after(&[
            &thread("7", "inbox", &["Facebook user", "Worf"]),
            &message("7:0000000001000:0", "Worf", "First."),
        ])
        .await;
    assert_eq!(world.problems().await, set(&[]));
    let page = || world.page(&ids::conversation("tng", "7").uuid);
    let shown = page();
    assert!(at(&shown, "First.") < at(&shown, "Second."), "{shown}");
    at(&shown, "handle/facebook/deleted/7");

    // Two deleted accounts cannot be told apart.
    let listed = ["Facebook user", "Worf", ""];
    let made = world
        .after(&[&thread("7", "archived_threads", &listed)])
        .await;
    at(&page(), "one of 2 deleted accounts here");
    assert_eq!(places(&made), ["Facebook Inbox Messenger · archived"]);

    let left = world.after(&[&delete(MESSENGER_THREADS_TABLE, "7")]).await;
    assert!(left.iter().all(|n| n.starts_with("Problem")), "{left:?}");
    assert_eq!(world.problems().await.len(), 2, "one a message");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_friend_is_a_card_in_the_people_of_the_source() {
    let world = world().await;
    let friend = |name: &str| json!({"name": name, "timestamp": MARCH});
    let made = world
        .after(&[&row(FRIENDS_TABLE, "f", friend("Beverly Crusher"))])
        .await;
    assert_eq!(made.len(), 2, "{made:?}");
    let made = world
        .after(&[&row(FRIENDS_TABLE, "f", friend("Beverly Howard"))])
        .await;
    let card = "Contact Beverly Howard < ";
    assert!(made.iter().any(|n| n.starts_with(card)), "{made:?}");
    let left = world.after(&[&delete(FRIENDS_TABLE, "f")]).await;
    assert_eq!(left, set(&[]));
}

/// A file is a page where its folder and its name are ones that may be
/// shown; what is not shown is counted.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_a_page_unless_it_may_hold_a_secret() {
    let world = world().await;
    let search = |said: &str| json!({"title": said, "timestamp": MARCH});
    let made = world
        .after(&[
            &row(SEARCHES, "1", search("Risa")),
            &read_from(
                SEARCHES,
                "logged_information/search/your_search_history.json",
            ),
            &row(COOKIES, "1", json!({"cookie": "tng-browser-cookie"})),
            &read_from(
                COOKIES,
                "security_and_login_information/device_login_cookies.json",
            ),
        ])
        .await;
    assert_eq!(places(&made), ["Facebook Export Folder Logged information"]);
    let pages = made
        .iter()
        .filter(|n| n.starts_with("Facebook Export Page"));
    assert_eq!(pages.count(), 1, "{made:?}");
    let unshown = "deliberate_loss of unrendered_tables:all";
    assert_eq!(world.problems().await, set(&[unshown]));

    let made = world
        .after(&[
            &row(SEARCHES, "2", search("Vulcan")),
            &format!("DELETE FROM {COOKIES}"),
        ])
        .await;
    let page = "Your search history";
    for said in ["Risa", "Vulcan"] {
        let record = format!("Facebook Export Record {said} < {page}");
        assert!(made.contains(&record), "{made:?}");
    }
    assert_eq!(world.problems().await, set(&[]));
}

/// A payload that is not JSON is said, and what it is of is not shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_does_not_read_is_a_problem() {
    let world = world().await;
    let made = world
        .after(&[
            &post("a", MARCH, "Engage."),
            &post("b", MARCH, "Make it so."),
            &format!("UPDATE {POSTS_TABLE} SET payload = 'no JSON' WHERE id = 'b'"),
        ])
        .await;
    assert!(made.iter().any(|n| n.contains("Engage.")), "{made:?}");
    assert!(!made.iter().any(|n| n.contains("Make it so.")), "{made:?}");
    let unread = format!("undeserializable of {POSTS_TABLE}:b");
    assert_eq!(world.problems().await, set(&[&unread]));
}
