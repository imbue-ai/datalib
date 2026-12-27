//! What the playback tests share: a tape of TNG pages served request
//! by request, one download into a store, and the store read back.

use std::collections::HashMap;
use std::path::Path;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_notion::ingest::official::{query_body, search_body, BASE, PAGE_SIZE};
use datalib_etl_notion::ingest::{fetch, ids, FetchOptions, FetchSummary, RawDb};
use datalib_etl_notion_render::organize::Notion;
use datalib_etl_organize_replay::Rendered;
use datalib_etl_web::http::{fixture_key, HttpRequest, HttpResponse, HttpService};
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::{json_response, write_fixture};
use datalib_sql::test_sql;
use serde_json::{json, Value};

pub const BRIDGE: &str = "1701d000-0000-4000-8000-000000000001";
pub const SICKBAY: &str = "1701d000-0000-4000-8000-000000000002";
pub const HOLODECK: &str = "1701d000-0000-4000-8000-000000000003";
pub const TEN_FORWARD: &str = "1701d000-0000-4000-8000-000000000004";
pub const EDITED: &str = "2026-09-01T00:00:00.000Z";

pub fn get(url: &str) -> HttpRequest {
    HttpRequest::get(HttpService::Notion, url).header("Accept", "application/json")
}

pub fn serve(tape: &Path, url: &str, body: Value) {
    write_fixture(tape, &get(url), &json_response(&body)).unwrap();
}

pub fn page(id: &str, edited: &str) -> Value {
    json!({
        "object": "page",
        "id": id,
        "last_edited_time": edited,
        "parent": {"type": "workspace", "workspace": true},
    })
}

/// A page as the walk down from a root sees it: its object, and the
/// same page as a block with nothing under it.
pub fn serve_object(tape: &Path, id: &str, edited: &str) {
    serve_page_object(tape, page(id, edited));
}

pub fn serve_page_object(tape: &Path, obj: Value) {
    let id = obj["id"].as_str().unwrap();
    serve(tape, &format!("{BASE}/pages/{id}"), obj.clone());
    serve(tape, &format!("{BASE}/blocks/{id}"), as_block(&obj));
    serve_children(tape, id, json!([]));
}

/// A page object as `GET /v1/blocks/{id}` answers for it.
pub fn as_block(obj: &Value) -> Value {
    json!({
        "object": "block",
        "id": obj["id"],
        "type": "child_page",
        "child_page": {"title": ""},
        "has_children": false,
        "last_edited_time": obj["last_edited_time"],
        "parent": obj["parent"],
    })
}

pub fn children_url(id: &str) -> String {
    format!("{BASE}/blocks/{id}/children?page_size={PAGE_SIZE}")
}

pub fn serve_children(tape: &Path, id: &str, results: Value) {
    serve(
        tape,
        &children_url(id),
        json!({"object": "list", "results": results, "has_more": false, "next_cursor": null}),
    );
}

/// One page of a data source's rows.
pub fn serve_rows(tape: &Path, data_source: &str, rows: Value) {
    let req = HttpRequest::post_json(
        HttpService::Notion,
        format!("{BASE}/data_sources/{data_source}/query"),
        query_body(None).to_string().into_bytes(),
    )
    .header("Accept", "application/json");
    let resp = json!({"object": "list", "results": rows, "has_more": false, "next_cursor": null});
    write_fixture(tape, &req, &json_response(&resp)).unwrap();
}

pub fn serve_body(tape: &Path, id: &str, markdown: &str, truncated: bool) {
    serve(
        tape,
        &format!("{BASE}/pages/{id}/markdown"),
        json!({"object": "page_markdown", "id": id, "markdown": markdown, "truncated": truncated}),
    );
}

pub fn comments_url(id: &str) -> String {
    format!("{BASE}/comments?block_id={id}&page_size={PAGE_SIZE}")
}

pub fn serve_comments(tape: &Path, id: &str) {
    serve_comment_list(tape, id, json!([]));
}

pub fn serve_comment_list(tape: &Path, id: &str, results: Value) {
    serve(
        tape,
        &comments_url(id),
        json!({"object": "list", "results": results, "has_more": false, "next_cursor": null}),
    );
}

