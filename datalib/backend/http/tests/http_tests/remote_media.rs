//! The allow-list of what a person let a document load (issue #648), and
//! the check that says which of a document's references a row covers.

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use datalib_core::app_store::AppStore;
use datalib_http::{router, ApiToken, AppState};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

const TOKEN: &str = "remote-media-itest";

/// A `document` row covers only what is asked about for that document.
#[tokio::test]
async fn a_document_row_covers_requests_made_for_that_document() {
    let (_root, app) = app().await;
    let url = "https://risa.example/pic.png";
    let (status, _, _) = call(
        &app,
        post_json(
            "/api/remote_media/allow",
            r#"{"scope":"document","key":"doc-1"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, body) = call(
        &app,
        post_json(
            "/api/remote_media/check",
            &format!(
                r#"{{"document":"doc-1","source":"mail","urls":["{url}","//other.example/x.png","not a url"]}}"#
            ),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let allowed = answer["allowed"].as_array().unwrap();
    // Everything asked for under doc-1 is covered by its row; what is
    // not an absolute http(s) URL (the page makes `//host` absolute
    // before asking) is not.
    assert_eq!(allowed.len(), 1, "{answer}");
    assert_eq!(allowed[0]["url"], url);
    assert_eq!(allowed[0]["rule"]["scope"], "document");
    let (_, _, body) = call(
        &app,
        post_json(
            "/api/remote_media/check",
            &format!(r#"{{"document":"doc-2","urls":["{url}"]}}"#),
        ),
    )
    .await;
    let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer["allowed"].as_array().unwrap().len(), 0);
}

/// The allow-list round trip: a POST is one row however often it is
/// repeated, the list is a typed table, and a DELETE takes it out.
#[tokio::test]
async fn allows_are_posted_listed_and_deleted() {
    let (_root, app) = app().await;
    let post = |body: &'static str| {
        Request::post("/api/remote_media/allow")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let (status, _, body) = call(&app, post(r#"{"scope":"host","key":"cdn.example"}"#)).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let first: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let (status, _, body) = call(&app, post(r#"{"scope":"host","key":"cdn.example"}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    let again: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(first["allow_uuid"], again["allow_uuid"]);
    let (status, _, _) = call(&app, post(r#"{"scope":"source","key":"mail"}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = call(&app, post(r#"{"scope":"planet","key":"risa"}"#)).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "an unknown scope is refused"
    );
    let (status, _, _) = call(&app, post(r#"{"scope":"host","key":"  "}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, body) = call(&app, get_req("/api/remote_media/allow")).await;
    assert_eq!(status, StatusCode::OK);
    let table: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(table["row_key"], "allow_uuid");
    assert_eq!(table["rows"].as_array().unwrap().len(), 2);

    let id = first["allow_uuid"].as_str().unwrap();
    let del = |id: &str| {
        Request::delete(format!("/api/remote_media/allow/{id}"))
            .body(Body::empty())
            .unwrap()
    };
    let (status, _, _) = call(&app, del(id)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = call(&app, del(id)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, _, body) = call(&app, get_req("/api/remote_media/allow")).await;
    let table: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let rows = table["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["scope"], "source");
}

/// A `record` allow is what a source's ingest step reads as a file to
/// fetch despite its size limit: posted here, it reaches that step's
/// reader and no other source's. A key that names no source and file is
/// refused.
#[tokio::test]
async fn a_record_allow_reaches_its_sources_ingest() {
    let (root, app) = app().await;
    let (status, _, body) = call(
        &app,
        post_json(
            "/api/remote_media/allow",
            r#"{"scope":"record","key":"slack-enterprise/F_DELTA_SHIELD"}"#,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    for bad in ["F_DELTA_SHIELD", "slack-enterprise/", "/F_DELTA_SHIELD"] {
        let body = format!(r#"{{"scope":"record","key":"{bad}"}}"#);
        let (status, _, _) = call(&app, post_json("/api/remote_media/allow", &body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    let rows = datalib_core::asked_for::allow_rows(&root).await.unwrap();
    let asked = |source: &str| app_schema::remote_media::files_asked_for(&rows, source);
    assert_eq!(
        asked("slack-enterprise"),
        std::collections::HashSet::from(["F_DELTA_SHIELD".to_string()])
    );
    assert!(asked("discord-holodeck").is_empty());
}

fn get_req(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

fn post_json(path: &str, body: &str) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn app() -> (PathBuf, axum::Router) {
    let root: Arc<PathBuf> = Arc::new(
        tempfile::TempDir::with_prefix("datalib-http-remote-itest-")
            .expect("create tempdir")
            .keep(),
    );
    let store = AppStore::open(root.as_path())
        .await
        .expect("open app stores");
    let state = AppState {
        root: root.clone(),
        sync: datalib_http::supervisor::SyncControl::new(root.clone()),
        app: Arc::new(store),
        root_tx: tokio::sync::broadcast::channel(16).0,
        echoes: Default::default(),
        usage: Default::default(),
        map_tiles: Default::default(),
        newer_root: Vec::new(),
        shutting_down: Default::default(),
        applets: Arc::new(datalib_http::applets::AppletRegistry::build(
            Vec::new(),
            (*root).clone(),
            None,
            Default::default(),
        )),
        api_token: ApiToken::from_value(TOKEN, root.as_path()),
        frame_ancestors: Default::default(),
        allowed_hosts: Default::default(),
        read_only: Default::default(),
    };
    ((*root).clone(), router(state))
}

async fn call(
    app: &axum::Router,
    mut req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    req.headers_mut()
        .insert("x-datalib-token", HeaderValue::from_static(TOKEN));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 64 << 20)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}
