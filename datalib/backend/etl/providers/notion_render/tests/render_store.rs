//! Whatever order a workspace's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_notion::ingest::ids;
use datalib_etl_notion::ingest::schema_raw::full_ddl;
use datalib_etl_notion_render::organize::Notion;
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World};
use serde_json::{json, Value};

const AT: &str = "2364-02-01T00:00:00.000Z";
const RIKER: &str = "00000002-1701-4d00-8000-000000000002";
const TROI: &str = "00000003-1701-4d00-8000-000000000003";

async fn world() -> World<Notion> {
    let source = Notion {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn quoted(v: &Value) -> String {
    v.to_string().replace('\'', "''")
}

fn page(id: &str, title: &str, more: Value) -> String {
    let mut said = json!({"id": id, "created_time": AT, "last_edited_time": AT,
        "last_edited_by": {"id": RIKER}, "url": format!("https://notion.test/{id}"),
        "properties": {"Name": {"type": "title", "title": [{"plain_text": title}]}}});
    let fields = said.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    let said = quoted(&said);
    format!("INSERT OR REPLACE INTO pages (id, payload) VALUES ('{id}', jsonb('{said}'))")
}

fn body(id: &str, markdown: &str) -> String {
    format!("INSERT OR REPLACE INTO page_markdown (id, markdown) VALUES ('{id}', '{markdown}')")
}

/// `id`, a page, a database or a block, in what `parent` names, or at the
/// top where that is empty.
fn tree(id: &str, kind: &str, title: &str, parent: &str) -> String {
    let above = if parent.is_empty() {
        "workspace"
    } else {
        "page_id"
    };
    let title = if title.is_empty() {
        "NULL".to_string()
    } else {
        format!("'{title}'")
    };
    format!(
        "INSERT OR REPLACE INTO tree (id, kind, title, parent_type, parent_id, created_time) \
         VALUES ('{id}', '{kind}', {title}, '{above}', '{parent}', '{AT}')"
    )
}

/// The `n`th comment, in the thread `d-1` on the block `b-1` of the page.
fn comment(n: u64, on: &str, by: &str, text: &str, more: Value) -> String {
    let at = format!("2364-02-02T00:0{n}:00.000Z");
    let mut said = json!({"created_time": at, "last_edited_time": at, "created_by": {"id": by},
                          "display_name": {"resolved_name": "Someone"},
                          "rich_text": [{"plain_text": text}]});
    let fields = said.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    let (edited, said) = (said["last_edited_time"].as_str().unwrap(), quoted(&said));
    format!(
        "INSERT OR REPLACE INTO comments (id, discussion_id, parent_type, parent_id, page_id, \
                                          created_time, last_edited_time, payload) \
         VALUES ('c-{n}', 'd-1', 'block_id', 'b-1', '{on}', '{at}', '{edited}', jsonb('{said}'))"
    )
}

fn user(id: &str, name: &str, email: &str) -> String {
    let said = quoted(&json!({"id": id, "name": name, "person": {"email": email}}));
    format!("INSERT OR REPLACE INTO users (id, name, payload) VALUES ('{id}', '{name}', jsonb('{said}'))")
}

fn me(user: &str, email: &str) -> String {
    let owner = json!({"id": user, "name": "Will Riker", "person": {"email": email}});
    let said = quoted(&json!({"bot": {"owner": {"type": "user", "user": owner}}}));
    format!("INSERT OR REPLACE INTO account (id, payload) VALUES ('bot-1', jsonb('{said}'))")
}

fn page_uuid(id: &str) -> String {
    ids::page("tng", id, Some(AT)).uuid
}

fn thread_uuid() -> String {
    ids::discussion("tng", "d-1").uuid
}

fn has(tree: &BTreeSet<String>, wanted: &[&str]) {
    for w in wanted {
        assert!(tree.contains(*w), "no {w:?} in {tree:#?}");
    }
}

fn in_order(text: &str, wanted: &[&str]) {
    let mut rest = text;
    for w in wanted {
        let at = rest
            .find(w)
            .unwrap_or_else(|| panic!("no {w:?} next in {text}"));
        rest = &rest[at + w.len()..];
    }
}

/// A page is under its database and the pages above, whichever arrives
/// first, a column between them unseen; what is above it is a node only
/// while a mirrored page is under it. A page this source does not mirror
/// says so, until it is mirrored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_is_under_the_databases_and_pages_above_it() {
    let world = world().await;
    let nodes = world
        .after(&[
            &page("p-log", "Stardate 41153", json!({})),
            &tree("p-log", "page", "Stardate 41153", "db"),
            &tree("elsewhere", "unmirrored_page", "Elsewhere", ""),
            &tree("empty", "database", "Empty", "elsewhere"),
        ])
        .await;
    let alone = ["Notion Page Stardate 41153".to_string()];
    assert_eq!(
        nodes,
        BTreeSet::from(alone.clone()),
        "as far up as is known"
    );

    let nodes = world
        .after(&[
            &tree("wiki", "unmirrored_page", "Wiki", ""),
            &tree("column", "block", "", "wiki"),
            &tree("db", "database", "Logs", "column"),
        ])
        .await;
    let placed = [
        "Notion Database Logs < Wiki",
        "Notion Page Stardate 41153 < Logs",
        "Notion Page Wiki",
    ];
    assert_eq!(nodes, placed.map(String::from).into());
    let (wiki, db) = (page_uuid("wiki"), ids::database("tng", "db").uuid);
    let log = world.page(&page_uuid("p-log"));
    let path = format!("[Wiki](datalib:node/{wiki}) › [Logs](datalib:node/{db})");
    assert!(log.contains(&path), "{log}");
    let absent = world.page(&wiki);
    assert!(
        absent.contains("outside what this source mirrors"),
        "{absent}"
    );

    let nodes = world
        .after(&[
            &tree("db", "database", "Captain logs", "column"),
            &tree("wiki", "page", "Wiki", ""),
            &page("wiki", "Wiki", json!({})),
        ])
        .await;
    has(
        &nodes,
        &["Notion Database Captain logs < Wiki", "Notion Page Wiki"],
    );
    let log = world.page(&page_uuid("p-log"));
    assert!(log.contains("[Captain logs]"), "{log}");
    let mirrored = world.page(&wiki);
    assert!(!mirrored.contains("outside what"), "{mirrored}");

    let nodes = world.after(&["DELETE FROM pages WHERE id = 'p-log'"]).await;
    assert_eq!(nodes, BTreeSet::from(["Notion Page Wiki".to_string()]));
}

/// A heading is a node under the heading above it, and its part of the page
/// is its own; what is above the first heading is the page's. A page with
/// no body shows its properties, and one in the trash says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_reads_as_its_body_and_each_heading_is_a_node() {
    let world = world().await;
    let status = json!({"Status": {"type": "status", "status": {"name": "Green"}}});
    world
        .after(&[&page("p-1", "x", json!({ "properties": status }))])
        .await;
    let text = || world.page(&page_uuid("p-1"));
    assert!(text().contains("| Status | Green |"), "{}", text());

    let markdown = "Intro\n# Mission\nOrders\n## Day 1\nArrival\n# Crew\nWorf";
    let nodes = world
        .after(&[
            &page("p-1", "Bridge", json!({"in_trash": true})),
            &body("p-1", markdown),
        ])
        .await;
    let headings = [
        "Heading Crew < Bridge",
        "Heading Day 1 < Mission",
        "Heading Mission < Bridge",
        "Notion Page Bridge",
    ];
    assert_eq!(nodes, headings.map(String::from).into());
    in_order(
        &text(),
        &[
            "Bridge",
            "Notion's trash",
            "Intro",
            "# Mission",
            "Orders",
            "## Day 1",
            "Arrival",
            "# Crew",
            "Worf",
        ],
    );

    let nodes = world
        .after(&[
            &page("p-1", "Bridge", json!({})),
            &body("p-1", "# Crew\nData"),
        ])
        .await;
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    assert!(!text().contains("trash"), "{}", text());
}

