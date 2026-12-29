//! `datalib-http --read-only`: the server answers its reads and refuses every
//! other route with a 403 that names it, to a caller holding the token too.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::{router, ReadOnly};
use tower::ServiceExt;

use crate::support::{self, get_json, TEST_TOKEN};

async fn send(app: &axum::Router, method: &str, uri: &str, body: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn app(read_only: ReadOnly) -> (tempfile::TempDir, axum::Router) {
    let root = tempfile::tempdir().unwrap();
    let mut state = support::state(root.path()).await;
    state.read_only = read_only;
    (root, router(state))
}

#[tokio::test]
async fn a_read_only_server_answers_reads_and_refuses_the_rest() {
    let (_root, app) = app(ReadOnly::On).await;

    let (status, health) = get_json(&app, "/api/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["read_only"], true);
    let (status, _) = get_json(&app, "/api/ui/state/browser").await;
    assert_eq!(status, StatusCode::OK);

    for (method, uri, route) in [
        ("PUT", "/api/ui/state/browser", "/api/ui/state/{name}"),
        ("POST", "/api/ui/events", "/api/ui/events"),
        ("PUT", "/api/config", "/api/config"),
        ("POST", "/api/requests", "/api/requests"),
        ("POST", "/api/reset", "/api/reset"),
        (
            "POST",
            "/api/steps/letters/turn_off",
            "/api/steps/{id}/turn_off",
        ),
        (
            "DELETE",
            "/api/remote_media/allow/x",
            "/api/remote_media/allow/{allow_uuid}",
        ),
        ("DELETE", "/applet/a/contact/x", "/applet/{id}/{*rest}"),
        ("GET", "/metrics", "/metrics"),
    ] {
        let (status, body) = send(&app, method, uri, "{}").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
        assert!(body.contains(&format!("{method} {route}")), "{body}");
    }
}

#[tokio::test]
async fn a_server_not_read_only_takes_writes() {
    let (_root, app) = app(ReadOnly::Off).await;
    let (_, health) = get_json(&app, "/api/health").await;
    assert_eq!(health["read_only"], false);
    let (status, body) = send(&app, "PUT", "/api/ui/state/browser", "{}").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}