/// One comment on `page_id`, hanging off the page itself or off `block`.
pub fn comment(id: &str, page_id: &str, block: Option<&str>) -> Value {
    let parent = match block {
        Some(b) => json!({"type": "block_id", "block_id": b}),
        None => json!({"type": "page_id", "page_id": page_id}),
    };
    json!({
        "object": "comment",
        "id": id,
        "discussion_id": format!("d-{id}"),
        "parent": parent,
        "created_time": EDITED,
        "last_edited_time": EDITED,
        "rich_text": [{"plain_text": "Make it so."}],
    })
}

pub fn serve_page(tape: &Path, id: &str, edited: &str, markdown: &str) {
    serve_object(tape, id, edited);
    serve_body(tape, id, markdown, false);
    serve_comments(tape, id);
}

pub fn serve_search(tape: &Path, cursor: Option<&str>, results: Value, next: Option<&str>) {
    serve_listing(tape, cursor, false, results, next);
    // Every run reads the trash after the search; a tape that says
    // nothing about it has an empty one.
    let trash = tape.join("notion").join(fixture_key(&trash_req(None)));
    if cursor.is_none() && !trash.exists() {
        serve_trash(tape, None, json!([]), None);
    }
}

/// One page of the trash listing.
pub fn serve_trash(tape: &Path, cursor: Option<&str>, results: Value, next: Option<&str>) {
    serve_listing(tape, cursor, true, results, next);
}

