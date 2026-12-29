//! Whatever order an export's rows come, change and go in, the nodes are the
//! ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_google_takeout::ingest::schema_raw::{
    full_ddl, ChatAttachmentRow, GeminiAttachmentRow, KeepAttachmentRow,
};
use datalib_etl_google_takeout_render::{ids, organize::Takeout};
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const SOURCE: &str = "tng";
const DATA: &str = "data@enterprise.starfleet";

async fn world() -> World<Takeout> {
    let source = Takeout {
        source_id: SOURCE.into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

/// `table`'s row `id` as an export would have it, its other columns `with`.
fn row(table: &str, id: &str, payload: Value, with: &[(&str, &str)]) -> String {
    let columns: String = with.iter().map(|(c, _)| format!(", {c}")).collect();
    let values: String = with.iter().map(|(_, v)| format!(", '{v}'")).collect();
    let payload = payload.to_string().replace('\'', "''");
    format!(
        "INSERT OR REPLACE INTO {table} (id, payload{columns}) VALUES ('{id}', '{payload}'{values})"
    )
}

fn file(table: &str, id: &str, owner: &str, name: &str) -> String {
    let blake3 = "5e".repeat(32);
    format!(
        "INSERT INTO {table} (id, owner_id, name, blake3) \
         VALUES ('{id}', '{owner}', '{name}', '{blake3}')"
    )
}

fn feed(world: &World<Takeout>, key: &str) -> String {
    world.page(&ids::feed_item(SOURCE, ids::KIND_FEED, key, None).uuid)
}

/// The kinds of problem there are, and on what.
async fn problems(world: &World<Takeout>) -> Vec<String> {
    world.problems().await.into_iter().collect()
}

fn has(page: &str, lines: &[&str]) {
    for line in lines {
        assert!(page.contains(line), "no {line:?} in {page}");
    }
}

/// Where each of `lines` is on `page`, in order.
fn in_order(page: &str, lines: &[&str]) {
    has(page, lines);
    let at: Vec<usize> = lines.iter().filter_map(|l| page.find(l)).collect();
    assert!(at.is_sorted(), "{lines:?} are at {at:?} in {page}");
}

fn names(nodes: &BTreeSet<String>, wanted: &[&str]) {
    for name in wanted {
        let is_there = nodes.iter().any(|n| n.contains(name));
        assert!(is_there, "no {name:?} in {nodes:?}");
    }
}

fn message(thread: &str, id: &str, minute: u8, with: Value) -> String {
    let mut m = json!({
        "creator": {"name": "Data", "email": DATA, "user_type": "Human"},
        "created_date": format!("Tuesday, February 11, 2025 at 11:{minute:02}:00 AM UTC"),
        "text": format!("{id} says."),
        "topic_id": thread,
        "message_id": format!("BRIDGE/{thread}/{id}"),
    });
    let with = with.as_object().unwrap().clone();
    m.as_object_mut().unwrap().extend(with);
    let id = format!("BRIDGE/{thread}/{id}");
    row("chat_messages", &id, m, &[("group_id", "Space BRIDGE")])
}

/// What a message's space, thread and account say of it comes from rows
/// that may be later than it, and change after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_message_is_drawn_from_its_space_its_thread_and_the_account() {
    let world = world().await;
    let page = || world.page(&ids::feed_item(SOURCE, ids::KIND_SPACE, "BRIDGE", None).uuid);
    let reaction = json!({"reactions": [
        {"emoji": {"unicode": "🖖"}, "reactor_emails": ["picard@enterprise.starfleet"]}]});
    let with_file = json!({"attached_files": [
        {"original_name": "spot.png", "export_name": "spot.png"}]});
    world
        .after(&[
            &message("t1", "m2", 5, reaction),
            &message("t1", "m3", 6, with_file),
        ])
        .await;
    assert!(!page().contains("In the thread"), "{}", page());
    assert_eq!(world.replies().await.len(), 0);

    world.after(&[&message("t1", "t1", 1, json!({}))]).await;
    in_order(
        &page(),
        &["t1 says.", "In the thread Data started", "m2 says."],
    );
    assert_eq!(world.replies().await.len(), 2);

    let group = |name: &str| {
        let members = json!([{"name": "Jean-Luc Picard", "email": "picard@enterprise.starfleet",
                              "user_type": "Human"}]);
        let group = json!({"name": name, "members": members, "motto": "Boldly"});
        row("chat_groups", "Space BRIDGE", group, &[])
    };
    let made = world.after(&[&group("Bridge crew")]).await;
    names(&made, &["Bridge crew"]);
    has(&page(), &["Bridge crew</h1>", "Jean-Luc Picard"]);
    let made = world.after(&[&group("Senior staff")]).await;
    names(&made, &["Senior staff"]);

    let user = json!({"user": {"name": "Data", "email": DATA, "user_type": "Human"},
                      "starred_message_ids": ["BRIDGE/t1/m2"], "unsent_drafts": [1]});
    world
        .after(&[&row("chat_users", "User 1", user, &[])])
        .await;
    has(&page(), &["Starred"]);
    let of_its_row = "uncovered_type of chat_users:User 1";
    let found = problems(&world).await;
    assert!(found.iter().any(|p| p == of_its_row), "{found:?}");
    let edge = ChatAttachmentRow::edge_id("BRIDGE/t1/m3", "spot.png");
    world
        .after(&[&file("chat_attachments", &edge, "BRIDGE/t1/m3", "spot.png")])
        .await;
    has(&page(), &["/chat_attachments/"]);

    world
        .after(&[
            "DELETE FROM chat_users",
            "DELETE FROM chat_messages WHERE id = 'BRIDGE/t1/t1'",
        ])
        .await;
    assert!(!page().contains("Starred"));
    assert!(!page().contains("In the thread"));
    let left = world.after(&["DELETE FROM chat_messages"]).await;
    assert!(left.is_empty(), "a space nobody wrote in: {left:?}");
}

/// The export calls a contact by their number until it knows their name.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_conversation_is_called_what_its_messages_call_it() {
    let world = world().await;
    let page = || {
        let key = "voice:+12025550102";
        world.page(&ids::feed_item(SOURCE, ids::KIND_VOICE_CONVERSATION, key, None).uuid)
    };
    let text = |id: &str, minute: u8, called: &str| {
        let said = json!({"kind": "text", "conversation_key": "+12025550102",
            "conversation_display": called, "body": format!("{id} says."),
            "sender": {"tel": "+12025550102"}, "is_me": false,
            "when": format!("2025-02-11T11:{minute:02}:00Z")});
        row("voice_messages", id, said, &[])
    };
    let made = world.after(&[&text("v2", 2, "+12025550102")]).await;
    names(&made, &["+12025550102"]);
    let made = world.after(&[&text("v1", 1, "William Riker")]).await;
    names(&made, &["William Riker"]);
    in_order(&page(), &["v1 says.", "v2 says."]);
    let made = world
        .after(&["DELETE FROM voice_messages WHERE id = 'v1'"])
        .await;
    assert!(!made.iter().any(|n| n.contains("Riker")), "{made:?}");
}

