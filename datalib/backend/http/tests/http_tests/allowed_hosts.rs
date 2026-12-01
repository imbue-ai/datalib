//! The server answers only to a request sent to a loopback name or a name
//! the operator listed (`datalib_http::allowed_hosts`), on every route,
//! the ones that need no token and the token's own refusal included.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use datalib_http::{router, AllowedHosts};
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};

/// The routes a page reached through its own DNS name could read without
/// the token, and one that needs it.
const PATHS: [&str; 5] = [
    "/agent/cards.md",
    "/dactal/index.html",
    "/",
    "/api/health",
    "/api/config",
];

async fn sent_to(app: &axum::Router, host: &str, path: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn a_request_sent_to_another_name_is_refused_before_any_route() {
    let td = tempfile::tempdir().unwrap();
    let app = router(state(td.path()).await);
    for path in PATHS {
        let (status, body) = sent_to(&app, "evil.example:8731", path).await;
        assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{path}: {body}");
        assert!(
            body.contains("\"evil.example\"")
                && body.contains("DATALIB_ALLOWED_HOSTS=evil.example"),
            "{path}: {body}"
        );
        assert!(!body.contains(TEST_TOKEN), "{path}: {body}");
    }
}

#[tokio::test]
async fn a_request_sent_to_a_loopback_name_on_any_port_reaches_the_routes() {
    let td = tempfile::tempdir().unwrap();
    let app = router(state(td.path()).await);
    for host in [
        "localhost:5173",
        "127.0.0.1:61234",
        "[::1]:8731",
        "datalib.localhost:1",
    ] {
        let (status, body) = sent_to(&app, host, "/agent/cards.md").await;
        assert_eq!(status, StatusCode::OK, "{host}: {body}");
        // Past the host check, the token check answers as it always has.
        let (status, body) = sent_to(&app, host, "/api/health").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{host}: {body}");
    }
}

#[tokio::test]
async fn a_name_the_operator_listed_reaches_the_routes() {
    let td = tempfile::tempdir().unwrap();
    let mut state = state(td.path()).await;
    state.allowed_hosts = AllowedHosts::parse("datalib.lan *.proxy.example").unwrap();
    let app = router(state);
    for host in ["datalib.lan:8731", "studio.proxy.example"] {
        let (status, body) = sent_to(&app, host, "/agent/cards.md").await;
        assert_eq!(status, StatusCode::OK, "{host}: {body}");
    }
    let (status, _) = sent_to(&app, "evil.example", "/agent/cards.md").await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}
