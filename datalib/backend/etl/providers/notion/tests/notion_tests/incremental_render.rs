//! The forward scan that narrows notion's render: which page and
//! thread render units a change names, through the rows still there.

use datalib_etl::progress::Progress;
use datalib_etl_notion::ingest::db::{CommentUpsert, PageMarkdownUpsert, PageUpsert, RawDb};
use datalib_etl_notion_render::render::render::render_notion;
use datalib_etl_notion_render::render::{parse_api_dir, NotionPass};
use datalib_etl_render::inputs::RawRange;
use datalib_sql::test_sql;
use serde_json::json;
use std::collections::HashSet;
use tempfile::tempdir;

const A: &str = "aaaaaaaa-1111-2222-3333-444444444444";
const B: &str = "bbbbbbbb-1111-2222-3333-444444444444";

/// The seal, not a bare `dolt_commit`: a writer works on its own branch
/// and only `commit_run` fast-forwards `main`, which is where the render
/// below reads.
async fn commit(db: &RawDb, msg: &str) -> String {
    datalib_etl::doltlite_raw::commit_run(db.pool(), msg)
        .await
        .unwrap()
        .unwrap_or_default()
}

fn page(id: &str) -> PageUpsert {
    PageUpsert {
        id: id.into(),
        last_edited_time: Some("2026-09-07T00:00:00.000Z".into()),
        payload: json!({"id": id, "object": "page"}).to_string(),
        ..Default::default()
    }
}

fn body(id: &str, md: &str) -> PageMarkdownUpsert {
    PageMarkdownUpsert {
        id: id.into(),
        markdown: md.into(),
        ..Default::default()
    }
}