/// A feed is in order of date, and one entry more builds only itself and the
/// feed's own node.
#[tokio::test(flavor = "multi_thread")]
async fn a_feeds_entries_are_in_order_and_built_alone() {
    let world = world().await;
    let entry = |id: &str, day: u8| {
        let said = json!({"promptText": format!("{id} asks."), "responseHtml": "<p>Aye.</p>",
                          "attachedFiles": [{"file": "a.txt", "name": "Orders.txt"}]});
        let at = format!("2025-02-{day:02}T10:00:00-08:00");
        row("gemini_activity", id, said, &[("occurred_at", &at)])
    };
    world.after(&[&entry("late", 14), &entry("early", 3)]).await;
    in_order(
        &feed(&world, "feed:gemini"),
        &["early asks.", "Aye.", "late asks."],
    );
    let edge = GeminiAttachmentRow::edge_id("late", "a.txt");
    world
        .after(&[&file("gemini_attachments", &edge, "late", "late/a.txt")])
        .await;
    has(&feed(&world, "feed:gemini"), &["/gemini_attachments/"]);

    let watch = |id: &str, title: &str, at: &str| {
        let watched = json!({"videoTitle": title, "videoUrl": "https://www.youtube.com/watch?v=x"});
        row("youtube_watch_history", id, watched, &[("occurred_at", at)])
    };
    let channel = |id: &str, title: &str| {
        row(
            "youtube_subscriptions",
            id,
            json!({"channelTitle": title}),
            &[],
        )
    };
    let photo = json!({"title": "Risa", "description": "The beach"});
    let made = world
        .after(&[
            &watch("w1", "Warp theory", "2025-02-14T10:00:00Z"),
            &watch("w2", "Tea", "2025-02-13T10:00:00Z"),
            &channel("s1", "Riker's trombone"),
            &channel("s2", "Data's cat"),
            &row(
                "maps_photos",
                "risa.jpg",
                photo,
                &[("occurred_at", "2025-02-14T10:00:00Z")],
            ),
        ])
        .await;
    names(
        &made,
        &[
            "YouTube history",
            "YouTube subscriptions",
            "Photos and videos",
        ],
    );
    in_order(
        &feed(&world, "feed:youtube_history"),
        &["Tea", "Warp theory"],
    );
    in_order(
        &feed(&world, "feed:youtube_subscriptions"),
        &["cat", "trombone"],
    );
}