/// A page a body mentions is called what it is called now, and a file is at
/// its key in the blob store, held or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_names_the_pages_people_and_files_in_it() {
    let world = world().await;
    let handbook = "1a2b3c4d-0000-4000-8000-000000001701";
    let slot = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/viewscreen.png";
    let markdown = format!(
        "See <mention-page url=\"https://app.notion.com/p/{}\"/> by \
         <mention-user url=\"user://{TROI}\"/>\n![shot]({slot})",
        handbook.replace('-', "")
    );
    world
        .after(&[&page("p-1", "Bridge", json!({})), &body("p-1", &markdown)])
        .await;
    let text = || world.page(&page_uuid("p-1"));
    assert!(text().contains("Untitled"), "a page unknown: {}", text());
    assert!(text().contains("tng/ingest"), "{}", text());
    assert!(!text().contains(slot), "nothing loads there: {}", text());

    let known = tree(handbook, "page", "Handbook", "");
    let troi = user(TROI, "Deanna Troi", "troi@enterprise.test");
    world.after(&[&known, &troi]).await;
    let handbook_is = format!("[Handbook](datalib:node/{})", page_uuid(handbook));
    assert!(text().contains(&handbook_is), "{}", text());
    assert!(
        text().contains("[Deanna Troi](mailto:troi@enterprise.test"),
        "{}",
        text()
    );

    let renamed = tree(handbook, "page", "Operations", "");
    world.after(&[&renamed]).await;
    assert!(text().contains("[Operations]"), "{}", text());
}