/// The first page of the trash listing, answered with `status`.
pub fn serve_trash_status(tape: &Path, status: u16) {
    let resp = HttpResponse {
        status,
        body: format!(r#"{{"object":"error","status":{status}}}"#).into_bytes(),
        ..json_response(&json!({}))
    };
    write_fixture(tape, &trash_req(None), &resp).unwrap();
}

fn search_req(cursor: Option<&str>, in_trash: bool) -> HttpRequest {
    HttpRequest::post_json(
        HttpService::Notion,
        format!("{BASE}/search"),
        search_body(cursor, in_trash).to_string().into_bytes(),
    )
    .header("Accept", "application/json")
}

fn trash_req(cursor: Option<&str>) -> HttpRequest {
    search_req(cursor, true)
}

fn serve_listing(
    tape: &Path,
    cursor: Option<&str>,
    in_trash: bool,
    results: Value,
    next: Option<&str>,
) {
    let resp = json!({
        "object": "list",
        "results": results,
        "has_more": next.is_some(),
        "next_cursor": next,
    });
    write_fixture(tape, &search_req(cursor, in_trash), &json_response(&resp)).unwrap();
}

/// A page as the trash listing, or asking for it by id, shows it.
pub fn trashed(id: &str, edited: &str) -> Value {
    let mut p = page(id, edited);
    p["in_trash"] = json!(true);
    p
}

/// The workspace's search, one page of it: each of `ids` a page at
/// [`EDITED`] at the top of the workspace. Roots mode places pages by it.
pub fn serve_workspace(tape: &Path, ids: &[&str]) {
    let results: Vec<Value> = ids.iter().map(|id| page(id, EDITED)).collect();
    serve_search(tape, None, json!(results), None);
}

/// The first page of the search, answered with `status`.
pub fn serve_search_status(tape: &Path, status: u16) {
    let resp = HttpResponse {
        status,
        body: format!(r#"{{"object":"error","status":{status}}}"#).into_bytes(),
        ..json_response(&json!({}))
    };
    write_fixture(tape, &search_req(None, false), &resp).unwrap();
}

pub fn serve_status(tape: &Path, url: &str, status: u16) {
    let resp = HttpResponse {
        status,
        body: format!(r#"{{"object":"error","status":{status}}}"#).into_bytes(),
        ..json_response(&json!({}))
    };
    write_fixture(tape, &get(url), &resp).unwrap();
}

pub fn unserve(tape: &Path, url: &str) {
    std::fs::remove_file(tape.join("notion").join(fixture_key(&get(url)))).unwrap();
}

/// One download into `store` against `tape`, as the step runs it:
/// committed only when it returns `Ok`.
pub async fn run(tape: &Path, store: &Path, roots: &[&str]) -> anyhow::Result<FetchSummary> {
    run_with(tape, store, |o| FetchOptions {
        subtree_pages: roots.iter().map(|r| r.to_string()).collect(),
        ..o
    })
    .await
}

/// `/users/me` as a personal access token Picard owns answers it.
pub fn me() -> Value {
    json!({
        "object": "user", "id": "00000099-1701-4d00-8000-000000000099",
        "name": "Datalib", "type": "bot",
        "bot": {
            "owner": {"type": "user", "user": {
                "object": "user", "id": "00000001-1701-4d00-8000-000000000001",
                "name": "Jean-Luc Picard", "type": "person",
                "person": {"email": "jean-luc.picard@enterprise.starfleet.invalid"},
            }},
            "workspace_name": "Enterprise",
        },
    })
}

pub fn me_url() -> String {
    format!("{BASE}/users/me")
}

/// Every run asks who the token acts as; a tape that does not say is
/// answered with [`me`].
pub async fn run_with(
    tape: impl Into<playback::Playback>,
    store: &Path,
    adjust: impl FnOnce(FetchOptions) -> FetchOptions,
) -> anyhow::Result<FetchSummary> {
    let tape: playback::Playback = tape.into();
    if !tape
        .root()
        .join("notion")
        .join(fixture_key(&get(&me_url())))
        .exists()
    {
        serve(tape.root(), &me_url(), me());
    }
    let db = RawDb::open(store).await.unwrap();
    let summary = playback::scope(tape, fetch(adjust(FetchOptions::new(db.clone())))).await;
    if summary.is_ok() {
        db.commit_all("test").await.unwrap();
    }
    db.close().await;
    summary
}

pub async fn problems(store: &Path) -> Vec<(String, String)> {
    let db = RawDb::open(store).await.unwrap();
    let rows = test_sql!("SELECT scope_key, severity FROM problems ORDER BY scope_key")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    rows
}

pub fn row(key: &str, severity: &str) -> (String, String) {
    (key.to_string(), severity.to_string())
}

pub async fn stored_pages(store: &Path) -> Vec<String> {
    let db = RawDb::open(store).await.unwrap();
    let mut ids: Vec<String> = db
        .load_payloads("pages")
        .await
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    db.close().await;
    ids.sort();
    ids
}

/// `(page_id, comment_id)` for every stored comment.
pub async fn stored_comments(store: &Path) -> Vec<(String, String)> {
    let db = RawDb::open(store).await.unwrap();
    let mut out: Vec<(String, String)> =
        test_sql!("SELECT coalesce(page_id, ''), id FROM comments WHERE payload IS NOT NULL")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    db.close().await;
    out.sort();
    out
}

/// What a render makes of `store`.
pub async fn rendered(store: &Path) -> Rendered {
    let source = Notion {
        source_id: "notion".into(),
        files_in: "notion/ingest".into(),
    };
    let made = datalib_etl_organize_replay::rendered(&source, store).await;
    made.expect("the store renders")
}

/// The uuid of a page that says no time it was made.
pub fn page_uuid(id: &str) -> String {
    ids::page("notion", id, None).uuid
}

/// `(page_id, markdown)` for every stored page body.
pub async fn stored_bodies(db: &RawDb) -> Vec<(String, String)> {
    test_sql!("SELECT id, markdown FROM page_markdown WHERE markdown IS NOT NULL ORDER BY id")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap()
}

/// The words a comment hangs off, by block.
pub async fn stored_anchors(db: &RawDb) -> HashMap<String, String> {
    let anchors = test_sql!("SELECT id, plain_text FROM comment_anchors WHERE plain_text <> ''")
        .query_as()
        .fetch_all(db.pool());
    anchors.await.unwrap().into_iter().collect()
}

/// `(id, name, email)` for every stored user.
pub async fn stored_users(db: &RawDb) -> Vec<(String, Option<String>, Option<String>)> {
    test_sql!("SELECT id, name, payload ->> '$.person.email' FROM users ORDER BY id")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap()
}
