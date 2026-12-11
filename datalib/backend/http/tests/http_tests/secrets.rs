//! `GET /api/secrets`, `PUT`/`DELETE /api/secrets/{name}`: a pasted value
//! goes into `system/secrets/<name>` and never comes back out.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::router;
use tower::ServiceExt;

use crate::support::{get_json, state, TEST_TOKEN};

async fn call(app: &axum::Router, method: &str, uri: &str, body: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

/// A put value is in the step's file, the list names it and not its
/// value, and a delete takes it away.
#[tokio::test]
async fn a_secret_is_set_listed_without_its_value_and_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let app = router(state(tmp.path()).await);
    let value = "bat_listed-never";

    assert_eq!(
        call(
            &app,
            "PUT",
            "/api/secrets/beeper.token",
            &format!("{value}\n")
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("system/secrets/beeper.token")).unwrap(),
        value
    );

    let (status, listed) = get_json(&app, "/api/secrets").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["name"], "beeper.token", "{listed}");
    assert!(listed[0]["set_at"].is_string(), "{listed}");
    assert!(!listed.to_string().contains(value), "{listed}");

    assert_eq!(
        call(&app, "DELETE", "/api/secrets/beeper.token", "").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, "DELETE", "/api/secrets/beeper.token", "").await,
        StatusCode::NOT_FOUND
    );
    let (_, listed) = get_json(&app, "/api/secrets").await;
    assert_eq!(listed, serde_json::json!([]));
}

/// A name that could leave the folder, or a value that is only
/// whitespace, writes nothing.
#[tokio::test]
async fn a_bad_name_or_an_empty_value_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let app = router(state(tmp.path()).await);
    assert_eq!(
        call(&app, "PUT", "/api/secrets/..config", "v").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "PUT", "/api/secrets/Token", "v").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "PUT", "/api/secrets/token", " \n").await,
        StatusCode::BAD_REQUEST
    );
    assert!(!tmp.path().join("system/secrets").exists());
}