/// A map's and a book's rows each repeat what the file says of the whole,
/// which is said once, at the top.
#[tokio::test(flavor = "multi_thread")]
async fn a_map_and_a_book_say_of_themselves_what_their_rows_do() {
    let world = world().await;
    let pin = |id: &str, position: u8, name: &str| {
        let pin = json!({"map": {"name": "Shore leave", "description": "Where we go", "zoom": 3},
                         "position": position, "placemark": {"name": name}});
        row(
            "my_maps_placemarks",
            id,
            pin,
            &[("file", "Shore leave.kmz")],
        )
    };
    let made = world.after(&[&pin("p2", 1, "Risa")]).await;
    names(&made, &["Shore leave"]);
    world.after(&[&pin("p1", 0, "Pacifica")]).await;
    let page = feed(&world, "feed:my_map:Shore leave.kmz");
    in_order(&page, &["Where we go", "Pacifica", "Risa"]);
    assert_eq!(page.matches("Where we go").count(), 1);
    let found = problems(&world).await;
    assert_eq!(found.len(), 1, "the map's own unread key: {found:?}");

    let entry = |id: &str, at: &str, author: &str| {
        let entry = json!({"book": {"title": "Diplomacy", "author": author}, "section": "My notes",
                           "fields": {"book-text": format!("{id} reads.")}, "position": 0});
        let with = [("file", "Diplomacy.html"), ("occurred_at", at)];
        row("play_books_annotations", id, entry, &with)
    };
    world
        .after(&[
            &entry("b1", "2025-02-14T10:00:00Z", "Picard"),
            &entry("b2", "2025-02-13T10:00:00Z", "Picard"),
        ])
        .await;
    let page = || feed(&world, "feed:play_book:Diplomacy.html");
    in_order(&page(), &["By Picard", "b2 reads.", "b1 reads."]);
    world
        .after(&[
            &entry("b1", "2025-02-14T10:00:00Z", "Sarek"),
            &entry("b2", "2025-02-13T10:00:00Z", "Sarek"),
        ])
        .await;
    assert!(!page().contains("By Picard"), "{}", page());
}

const TEN_FORWARD: &str = "http://maps.google.com/?cid=8675309";

/// A place on a list is found starred and reviewed by Google's number for
/// it, whichever of the three comes first.
#[tokio::test(flavor = "multi_thread")]
async fn a_listed_place_says_when_it_was_starred_and_reviewed() {
    let world = world().await;
    let listed = |id: &str, position: u8, title: &str, url: &str| {
        let entry = json!({"list": "Want to go", "description": "Some day", "position": position,
                           "row": {"Title": title, "URL": url}});
        row(
            "maps_saved_lists",
            id,
            entry,
            &[("file", "Saved/Want to go.csv")],
        )
    };
    let made = world
        .after(&[
            &listed("l2", 1, "Risa", ""),
            &listed(
                "l1",
                0,
                "Ten Forward",
                "https://www.google.com/maps/place/Ten/data=!4m2!3m1!1s0x47a1cbd595522b39:0x845fed",
            ),
        ])
        .await;
    names(&made, &["Want to go", "Ten Forward", "Risa"]);
    let page = || feed(&world, "feed:saved_list:Saved/Want to go.csv");
    in_order(&page(), &["Some day", "Ten Forward", "Risa"]);
    assert!(!page().contains("Starred"));

    let place = |stars: Option<u8>| {
        json!({"type": "Feature", "geometry": {"type": "Point", "coordinates": [-0.1, 51.5]},
               "properties": {"google_maps_url": TEN_FORWARD, "five_star_rating_published": stars,
                              "location": {"name": "Ten Forward", "address": "Deck 10"}}})
    };
    let at = [("occurred_at", "2025-02-14T10:00:00Z")];
    let starred = row("maps_saved_places", "s1", place(None), &at);
    world.after(&[&starred]).await;
    has(&page(), &["Starred ", "Deck 10"]);
    has(&feed(&world, "feed:maps_starred"), &["Ten Forward"]);
    let made = world
        .after(&[&row("maps_reviews", "r1", place(Some(4)), &at)])
        .await;
    names(&made, &["Ten Forward"]);
    has(&page(), &["[Reviewed]", "★★★★☆"]);
    world
        .after(&["DELETE FROM maps_reviews", "DELETE FROM maps_saved_places"])
        .await;
    assert!(!page().contains("Reviewed") && !page().contains("Starred"));
}

