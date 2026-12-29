//! `POST /api/config/init` — the onboarding action that turns an empty
//! folder into a data library.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::router;
use std::path::Path;
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};

async fn call(app: &axum::Router, method: &str, uri: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// The whole onboarding step: an empty root reports no config and
/// cannot serve the grid; one POST makes it a valid, applet-declaring
/// data library.
#[tokio::test]
async fn init_turns_an_empty_root_into_a_working_library() {
    let tmp = tempfile::tempdir().unwrap();
    let app = router(state(tmp.path()).await);

    // Before: no config, and the grid's applet does not exist — the
    // reported symptom, reproduced.
    let (status, cfg) = call(&app, "GET", "/api/config").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cfg["exists"], false);
    let (status, err) = call(
        &app,
        "GET",
        "/applet/unified_grid_and_search_index/search?q=&limit=1",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(
        err["error"].as_str().unwrap().contains("no applet"),
        "{err:?}"
    );

    let (status, init) = call(&app, "POST", "/api/config/init").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(init["created"], true, "{init:?}");
    assert_eq!(init["error"], serde_json::Value::Null);

    // After: the file is there, it validates through the runner's own
    // loader (`parsed_ok` is that check, not a syntax check), and it
    // declares no sources — an empty library, as advertised.
    let written = tmp.path().join("config.toml");
    assert!(written.is_file(), "expected {}", written.display());
    assert_owner_only(&written);
    let (_, cfg) = call(&app, "GET", "/api/config").await;
    assert_eq!(cfg["exists"], true);
    assert_eq!(cfg["parsed_ok"], true, "{cfg:?}");
    assert_eq!(cfg["source_count"], 0);
    assert_eq!(cfg["has_index"], true);

    // The point of the whole exercise: the gateway now knows the
    // applet. Whether it can *run* it depends on the host — the
    // scaffold names `datalib-applet` by bare command, which resolves
    // to nothing in a sandbox and to a real binary on a dev machine
    // that installed one. Either outcome is a pass; what must be gone
    // is "no applet", the answer that sent people looking for a
    // missing feature instead of an unconfigured root.
    let (status, err) = call(
        &app,
        "GET",
        "/applet/unified_grid_and_search_index/search?q=&limit=1",
    )
    .await;
    if status == StatusCode::BAD_GATEWAY {
        let msg = err["error"].as_str().unwrap();
        assert!(!msg.contains("no applet"), "still unconfigured: {msg}");
        assert!(msg.contains("unified_grid_and_search_index"), "{msg}");
    }
}

/// Initializing twice must not overwrite the first library. The
/// endpoint is reachable from any window the user has open, and the
/// second one has no way to know the first already ran.
#[tokio::test]
async fn init_never_clobbers_an_existing_config() {
    let tmp = tempfile::tempdir().unwrap();
    let mine = "# hand-written\nsteps = []\n";
    std::fs::write(tmp.path().join("config.toml"), mine).unwrap();
    let app = router(state(tmp.path()).await);

    let (status, init) = call(&app, "POST", "/api/config/init").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(init["created"], false, "{init:?}");
    assert_eq!(init["error"], serde_json::Value::Null);
    assert_eq!(init["text"], mine);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("config.toml")).unwrap(),
        mine
    );
}

/// The config holds every source's credentials, so both writers leave
/// it readable by its owner only, whatever the umask says.
#[cfg(unix)]
fn assert_owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode,
        0o600,
        "{} is {mode:o}, not owner-only",
        path.display()
    );
}

#[cfg(not(unix))]
fn assert_owner_only(_path: &Path) {}

#[tokio::test]
async fn put_writes_the_config_owner_only() {
    let tmp = tempfile::tempdir().unwrap();
    let app = router(state(tmp.path()).await);
    let body = serde_json::json!({ "text": "steps = []\n" }).to_string();
    let resp = app
        .clone()
        .oneshot(
            Request::put("/api/config")
                .header("x-datalib-token", TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_owner_only(&tmp.path().join("config.toml"));
}

/// The loop hears of a config the server wrote from the server, not from
/// the operating system's file events: macOS delivered none for minutes
/// on 2026-12-15, and every save went unheard. Nothing here watches the
/// root, so the write itself is all that can say so.
#[tokio::test]
async fn the_loop_is_told_of_every_config_the_server_writes() {
    use datalib_supervisor_store::announce::{Listener, CONFIG_CHANGED};

    let tmp = tempfile::tempdir().unwrap();
    let app = router(state(tmp.path()).await);
    let store = datalib_supervisor_store::store::Store::open(tmp.path())
        .await
        .unwrap();
    let mut the_loop = Listener::new(&store, "test");

    let (status, init) = call(&app, "POST", "/api/config/init").await;
    assert_eq!((status, &init["created"]), (StatusCode::OK, &true.into()));
    heard(&mut the_loop, CONFIG_CHANGED, "the first config").await;

    let text = format!("# saved again\n{}", init["text"].as_str().unwrap());
    let resp = app
        .oneshot(
            Request::put("/api/config")
                .header("x-datalib-token", TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::json!({ "text": text }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    heard(&mut the_loop, CONFIG_CHANGED, "the save").await;
}

/// Wait for `line` to be announced; past the deadline, a failure naming
/// `what` nobody was told of.
async fn heard(
    listener: &mut datalib_supervisor_store::announce::Listener,
    line: &str,
    what: &str,
) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !listener.next().await.iter().any(|l| l == line) {}
    })
    .await
    .unwrap_or_else(|_| panic!("nobody announced {what}"));
}

/// A config of downloads alone, as `datalib-step examples <type> --append
/// --ingest-only` writes it, opens in the app: what has no applet to serve
/// it is one flag, not a reason to refuse the root.
#[tokio::test]
async fn a_config_with_no_index_applet_is_ready_and_says_it_has_none() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[[groups]]\nid = \"slack\"\ntype = \"slack\"\n\n[[steps]]\nid = \"slack/ingest\"\n\
         command = \"datalib-step run ingest slack\"\n",
    )
    .unwrap();
    let app = router(state(tmp.path()).await);
    let (_, cfg) = call(&app, "GET", "/api/config").await;
    assert_eq!(cfg["parsed_ok"], true, "{cfg:?}");
    assert_eq!(cfg["app_ready"], true);
    assert_eq!(cfg["has_index"], false);

    std::fs::write(tmp.path().join("config.toml"), "[[steps]]\nid = = \n").unwrap();
    let (_, cfg) = call(&app, "GET", "/api/config").await;
    assert_eq!(
        cfg["app_ready"], false,
        "a file that is no config still refuses"
    );
    assert_eq!(cfg["has_index"], false);
}
