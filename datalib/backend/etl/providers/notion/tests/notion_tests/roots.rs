//! Roots mode mirrors what hangs under each root, found by walking down
//! from the roots rather than by a link in the root's body, and the
//! pages a root's body links. A database pasted as a root was refused
//! as "a database, not a page", a root page's sub-pages that its body
//! did not link were never found, and a first sync listed the whole
//! workspace to find them.

use datalib_etl::doltlite_raw as dr;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_notion::ingest::official::BASE;
use datalib_etl_notion::ingest::schema_raw::PAGES;
use datalib_etl_notion::ingest::RawDb;
use serde_json::{json, Value};
use tempfile::tempdir;

use crate::support::*;
use datalib_sql::test_sql;

const MISSIONS: &str = "1701d000-0000-4000-8000-000000000010";
const MISSIONS_DS: &str = "1701d000-0000-4000-8000-000000000011";
const AWAY_TEAM: &str = "1701d000-0000-4000-8000-000000000012";
const DEBRIEF: &str = "1701d000-0000-4000-8000-000000000013";
const TOGGLE: &str = "1701d000-0000-4000-8000-000000000020";
const READY_ROOM: &str = "1701d000-0000-4000-8000-000000000021";
const SICKBAY_CHART: &str = "1701d000-0000-4000-8000-000000000022";
const CREW: &str = "1701d000-0000-4000-8000-000000000030";
const CREW_DS: &str = "1701d000-0000-4000-8000-000000000031";
const UNSEEN: &str = "1701d000-0000-4000-8000-000000000032";

fn hanging_off(id: &str, parent: Value) -> Value {
    let mut p = page(id, EDITED);
    p["parent"] = parent;
    p
}

fn under_page(id: &str, parent: &str) -> Value {
    hanging_off(id, json!({"type": "page_id", "page_id": parent}))
}

const LATER: &str = "2026-09-02T00:00:00.000Z";

fn on_page(id: &str) -> Value {
    json!({"type": "page_id", "page_id": id})
}

/// A block as a children listing returns it.
fn child(id: &str, kind: &str, has_children: bool, parent: Value) -> Value {
    json!({
        "object": "block", "id": id, "type": kind, "has_children": has_children,
        "last_edited_time": EDITED, "parent": parent, kind: {"title": ""},
    })
}

fn mention(id: &str) -> String {
    format!(
        "<mention-page url=\"https://app.notion.com/p/{}\"/>",
        id.replace('-', "")
    )
}