fn export(feed: &str, file: &str, id: &str, at: &str, payload: Value) -> String {
    let with = [("feed", feed), ("file", file), ("occurred_at", at)];
    row("export_records", id, payload, &with)
}

/// A notebook's page is the node of its own record, so what is on it moves
/// when that comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_notebook_may_come_after_what_is_in_it() {
    let world = world().await;
    let at = "2025-04-10T08:00:01.100001Z";
    let of = |id: &str, name: &str, payload: Value| {
        export(
            "notebooklm",
            &format!("NotebookLM/Warp/{name}"),
            id,
            at,
            payload,
        )
    };
    let source = json!({"title": "Cochrane.pdf", "metadata": {}});
    let chat = json!({"turns": [{"speaker": "USER", "html": "<p>Why?</p>"},
                                {"speaker": "MODEL", "html": "<p>Because.</p>"}]});
    world
        .after(&[
            &of("c", "Chat History/Chat Session - 1.html", chat),
            &of("s", "Sources/a.pdf metadata.json", source),
        ])
        .await;
    let lines = ["data-page-title-uuid", "Cochrane.pdf", "Why?", "Because."];
    in_order(&feed(&world, "export:notebook:Warp"), &lines);

    let about = json!({"title": "Warp theory", "emoji": "🚀", "id": "nb1"});
    let made = world.after(&[&of("n", "Warp metadata.json", about)]).await;
    names(&made, &["🚀 Warp theory"]);
    let ms = 1_744_272_001_100;
    let own = ids::feed_item(SOURCE, ids::KIND_EXPORT_RECORD, "n", Some(ms));
    in_order(&world.page(&own.uuid), &lines);
    let notebooks = made.iter().filter(|n| n.starts_with("NotebookLM Notebook"));
    assert_eq!(notebooks.count(), 1, "the page it was is gone: {made:?}");
}

/// A Keep note and a list of tasks are pages of their own; what My Activity
/// logged of a product is one page, newest first.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_export_records_is_on_its_page() {
    let world = world().await;
    let at = "2025-04-10T08:00:01.100001Z";
    let note = json!({"title": "Phasers", "textContent": "Set to stun.",
                      "attachments": [{"filePath": "a.jpg", "mimetype": "image/jpeg"}]});
    let tasks = json!({"title": "Away team", "items": [
        {"id": "1", "title": "Beam down", "status": "completed"}, {"id": "2", "title": "Beam up"}]});
    let searched = |id: &str, day: u8| {
        let lines = json!([[{"text": format!("{id} searched")}]]);
        let at = format!("2025-04-{day:02}T08:00:00Z");
        let said = json!({"product": "Search", "lines": lines});
        export(
            "my_activity",
            "My Activity/Search/MyActivity.html",
            id,
            &at,
            said,
        )
    };
    let made = world
        .after(&[
            &export("keep", "Keep/Phasers.json", "k", at, note),
            &export("tasks", "Tasks/Tasks.json", "t", at, tasks),
            &searched("early", 1),
            &searched("late", 2),
        ])
        .await;
    names(
        &made,
        &["Phasers", "Away team", "Beam down", "Search activity"],
    );
    let page = feed(&world, "export:my_activity:Search");
    in_order(&page, &["newest first.", "late searched", "early searched"]);
    let when =
        |id: &str| ids::feed_item(SOURCE, ids::KIND_EXPORT_RECORD, id, Some(1_744_272_001_100));
    let note = || world.page(&when("k").uuid);
    has(&note(), &["Set to stun."]);
    has(
        &world.page(&when("t").uuid),
        &["1 of 2 tasks done", "Beam up"],
    );

    assert!(!note().contains("/keep_attachments/"));
    let edge = KeepAttachmentRow::pk_recipe("k", "a.jpg");
    world
        .after(&[&file("keep_attachments", &edge, "k", "a.jpg")])
        .await;
    has(&note(), &["/keep_attachments/"]);
}
