//! Integration test for the applet **proxy**: a spawned server, a real
//! loopback socket, and the gateway's hand-written HTTP/1.1 client
//! parsing bytes a separate hand-written server produced.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::applets::AppletRegistry;
use datalib_http::frontend::frontend_dir;
use datalib_http::request_log::AppletWork;
use datalib_http::ReadOnly;
use datalib_http::{router, AppState};
use std::path::Path;
use tower::ServiceExt;

use super::{applet_command, seed_doc};
use crate::support::{get_json, state_with_applets, TEST_TOKEN};

async fn state_with(root: &Path, config_toml: &str) -> AppState {
    let cfg = datalib_config::parse(config_toml).expect("fixture config parses");
    datalib_config::validate_applets(&cfg).expect("fixture config is valid");
    let applets = AppletRegistry::build(cfg.applets, root.to_path_buf(), None, ReadOnly::Off);
    state_with_applets(root, applets).await
}

fn seed_tree(root: &Path, rel: &str, channel: &str) {
    let tree = root.join(rel);
    std::fs::create_dir_all(&tree).unwrap();
    seed_doc(
        &tree,
        "md1",
        channel,
        &[
            (0, "ann", "first thread", "2026-01-01T00:00:00Z"),
            (1, "bob", "a reply", "2026-01-01T00:01:00Z"),
        ],
    );
    seed_doc(
        &tree,
        "md2",
        channel,
        &[(0, "cid", "second thread", "2026-02-01T00:00:00Z")],
    );
}

async fn rows_read(app: &axum::Router, uri: &str) -> (Option<u64>, axum::http::HeaderMap) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let read = resp
        .extensions()
        .get::<AppletWork>()
        .expect("a proxied answer says what its applet said")
        .rows_read;
    (read, resp.headers().clone())
}

