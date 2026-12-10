//! A save (`PUT /api/config`) runs each step's `--check` on its params
//! the way a sync would, through `datalib-pipeline check --stdin --json`:
//! a step that refuses its params keeps the text from being written, and
//! a warning is reported and the text written.

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

/// A program that takes `--check`, which runs `step.sh` in the data root.
const TEXT: &str = "[[programs]]\ncommand = \"sh\"\nverbs = [\"check\"]\n\n\
                    [[steps]]\nid = \"weather/ingest\"\ncommand = \"sh step.sh\"\n\
                    [steps.params]\nstaton = \"KSFO\"\n";

async fn put(root: &Path, text: &str) -> serde_json::Value {
    let app = datalib_http::router(crate::support::state(root).await);
    let body = serde_json::json!({ "text": text }).to_string();
    let resp = app
        .oneshot(
            Request::put("/api/config")
                .header("x-datalib-token", crate::support::TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_step_that_refuses_its_params_keeps_the_save_from_being_written() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("step.sh"),
        "[ \"$1\" = --check ] || exit 9\necho 'unknown field `staton`' >&2\nexit 1\n",
    )
    .unwrap();
    let verdict = put(tmp.path(), TEXT).await;
    assert_eq!(verdict["ok"], false, "{verdict}");
    let diagnostics = verdict["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{verdict}");
    assert_eq!(diagnostics[0]["severity"], "rejected", "{verdict}");
    assert_eq!(diagnostics[0]["line"], 9, "{verdict}");
    assert!(
        verdict["error"].as_str().unwrap().contains("staton"),
        "{verdict}"
    );
    assert!(!tmp.path().join("config.toml").exists());
}

#[tokio::test]
async fn a_warning_from_a_step_is_reported_and_the_save_written() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("step.sh"),
        "[ \"$1\" = --check ] || exit 9\n\
         echo '{\"event\":\"outcome\",\"warnings\":[\"staton does nothing\"]}'\n",
    )
    .unwrap();
    let verdict = put(tmp.path(), TEXT).await;
    assert_eq!(verdict["ok"], true, "{verdict}");
    let diagnostics = verdict["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{verdict}");
    assert_eq!(diagnostics[0]["severity"], "warning", "{verdict}");
    assert_eq!(
        diagnostics[0]["message"], "staton does nothing",
        "{verdict}"
    );
    let written = std::fs::read_to_string(tmp.path().join("config.toml")).unwrap();
    assert!(written.contains("id = \"weather/ingest\""), "{written}");
}