/// The workspace: a database of missions with a row and a page under
/// it; the bridge, with a page inside a toggle on it and a mention of
/// sickbay, and links to things that are not pages (its toggle, the crew
/// database, something Notion will not show); sickbay's own sub-page,
/// and the holodeck, which nothing reaches and which alone was edited
/// after the walk down began.
fn workspace(tape: &std::path::Path) {
    let results = json!([
        {
            "object": "data_source", "id": MISSIONS_DS, "last_edited_time": EDITED,
            "parent": {"type": "database_id", "database_id": MISSIONS},
            "database_parent": {"type": "workspace", "workspace": true},
        },
        hanging_off(
            AWAY_TEAM,
            json!({"type": "data_source_id", "data_source_id": MISSIONS_DS, "database_id": MISSIONS}),
        ),
        under_page(DEBRIEF, AWAY_TEAM),
        page(BRIDGE, EDITED),
        hanging_off(READY_ROOM, json!({"type": "block_id", "block_id": TOGGLE})),
        page(SICKBAY, EDITED),
        under_page(SICKBAY_CHART, SICKBAY),
        {
            "object": "data_source", "id": CREW_DS, "last_edited_time": EDITED,
            "parent": {"type": "database_id", "database_id": CREW},
            "database_parent": {"type": "workspace", "workspace": true},
        },
    ]);
    let pages = results.as_array().unwrap().iter();
    for obj in pages.filter(|o| o["object"] == "page") {
        let id = obj["id"].as_str().unwrap();
        serve_page_object(tape, obj.clone());
        serve_comments(tape, id);
    }
    // Only the holodeck was edited since: the search finds nothing else,
    // so what the roots reach is what the walk down from them found.
    let mut searched = vec![page(HOLODECK, LATER)];
    searched.extend(results.as_array().unwrap().iter().cloned());
    // The workspace goes on past this page; a run that listed all of it
    // would ask for the next one, which the tape does not hold.
    serve_search(
        tape,
        None,
        json!(searched),
        Some("the-rest-of-the-workspace"),
    );

    serve(
        tape,
        &format!("{BASE}/blocks/{MISSIONS}"),
        child(
            MISSIONS,
            "child_database",
            false,
            json!({"type": "workspace", "workspace": true}),
        ),
    );
    serve(
        tape,
        &format!("{BASE}/databases/{MISSIONS}"),
        json!({"object": "database", "id": MISSIONS, "title": [{"plain_text": "Missions"}],
               "parent": {"type": "workspace", "workspace": true},
               "data_sources": [{"id": MISSIONS_DS, "name": "Missions"}]}),
    );
    serve_rows(tape, MISSIONS_DS, json!([results[1].clone()]));
    serve_children(
        tape,
        AWAY_TEAM,
        json!([child(DEBRIEF, "child_page", false, on_page(AWAY_TEAM))]),
    );
    serve_children(
        tape,
        BRIDGE,
        json!([child(TOGGLE, "toggle", true, on_page(BRIDGE))]),
    );
    serve_children(
        tape,
        TOGGLE,
        json!([child(
            READY_ROOM,
            "child_page",
            false,
            json!({"type": "block_id", "block_id": TOGGLE})
        )]),
    );
    serve(
        tape,
        &format!("{BASE}/blocks/{CREW}"),
        child(
            CREW,
            "child_database",
            false,
            json!({"type": "workspace", "workspace": true}),
        ),
    );
    serve_status(tape, &format!("{BASE}/blocks/{UNSEEN}"), 404);
    serve_body(
        tape,
        BRIDGE,
        &format!(
            "Senior staff to {}. See {}, {} and {}.\n",
            mention(SICKBAY),
            mention(TOGGLE),
            mention(CREW),
            mention(UNSEEN)
        ),
        false,
    );
    for id in [AWAY_TEAM, DEBRIEF, READY_ROOM, SICKBAY] {
        serve_body(tape, id, "", false);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roots_mirror_what_hangs_under_them_and_what_a_root_links() {
    let d = tempdir().unwrap();
    let (tape, store) = (d.path().join("tape"), d.path().join("s.doltlite_db"));
    workspace(&tape);
    let database_view = format!(
        "https://app.notion.com/p/enterprise/{}?v=1701d0000000400080000000000000ff",
        MISSIONS.replace('-', "")
    );
    let roots = [database_view.as_str(), BRIDGE];

    let first = run(&tape, &store, &roots).await.unwrap();
    assert!(
        problems(&store).await.is_empty(),
        "{:?}",
        problems(&store).await
    );
    let mut want = vec![AWAY_TEAM, BRIDGE, DEBRIEF, READY_ROOM, SICKBAY];
    want.sort();
    assert_eq!(
        stored_pages(&store).await,
        want,
        "the database's row and its sub-page, the root page and the page \
         in its toggle, and the page it mentions; not what hangs under that \
         one, not the links that are no page, and not the holodeck"
    );
    assert_eq!(first.new_pages, 5);

    let second = run(&tape, &store, &roots).await.unwrap();
    assert_eq!(
        second.official_requests, 3,
        "who the token acts as, the search and the trash: every page is held at the stamp it lists, \
         and the toggle was placed once"
    );
}

/// A truncated body whose hole is an inline database asked Notion for
/// the database as a page of markdown, got a 400, and so was owed
/// forever and never stored. The hole is the database's link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_in_a_truncated_body_is_linked_not_fetched() {
    let d = tempdir().unwrap();
    let (tape, store) = (d.path().join("tape"), d.path().join("s.doltlite_db"));
    let crew = CREW.replace('-', "");
    serve_search(
        &tape,
        None,
        json!([
            page(BRIDGE, EDITED),
            {
                "object": "data_source", "id": CREW_DS, "last_edited_time": EDITED,
                "title": [{"plain_text": "Crew"}],
                "parent": {"type": "database_id", "database_id": CREW},
                "database_parent": {"type": "page_id", "page_id": BRIDGE},
            },
        ]),
        None,
    );
    serve_object(&tape, BRIDGE, EDITED);
    serve_comments(&tape, BRIDGE);
    serve_body(
        &tape,
        BRIDGE,
        &format!("Duty roster: <unknown url=\"https://app.notion.com/p/x#{crew}\"/>\n"),
        true,
    );

    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert!(
        problems(&store).await.is_empty(),
        "{:?}",
        problems(&store).await
    );
    let db = RawDb::open(&store).await.unwrap();
    let bodies = db.load_page_markdown().await.unwrap();
    db.close().await;
    assert_eq!(
        bodies,
        vec![(
            BRIDGE.to_string(),
            format!(
                "Duty roster: <database url=\"https://app.notion.com/p/{crew}\">Crew</database>\n"
            )
        )]
    );
}

/// A database pasted as a root was once asked for as a page, and the
/// 400 stood as an error on `pages:<root>` after the build that places
/// it as a database: nothing asked for that page again to clear it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_root_clears_the_page_error_an_older_build_left() {
    let d = tempdir().unwrap();
    let (tape, store) = (d.path().join("tape"), d.path().join("s.doltlite_db"));
    workspace(&tape);
    let db = RawDb::open(&store).await.unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    dr::record_object_error(
        &mut tx,
        PAGES,
        MISSIONS,
        "HTTP 400: a database, not a page",
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    db.commit_all("as an older build left it").await.unwrap();
    db.close().await;
    assert_eq!(
        problems(&store).await,
        vec![row(&format!("pages:{MISSIONS}"), "error")]
    );

    run(&tape, &store, &[MISSIONS]).await.unwrap();
    assert!(
        problems(&store).await.is_empty(),
        "{:?}",
        problems(&store).await
    );
    let db = RawDb::open(&store).await.unwrap();
    let stub: Option<String> = test_sql!("SELECT id FROM pages WHERE id = ?")
        .query_scalar()
        .bind(MISSIONS)
        .fetch_optional(db.pool())
        .await
        .unwrap();
    db.close().await;
    assert_eq!(stub, None, "the empty row the failed fetch seeded goes too");
}

/// A page moved under a root after the first run is mirrored by the
/// next, which lists it because moving it edited it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_moved_under_a_root_is_mirrored_by_the_next_run() {
    let d = tempdir().unwrap();
    let (tape, store) = (d.path().join("tape"), d.path().join("s.doltlite_db"));
    serve_page(&tape, BRIDGE, EDITED, "");
    serve_search(
        &tape,
        None,
        json!([page(BRIDGE, EDITED), page(HOLODECK, EDITED)]),
        None,
    );
    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert_eq!(stored_pages(&store).await, vec![BRIDGE.to_string()]);

    let later = "2026-09-02T00:00:00.000Z";
    let mut moved = under_page(HOLODECK, BRIDGE);
    moved["last_edited_time"] = json!(later);
    serve_search(
        &tape,
        None,
        json!([moved.clone(), page(BRIDGE, EDITED)]),
        None,
    );
    serve_page_object(&tape, moved);
    serve_body(&tape, HOLODECK, "Arch.\n", false);
    serve_comments(&tape, HOLODECK);
    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert_eq!(
        stored_pages(&store).await,
        vec![BRIDGE.to_string(), HOLODECK.to_string()]
    );
    assert!(problems(&store).await.is_empty());
}