async fn store_pages(db: &RawDb, rows: &[PageUpsert]) {
    let mut tx = db.pool().begin().await.unwrap();
    db.store_pages(
        &mut tx,
        rows,
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn store_bodies(db: &RawDb, rows: &[PageMarkdownUpsert]) {
    let mut tx = db.pool().begin().await.unwrap();
    for row in rows {
        db.store_body(&mut tx, row, &[], true).await.unwrap();
    }
    tx.commit().await.unwrap();
}

async fn store_comments(db: &RawDb, page_id: &str, rows: &[CommentUpsert]) {
    let mut tx = db.pool().begin().await.unwrap();
    db.store_comments(
        &mut tx,
        page_id,
        rows,
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn seed(path: &std::path::Path) -> String {
    let db = RawDb::open(path).await.unwrap();
    store_pages(&db, &[page(A), page(B)]).await;
    store_bodies(&db, &[body(A, "# A\n"), body(B, "# B\n")]).await;
    let head = commit(&db, "seed").await;
    db.close().await;
    head
}

fn ids(pages: &[serde_json::Value]) -> Vec<&str> {
    pages.iter().map(|p| p["id"].as_str().unwrap()).collect()
}

fn set(keys: &[&str]) -> HashSet<String> {
    keys.iter().map(|k| k.to_string()).collect()
}

/// The range the driver hands a warm run: a cursor to diff from and
/// its own stale set — empty, when nothing declared moved.
fn warm<'a>(cursor: &'a str, stale: &'a HashSet<String>) -> RawRange<'a> {
    RawRange {
        cursor: Some(cursor),
        pin: None,
        stale: Some(stale),
    }
}

/// The whole point: a second render with nothing changed upstream is
/// handed no render units at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_store_yields_no_pages_to_render() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    seed(&f).await;

    let cold = parse_api_dir(&f, RawRange::cold()).unwrap();
    assert_eq!(cold.pages.len(), 2, "a cold start renders everything");
    assert!(
        cold.render.is_none(),
        "no cursor means no diff was asked for"
    );
    let head = cold.head.clone().expect("a head to resume from");
    let none: HashSet<String> = HashSet::new();

    let warm = parse_api_dir(&f, warm(&head, &none)).unwrap();
    assert!(warm.pages.is_empty(), "nothing changed, so nothing renders");
    assert_eq!(warm.render, Some(HashSet::new()));
}

/// And a run where one page moved is handed exactly that page — not the
/// other, and not everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_changed_page_is_handed_to_render() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let head = seed(&f).await;
    let none: HashSet<String> = HashSet::new();

    let db = RawDb::open(&f).await.unwrap();
    store_bodies(&db, &[body(B, "# B\n\nnew paragraph\n")]).await;
    commit(&db, "edit B").await;
    db.close().await;

    let parsed = parse_api_dir(&f, warm(&head, &none)).unwrap();
    assert_eq!(parsed.render, Some(set(&[B])));
    assert_eq!(ids(&parsed.pages), vec![B], "only the edited page");
    assert!(parsed.markdown_by_page.contains_key(B));
    assert!(!parsed.markdown_by_page.contains_key(A));
}

/// A new comment names its thread, and the thread brings its page
/// along for the title — as a page to read, not one to render.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_comment_names_its_thread() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let head = seed(&f).await;
    let none: HashSet<String> = HashSet::new();

    let db = RawDb::open(&f).await.unwrap();
    store_comments(
        &db,
        A,
        &[CommentUpsert {
            id: "c1".into(),
            discussion_id: Some("d1".into()),
            page_id: Some(A.into()),
            payload: serde_json::to_string(&json!({"id": "c1", "discussion_id": "d1"})).unwrap(),
            ..Default::default()
        }],
    )
    .await;
    commit(&db, "comment on A").await;
    db.close().await;

    let parsed = parse_api_dir(&f, warm(&head, &none)).unwrap();
    assert_eq!(parsed.render, Some(set(&["d1"])));
    assert_eq!(
        ids(&parsed.pages),
        vec![A],
        "the thread's page, for its title"
    );
    assert!(!parsed.renders(A), "the page itself did not change");
    assert_eq!(parsed.comments.len(), 1);
}

/// A page's own row changing names its threads too, since they carry
/// its title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_page_names_its_threads() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");

    let db = RawDb::open(&f).await.unwrap();
    store_pages(&db, &[page(A)]).await;
    store_comments(
        &db,
        A,
        &[CommentUpsert {
            id: "c1".into(),
            discussion_id: Some("d1".into()),
            page_id: Some(A.into()),
            payload: serde_json::to_string(&json!({"id": "c1", "discussion_id": "d1"})).unwrap(),
            ..Default::default()
        }],
    )
    .await;
    let head = commit(&db, "seed with a thread").await;
    let none: HashSet<String> = HashSet::new();
    store_pages(
        &db,
        &[PageUpsert {
            last_edited_time: Some("2026-09-09T00:00:00.000Z".into()),
            ..page(A)
        }],
    )
    .await;
    commit(&db, "A edited").await;
    db.close().await;

    let parsed = parse_api_dir(&f, warm(&head, &none)).unwrap();
    assert_eq!(parsed.render, Some(set(&[A, "d1"])));
}

/// Deletion. A page the diff names whose row is gone is a render unit to
/// render with nothing in it: the processor declares it empty and the
/// driver drops its documents.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_page_is_a_render_unit_with_no_rows() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let head = seed(&f).await;
    let none: HashSet<String> = HashSet::new();

    let db = RawDb::open(&f).await.unwrap();
    test_sql!("DELETE FROM pages WHERE id = ?")
        .query()
        .bind(A)
        .execute(db.pool())
        .await
        .unwrap();
    commit(&db, "A deleted upstream").await;
    db.close().await;

    let parsed = parse_api_dir(&f, warm(&head, &none)).unwrap();
    assert_eq!(parsed.render, Some(set(&[A])));
    assert!(
        parsed.pages.is_empty(),
        "the deleted page has no rows left to render"
    );
}

