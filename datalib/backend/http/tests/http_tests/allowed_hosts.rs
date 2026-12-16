//! The server answers a request sent to a loopback name, to a name the
//! operator listed, or to any name when it carries the token
//! (`datalib_http::allowed_hosts`). Every other request is refused on every
//! route but the DACTAL page's, the token's own refusal included.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use datalib_http::{router, AllowedHosts};
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};

/// The routes a page reached through its own DNS name could read without
/// the token, and some that need it.
const PATHS: [&str; 4] = ["/agent/cards.md", "/", "/api/health", "/api/config"];

async fn sent_to(app: &axum::Router, host: &str, path: &str) -> (StatusCode, String) {
    sent_with(app, host, path, &[]).await
}

async fn sent_with(
    app: &axum::Router,
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, String) {
    let mut req = Request::get(path).header(header::HOST, host);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let req = req.body(Body::empty()).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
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

/// Imbue Studio shares the app under names this server is never told, and
/// its proxy passes them on as `Host`. A server that knew one sharing
/// domain by name answered 421 to every request on the next one.
#[tokio::test]
async fn a_browser_that_opens_the_launch_url_by_any_name_is_let_in() {
    let td = tempfile::tempdir().unwrap();
    let app = router(state(td.path()).await);
    let host = "datalib.workspace.share.example";

    let launch = Request::get(format!("/?token={TEST_TOKEN}"))
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(launch).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let cookies: Vec<String> = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .collect();
    assert_eq!(cookies.len(), 2, "{cookies:?}");

    for cookie in &cookies {
        for path in PATHS {
            let (status, body) = sent_with(&app, host, path, &[("cookie", cookie)]).await;
            assert_ne!(status, StatusCode::MISDIRECTED_REQUEST, "{path}: {body}");
            assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        }
    }
}

#[tokio::test]
async fn a_header_token_is_answered_by_any_name_and_a_wrong_one_is_not() {
    let td = tempfile::tempdir().unwrap();
    let app = router(state(td.path()).await);
    let bearer = format!("Bearer {TEST_TOKEN}");
    for (name, value) in [
        ("authorization", bearer.as_str()),
        ("x-datalib-token", TEST_TOKEN),
    ] {
        let (status, body) = sent_with(&app, "any.example", "/api/health", &[(name, value)]).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
    }
    for path in PATHS {
        let wrong = [("authorization", "Bearer not-the-token")];
        let (status, body) = sent_with(&app, "evil.example", path, &wrong).await;
        assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{path}: {body}");
    }
}

/// The DACTAL page runs in an opaque origin, so its module load carries no
/// cookie; refusing it would leave the card blank under a shared name.
#[tokio::test]
async fn the_dactal_page_loads_by_any_name_with_no_session() {
    let td = tempfile::tempdir().unwrap();
    let app = router(state(td.path()).await);
    for path in ["/dactal/index.html", "/dactal/main.js"] {
        let (status, body) = sent_to(&app, "any.example", path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
    let (status, _) = sent_to(&app, "any.example", "/dactalx").await;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}