/// End to end against the shipped applet: discovery, module store,
/// lazy spawn, proxy, and the applet's own response parsing.
#[tokio::test(flavor = "multi_thread")]
async fn the_reference_applet_round_trips_through_the_gateway() {
    let tmp = tempfile::tempdir().unwrap();
    seed_tree(tmp.path(), "slack/rendered_md", "#eng");
    let cfg = format!(
        r#"
[[applets]]
id = "slack_work"
command = "{bin}"
[applets.params]
tree = "slack/rendered_md"
workspace = "Work"
"#,
        bin = applet_command()
    );
    let app = router(state_with(tmp.path(), &cfg).await);

    // The write ran without starting a server, and the namespace it
    // produced carries its own id as the component's argument.
    let (_, view) = get_json(&app, "/api/frontend").await;
    assert!(view["applet_errors"].is_null(), "{view}");
    let entry = &view["namespaces"]["slack_work"]["entries"]["channels"];
    assert_eq!(entry["component_args"], serde_json::json!(["slack_work"]));

    // Now the data call, which is what starts the process.
    let (status, body) = get_json(&app, "/applet/slack_work/channels").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["workspace"], "Work");
    assert_eq!(body["channels"][0]["name"], "#eng");
    // Two documents, three messages between them. Counting threads is
    // the regression guard: an earlier version collapsed a channel to a
    // single document, which made a busy channel look like one message.
    assert_eq!(body["channels"][0]["threads"], 2);
    assert_eq!(body["channels"][0]["messages"], 3);

    // What the applet read to answer reaches this server's request line
    // (request_log.rs), and goes no further: five messages and threads.
    let (read, headers) = rows_read(&app, "/applet/slack_work/channels").await;
    assert!(read >= Some(5), "{read:?}");
    assert!(
        !headers.contains_key(datalib_sql_work::ROWS_READ_HEADER),
        "{headers:?}"
    );

    // Level 2 lists the channel's threads, each showing its opening
    // message with the rest counted as replies — the shape the Slack
    // app has.
    let (status, body) = get_json(&app, "/applet/slack_work/channel?name=%23eng").await;
    assert_eq!(status, StatusCode::OK);
    let threads = body["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2);
    // Oldest first, the way a channel reads.
    assert_eq!(threads[0]["document_uuid"], "md1");
    assert_eq!(threads[0]["author"], "ann");
    assert_eq!(threads[0]["text"], "first thread");
    assert_eq!(
        threads[0]["replies"], 1,
        "everything after the opening message"
    );
    // A thread whose opening message is all there is has nothing to
    // expand, which is what the card keys its link on.
    assert_eq!(threads[1]["replies"], 0);

    // The channel name carries a '#', which a URL would read as a
    // fragment — so the encoding has to survive the proxy hop.
    let (_, body) = get_json(&app, "/applet/slack_work/channel?name=%23nope").await;
    assert!(body["threads"].as_array().unwrap().is_empty());

    // A 404 from the applet survives the proxy as a 404, not a 502.
    let (status, body) = get_json(&app, "/applet/slack_work/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["error"].as_str().unwrap().contains("/nope"), "{body}");

    // An applet's root answers with or without the slash, rather than the
    // app's page saying 200 to a script that left the slash off.
    let with_slash = get_json(&app, "/applet/slack_work/").await;
    assert_eq!(with_slash.0, StatusCode::NOT_FOUND, "{}", with_slash.1);
    assert_eq!(get_json(&app, "/applet/slack_work").await, with_slash);
}

/// Two instances of the reference binary over two trees: one module in
/// the store, two independently-served datasets.
#[tokio::test(flavor = "multi_thread")]
async fn two_reference_instances_share_a_module_and_serve_their_own_data() {
    let tmp = tempfile::tempdir().unwrap();
    seed_tree(tmp.path(), "work/rendered_md", "#eng");
    seed_tree(tmp.path(), "home/rendered_md", "#family");
    let bin = applet_command();
    let cfg = format!(
        r#"
[[applets]]
id = "a"
command = "{bin}"
[applets.params]
tree = "work/rendered_md"
workspace = "Work"

[[applets]]
id = "b"
command = "{bin}"
[applets.params]
tree = "home/rendered_md"
workspace = "Home"
"#,
        bin = bin
    );
    let app = router(state_with(tmp.path(), &cfg).await);

    let (_, view) = get_json(&app, "/api/frontend").await;
    let a = &view["namespaces"]["a"]["entries"]["channels"];
    let b = &view["namespaces"]["b"]["entries"]["channels"];
    // Same component, different bound argument.
    assert_eq!(a["component_hash"], b["component_hash"]);
    assert_eq!(a["component_args"], serde_json::json!(["a"]));
    assert_eq!(b["component_args"], serde_json::json!(["b"]));

    // Each namespace holds its own copy on disk; they share an
    // *address*, which is what makes them one URL in the browser.
    let hash = a["component_hash"].as_str().unwrap();
    for ns in ["a", "b"] {
        assert!(frontend_dir(tmp.path())
            .join(ns)
            .join(format!("{hash}.js"))
            .is_file());
    }

    let (_, a_body) = get_json(&app, "/applet/a/channels").await;
    let (_, b_body) = get_json(&app, "/applet/b/channels").await;
    assert_eq!(a_body["channels"][0]["name"], "#eng");
    assert_eq!(b_body["channels"][0]["name"], "#family");
}

// The client half on its own, against a listener this test owns.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;

/// A fake applet listening on a unix socket in a directory of its own
/// under `/tmp`, as the gateway places one.
struct Socket {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
}

fn one_shot_server(response: &'static [u8]) -> (Socket, std::thread::JoinHandle<String>) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path).unwrap();
    let handle = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        // Read until the head is complete, then exactly as many body
        // bytes as it declared.
        let head_end = loop {
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let n = sock.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break raw.len();
            }
            raw.extend_from_slice(&buf[..n]);
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
        let want: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())?
            })
            .unwrap_or(0);
        while raw.len() - head_end < want {
            let n = sock.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        let seen = String::from_utf8_lossy(&raw).to_string();
        sock.write_all(response).unwrap();
        sock.flush().unwrap();
        drop(sock);
        seen
    });
    (Socket { _dir: dir, path }, handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn forwards_the_callers_content_type_verbatim() {
    let (socket, seen) =
        one_shot_server(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}");
    let resp = tokio::task::spawn_blocking(move || {
        datalib_http::applets::forward(
            &socket.path,
            "POST",
            "/thing?a=1",
            Some("text/csv"),
            b"a,b\n1,2",
            Some("s3cret"),
        )
    })
    .await
    .unwrap()
    .expect("forward succeeds");

    assert_eq!(resp.status, 200);
    assert_eq!(resp.content_type, "application/json");
    assert_eq!(resp.body, b"{\"ok\":true}");

    let req = seen.join().unwrap();
    assert!(req.starts_with("POST /thing?a=1 HTTP/1.1\r\n"), "{req:?}");
    // The caller's type, not an invented one — this is the bug the
    // hardcoded `application/json` used to be.
    assert!(req.contains("Content-Type: text/csv\r\n"), "{req:?}");
    assert!(req.contains("Content-Length: 7\r\n"), "{req:?}");
    assert!(
        req.contains("x-datalib-applet-secret: s3cret\r\n"),
        "{req:?}"
    );
    assert!(req.ends_with("a,b\n1,2"), "{req:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn preserves_an_arbitrary_status_and_type() {
    let (socket, seen) = one_shot_server(
        b"HTTP/1.1 418 I'm a teapot\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nshort and stout",
    );
    let resp = tokio::task::spawn_blocking(move || {
        datalib_http::applets::forward(&socket.path, "GET", "/teapot", None, b"", None)
    })
    .await
    .unwrap()
    .expect("forward succeeds");
    assert_eq!(resp.status, 418);
    assert_eq!(resp.content_type, "text/plain; charset=utf-8");
    assert_eq!(resp.body, b"short and stout");

    let req = seen.join().unwrap();
    // A bodyless request declares neither length nor type.
    assert!(!req.contains("Content-Length"), "{req:?}");
    assert!(!req.contains("Content-Type"), "{req:?}");
}