/// A walk down that a listing interrupted covers nothing and says so;
/// the run does not fall back to listing the whole workspace, and the
/// next run walks down again and clears the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_a_listing_interrupted_is_walked_again_not_searched() {
    let d = tempdir().unwrap();
    let (tape, store) = (d.path().join("tape"), d.path().join("s.doltlite_db"));
    workspace(&tape);
    serve_status(&tape, &children_url(TOGGLE), 500);

    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert_eq!(
        problems(&store).await,
        vec![row("listing:roots", "error")],
        "and no listing:search: the search past its first page was not asked for"
    );
    assert_eq!(stored_pages(&store).await, vec![BRIDGE, SICKBAY]);

    serve_children(
        &tape,
        TOGGLE,
        json!([child(
            READY_ROOM,
            "child_page",
            false,
            json!({"type": "block_id", "block_id": TOGGLE})
        )]),
    );
    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert!(
        problems(&store).await.is_empty(),
        "{:?}",
        problems(&store).await
    );
    assert_eq!(
        stored_pages(&store).await,
        vec![BRIDGE, SICKBAY, READY_ROOM]
    );
}

const LOGS: &str = "1701d000-0000-4000-8000-000000000040";
const LOGS_DS: &str = "1701d000-0000-4000-8000-000000000041";
const STARDATE: &str = "1701d000-0000-4000-8000-000000000042";
const PICARD: &str = "1701d000-0000-4000-8000-000000000033";