/// A thread whose last comment went: the comment's row is gone, so the
/// forward scan cannot name the thread — the driver does, from the
/// `(comments, c1)` input the thread declared when it rendered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_whose_last_comment_went_is_the_drivers_to_name() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");

    let db = RawDb::open(&f).await.unwrap();
    store_pages(&db, &[page(A)]).await;
    store_bodies(&db, &[body(A, "# A\n")]).await;
    store_comments(
        &db,
        A,
        &[CommentUpsert {
            id: "c1".into(),
            discussion_id: Some("d1".into()),
            page_id: Some(A.into()),
            payload: serde_json::to_string(&json!({"id": "c1", "discussion_id": "d1"})).unwrap(),
            ..Default::default()
        }],
    )
    .await;
    let head = commit(&db, "seed with a thread").await;
    let none: HashSet<String> = HashSet::new();
    db.close().await;

    let db = RawDb::open(&f).await.unwrap();
    test_sql!("DELETE FROM comments WHERE id = 'c1'")
        .query()
        .execute(db.pool())
        .await
        .unwrap();
    commit(&db, "thread resolved away").await;
    db.close().await;

    let forward = parse_api_dir(&f, warm(&head, &none)).unwrap();
    assert_eq!(forward.render, Some(HashSet::new()));

    let stale = set(&["d1"]);
    let parsed = parse_api_dir(&f, warm(&head, &stale)).unwrap();
    assert_eq!(parsed.render, Some(set(&["d1"])));
    assert!(
        parsed.comments.is_empty(),
        "nothing left to render under it"
    );
}

fn uuid(n: usize) -> String {
    format!("{n:08x}-1111-2222-3333-444444444444")
}

fn comment(id: &str, discussion: &str, page_id: &str) -> CommentUpsert {
    CommentUpsert {
        id: id.into(),
        discussion_id: Some(discussion.into()),
        page_id: Some(page_id.into()),
        payload: serde_json::to_string(&json!({
            "id": id, "discussion_id": discussion,
            "rich_text": [{"plain_text": format!("comment {id}")}],
        }))
        .unwrap(),
        ..Default::default()
    }
}

/// A run narrowed to one edited page reads that page's row and body and
/// no other page's: the pages and bodies were once read whole on every
/// run, whatever the diff named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_narrowed_run_reads_only_the_changed_pages_rows() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let many: Vec<String> = (0..12).map(uuid).collect();
    let edited = &many[3];
    let db = RawDb::open(&f).await.unwrap();
    store_pages(&db, &many.iter().map(|id| page(id)).collect::<Vec<_>>()).await;
    let bodies: Vec<_> = many.iter().map(|id| body(id, "# page\n")).collect();
    store_bodies(&db, &bodies).await;
    let head = commit(&db, "seed").await;
    store_bodies(&db, &[body(edited, "# page\n\nnew paragraph\n")]).await;
    commit(&db, "edit one").await;
    db.close().await;
    let none: HashSet<String> = HashSet::new();

    let recording = datalib_sql_work::record_under(d.path());
    let parsed = parse_api_dir(&f, warm(&head, &none)).unwrap();
    let ran = recording.take();
    assert_eq!(parsed.render, Some(set(&[edited])));
    let rows_read = |what: &str| -> u64 {
        ran.iter()
            .filter(|r| r.sql.contains(what))
            .map(|r| r.work.rows)
            .sum()
    };
    assert_eq!(
        rows_read("json(payload) AS payload FROM pages"),
        1,
        "{ran:#?}"
    );
    assert_eq!(rows_read("markdown FROM page_markdown"), 1, "{ran:#?}");
}

/// Rendered one render unit a page — a thread apart from its page — the
/// documents are the ones a single page renders.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_unit_a_page_renders_what_one_page_does() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let db = RawDb::open(&f).await.unwrap();
    store_pages(&db, &[page(A), page(B)]).await;
    store_bodies(&db, &[body(A, "# A\n"), body(B, "# B\n")]).await;
    store_comments(&db, A, &[comment("c1", "d1", A), comment("c2", "d1", A)]).await;
    store_comments(&db, B, &[comment("c3", "d2", B)]).await;
    commit(&db, "seed").await;
    db.close().await;

    let render_all = |page: usize| {
        let f = f.clone();
        async move {
            let mut pass = NotionPass::open(&f, RawRange::cold(), page).await.unwrap();
            let mut docs: Vec<(String, String)> = Vec::new();
            let mut pages = 0;
            while pass.next_page().await.unwrap() {
                pages += 1;
                render_notion(
                    &pass.parsed,
                    "notion",
                    "step",
                    &Progress::noop(),
                    &mut |d| {
                        docs.push((d.document_uuid.clone(), format!("{d:?}")));
                        Ok(())
                    },
                )
                .unwrap();
            }
            pass.close().await;
            docs.sort();
            (pages, docs)
        }
    };
    let (one_pages, one) = render_all(usize::MAX).await;
    let (many_pages, paged) = render_all(1).await;
    assert_eq!((one_pages, many_pages), (1, 4), "two pages and two threads");
    assert_eq!(one.len(), 4);
    assert_eq!(paged, one);
}

