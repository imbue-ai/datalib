//! `GET /api/pipeline/model_starts`: whether the search model is slow every
//! time it starts, which the app raises a toast on.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::router;
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};

#[tokio::test]
async fn slow_starts_in_a_row_are_said_and_a_quick_one_ends_it() {
    let td = tempfile::tempdir().unwrap();
    let app = router(state(td.path()).await);
    let asked = || async {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/pipeline/model_starts")
                    .header("x-datalib-token", TEST_TOKEN)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["always_slow_ms"].clone()
    };
    let start = |ms| {
        datalib_runtime::model_starts::record(td.path(), "MTL0", Duration::from_millis(ms)).unwrap()
    };
    assert!(asked().await.is_null());
    for ms in [5_600, 5_200] {
        start(ms);
        assert!(asked().await.is_null());
    }
    start(5_100);
    assert_eq!(asked().await, 5_100);
    start(330);
    assert!(asked().await.is_null());
}