/// A thread is a document in its page that opens with what it hangs off,
/// its comments by when they were written; one on a page that is not held
/// is no document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_is_in_its_page_and_its_comments_in_order() {
    let world = world().await;
    let nodes = world
        .after(&[&comment(2, "p-1", RIKER, "Aye.", json!({}))])
        .await;
    assert_eq!(nodes, BTreeSet::new(), "its page is not held");

    let nodes = world
        .after(&[
            &page("p-1", "Handbook", json!({})),
            &tree("p-1", "page", "Handbook", ""),
        ])
        .await;
    has(
        &nodes,
        &[
            "Notion Comment Thread Aye. < Handbook",
            "Notion Comment c-2 < Aye.",
        ],
    );

    let first = comment(1, "p-1", TROI, "Recalibrate?", json!({}));
    let anchor = "INSERT INTO comment_anchors (id, plain_text) VALUES ('b-1', 'Warp core')";
    let nodes = world.after(&[&first, anchor]).await;
    has(
        &nodes,
        &[
            "Notion Comment Thread Recalibrate? < Handbook",
            "Notion Comment c-1 < Recalibrate?",
            "Notion Comment c-2 < Recalibrate?",
        ],
    );
    let text = || world.page(&thread_uuid());
    in_order(&text(), &["> Warp core", "Recalibrate?", "Aye."]);
    assert!(!text().contains("deleted upstream"), "{}", text());

    let gone = json!({"original_content_deleted": true});
    world
        .after(&[&comment(2, "p-1", RIKER, "Belay that.", gone)])
        .await;
    in_order(
        &text(),
        &[
            "> Warp core",
            "deleted upstream",
            "Recalibrate?",
            "Belay that.",
        ],
    );

    let nodes = world
        .after(&["DELETE FROM comments WHERE id = 'c-1'"])
        .await;
    has(&nodes, &["Notion Comment Thread Belay that. < Handbook"]);
    let nodes = world.after(&["DELETE FROM comments"]).await;
    assert_eq!(nodes, BTreeSet::from(["Notion Page Handbook".to_string()]));
}

/// Whoever wrote something is named by their card, so it reads their name
/// of today, or, with no card, by what the comment calls them. Whoever the
/// token acts for has a card with or without a row in `users`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn people_are_named_by_their_cards() {
    let world = world().await;
    let email = "riker@enterprise.test";
    let nodes = world
        .after(&[
            &page("p-1", "Handbook", json!({})),
            &tree("p-1", "page", "Handbook", ""),
            &comment(1, "p-1", RIKER, "Aye.", json!({})),
            &format!("INSERT INTO users (id) VALUES ('{RIKER}')"),
        ])
        .await;
    assert!(
        !nodes.contains("People People"),
        "no one has a card: {nodes:?}"
    );
    let text = || world.page(&thread_uuid());
    assert!(text().contains("Someone"), "{}", text());

    let nodes = world.after(&[&user(RIKER, "William Riker", email)]).await;
    has(&nodes, &["Contact William Riker < People"]);
    assert!(text().contains("[William Riker](mailto:"), "{}", text());

    let nodes = world
        .after(&[&user(RIKER, "Captain Riker", email), &me(RIKER, email)])
        .await;
    has(&nodes, &["Contact Captain Riker < People"]);
    assert!(text().contains("[Captain Riker](mailto:"), "{}", text());
    assert_eq!(nodes.iter().filter(|n| n.starts_with("Contact")).count(), 1);

    let nodes = world.after(&["DELETE FROM users"]).await;
    has(&nodes, &["Contact Will Riker < People"]);
}

/// A row that will not read is a problem of its own and stops no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_that_will_not_read_is_a_problem() {
    let world = world().await;
    let nodes = world
        .after(&[
            &page("p-1", "Handbook", json!({})),
            "INSERT INTO pages (id, payload) VALUES ('p-2', 'no')",
        ])
        .await;
    has(&nodes, &["Notion Page Handbook"]);
    let unread = BTreeSet::from(["undeserializable of pages:p-2".to_string()]);
    assert_eq!(world.problems().await, unread);
}

/// One page costs what it costs, however many are beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_costs_the_same_in_a_larger_workspace() {
    let made = |id: &str| {
        let rows = [
            page(id, "Orders", json!({})),
            body(id, "Engage."),
            tree(id, "page", "Orders", "p-top"),
        ];
        rows.to_vec()
    };
    let held = |i: usize| {
        let first = [
            page("p-top", "Bridge", json!({})),
            tree("p-top", "page", "Bridge", ""),
            user(RIKER, "Will Riker", "riker@tng.example"),
        ];
        let first = first.into_iter().filter(|_| i == 0);
        first.chain(made(&format!("p-{i}"))).collect()
    };
    let worlds = [world().await, world().await];
    costs_the_same_in_a_larger_store(worlds, held, &made("p-new"), &[]).await;
}