fn titled(id: &str, title: &str, edited: &str, parent: serde_json::Value) -> PageUpsert {
    PageUpsert {
        id: id.into(),
        parent_type: parent["type"].as_str().map(String::from),
        parent_id: parent["page_id"].as_str().map(String::from),
        last_edited_time: Some(edited.into()),
        payload: json!({
            "id": id, "object": "page", "parent": parent,
            "properties": {"Name": {"type": "title", "title": [{"plain_text": title}]}},
        })
        .to_string(),
        ..Default::default()
    }
}

async fn tree_changed(db: &RawDb, from: &str, to: &str) -> Vec<String> {
    datalib_etl::doltlite_raw::changed_keys(db.pool(), "tree", from, to)
        .await
        .unwrap()
        .into_iter()
        .map(|k| k.key)
        .collect()
}

/// The path above a page reads `tree`, never its parents' `pages` rows.
/// A parent edited without being renamed must change no `tree` row, or
/// every page under it would render again on each edit to it; renamed,
/// its own row is the one change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parent_moves_its_tree_row_only_when_renamed() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let top = json!({"type": "workspace", "workspace": true});
    let under_a = json!({"type": "page_id", "page_id": A});

    let db = RawDb::open(&f).await.unwrap();
    store_pages(
        &db,
        &[
            titled(A, "Bridge", "2026-09-07T00:00:00.000Z", top.clone()),
            titled(B, "Ready room", "2026-09-07T00:00:00.000Z", under_a),
        ],
    )
    .await;
    let seeded = commit(&db, "seed").await;
    store_pages(
        &db,
        &[titled(A, "Bridge", "2026-09-08T00:00:00.000Z", top.clone())],
    )
    .await;
    let edited = commit(&db, "A edited").await;
    store_pages(
        &db,
        &[titled(A, "Main bridge", "2026-09-09T00:00:00.000Z", top)],
    )
    .await;
    let renamed = commit(&db, "A renamed").await;

    assert!(tree_changed(&db, &seeded, &edited).await.is_empty());
    assert_eq!(tree_changed(&db, &edited, &renamed).await, [A]);
    db.close().await;
}

/// The databases and unmirrored pages are emitted again when `tree` moves
/// and not otherwise, so they appear even on a store that had no page
/// when it last rendered, and a run that only edited a page's body never
/// names them by this scan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_change_names_the_tree_and_an_edit_does_not() {
    let d = tempdir().unwrap();
    let f = d.path().join("notion.doltlite_db");
    let top = json!({"type": "workspace", "workspace": true});
    let none: HashSet<String> = HashSet::new();

    let db = RawDb::open(&f).await.unwrap();
    store_pages(
        &db,
        &[titled(A, "Bridge", "2026-09-07T00:00:00.000Z", top.clone())],
    )
    .await;
    let seeded = commit(&db, "seed").await;
    store_bodies(&db, &[body(A, "# Bridge\n")]).await;
    let edited = commit(&db, "A edited").await;
    db.close().await;

    let toc = datalib_etl_notion_render::render::tree::RENDER_UNIT;
    let just_the_edit = parse_api_dir(&f, warm(&seeded, &none)).unwrap();
    assert_eq!(just_the_edit.render, Some(set(&[A])));

    let db = RawDb::open(&f).await.unwrap();
    store_pages(
        &db,
        &[titled(B, "Ready room", "2026-09-08T00:00:00.000Z", top)],
    )
    .await;
    commit(&db, "B arrived").await;
    db.close().await;

    let parsed = parse_api_dir(&f, warm(&edited, &none)).unwrap();
    assert_eq!(parsed.render, Some(set(&[B, toc])));
    assert!(parsed.tree.contains_key(A), "the whole tree, not the diff");
}