/// The ids `tree`, `listed_pages` and `tree_bookkeeping` hold, each sorted.
async fn tree_ids(store: &std::path::Path) -> [Vec<String>; 3] {
    let db = RawDb::open(store).await.unwrap();
    let tree = test_sql!("SELECT id FROM tree ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    let listed = test_sql!("SELECT id FROM listed_pages ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    let kept = test_sql!("SELECT id FROM tree_bookkeeping ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    [tree, listed, kept]
}

fn ids(of: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = of.iter().map(|s| s.to_string()).collect();
    v.sort();
    v
}

/// A roots source kept a `tree` row and a listed stamp for every page the
/// search listed anywhere in the workspace, so a source limited to one
/// page gathered the titles of every page edited since its first sync. A
/// row of a database outside the roots now leaves nothing, the database
/// included; a page whose parent would not fetch stays until it is
/// placed, since it may be under a root.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_outside_the_roots_leaves_no_row() {
    let d = tempdir().unwrap();
    let (tape, store) = (d.path().join("tape"), d.path().join("s.doltlite_db"));
    serve_page(&tape, BRIDGE, EDITED, "");
    let mut picard = hanging_off(
        PICARD,
        json!({"type": "data_source_id", "data_source_id": CREW_DS, "database_id": CREW}),
    );
    picard["last_edited_time"] = json!(LATER);
    let mut stardate = hanging_off(
        STARDATE,
        json!({"type": "data_source_id", "data_source_id": LOGS_DS, "database_id": LOGS}),
    );
    stardate["last_edited_time"] = json!(LATER);
    serve_search(
        &tape,
        None,
        json!([picard, stardate.clone(), page(BRIDGE, EDITED)]),
        None,
    );
    serve(
        &tape,
        &format!("{BASE}/databases/{CREW}"),
        json!({"object": "database", "id": CREW, "title": [{"plain_text": "Crew"}],
               "parent": {"type": "workspace", "workspace": true}}),
    );
    serve_status(&tape, &format!("{BASE}/databases/{LOGS}"), 500);

    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert_eq!(
        tree_ids(&store).await,
        [
            ids(&[BRIDGE, STARDATE]),
            ids(&[BRIDGE, STARDATE]),
            ids(&[BRIDGE, LOGS, STARDATE]),
        ],
        "the crew row and its database go; the log entry, whose database \
         would not fetch, stays, and so does the database's owed attempt"
    );
    assert_eq!(
        problems(&store).await,
        vec![row(&format!("tree:{LOGS}"), "error")]
    );

    serve(
        &tape,
        &format!("{BASE}/databases/{LOGS}"),
        json!({"object": "database", "id": LOGS, "title": [{"plain_text": "Captain's log"}],
               "parent": {"type": "page_id", "page_id": BRIDGE}}),
    );
    serve_page_object(&tape, stardate);
    serve_body(&tape, STARDATE, "", false);
    serve_comments(&tape, STARDATE);
    run(&tape, &store, &[BRIDGE]).await.unwrap();
    assert!(
        problems(&store).await.is_empty(),
        "{:?}",
        problems(&store).await
    );
    assert_eq!(stored_pages(&store).await, ids(&[BRIDGE, STARDATE]));
    assert_eq!(
        tree_ids(&store).await,
        [
            ids(&[BRIDGE, LOGS, STARDATE]),
            ids(&[BRIDGE, STARDATE]),
            ids(&[BRIDGE, LOGS, STARDATE]),
        ],
        "the crew row, listed again in the same minute, goes again"
    );
}
