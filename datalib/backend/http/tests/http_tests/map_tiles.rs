//! `/api/map_tiles`: the places map's OpenStreetMap settings, and its
//! tiles as this server keeps them. A stand-in tile host on loopback
//! plays tile.openstreetmap.org and counts what it was asked, so nothing
//! here reaches the network.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use datalib_http::map_tiles::MapTiles;
use datalib_http::{router, AppState};
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::test_sql;
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nthe world at zoom 0";
const ETAG: &str = "\"world-v1\"";

/// What the stand-in host answers, and how often it sent the bytes, a
/// 304 and a 503.
#[derive(Default)]
struct Upstream {
    cache_control: Mutex<&'static str>,
    failing: Mutex<bool>,
    bytes_sent: AtomicUsize,
    unchanged_sent: AtomicUsize,
    failures_sent: AtomicUsize,
}

impl Upstream {
    fn answer_with(&self, cache_control: &'static str) {
        *self.cache_control.lock().unwrap() = cache_control;
    }
    fn fail(&self) {
        *self.failing.lock().unwrap() = true;
    }
    fn sent(&self) -> (usize, usize) {
        (
            self.bytes_sent.load(Ordering::SeqCst),
            self.unchanged_sent.load(Ordering::SeqCst),
        )
    }
}

async fn tile(State(up): State<Arc<Upstream>>, headers: HeaderMap) -> axum::response::Response {
    if *up.failing.lock().unwrap() {
        up.failures_sent.fetch_add(1, Ordering::SeqCst);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let cache = [
        (header::CACHE_CONTROL, *up.cache_control.lock().unwrap()),
        (header::ETAG, ETAG),
    ];
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v == ETAG)
    {
        up.unchanged_sent.fetch_add(1, Ordering::SeqCst);
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    up.bytes_sent.fetch_add(1, Ordering::SeqCst);
    (cache, [(header::CONTENT_TYPE, "image/png")], PNG).into_response()
}

/// A machine with one library, whose switch is on, and its tile store.
async fn server(machine: &Path) -> (axum::Router, Arc<Upstream>) {
    let (app, up) = server_as_found(machine).await;
    turn_on(&app).await;
    (app, up)
}

async fn turn_on(app: &axum::Router) {
    let (status, _) = call(app, "PUT", "/api/map_tiles", r#"{"on":true}"#).await;
    assert_eq!(status, StatusCode::OK);
}

/// The same, its settings as they are.
async fn server_as_found(machine: &Path) -> (axum::Router, Arc<Upstream>) {
    serve(&machine.join("library"), &machine.join("tiles")).await
}

/// A server for the library `root` with its tiles in `tiles`, which come
/// from a stand-in host.
async fn serve(root: &Path, tiles: &Path) -> (axum::Router, Arc<Upstream>) {
    let up = Arc::new(Upstream::default());
    up.answer_with("max-age=3600");
    let host = axum::Router::new()
        .route("/{z}/{x}/{y}", axum::routing::get(tile))
        .with_state(up.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, host).await.unwrap() });
    let local = RemotePolicy {
        allow_private: true,
    };
    std::fs::create_dir_all(root).unwrap();
    let map_tiles = MapTiles::open_from(root, tiles, &origin, local).await;
    map_tiles.bring_forward(root).await;
    let state = AppState {
        map_tiles,
        ..state(root).await
    };
    (router(state), up)
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: &str) -> (StatusCode, Vec<u8>) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

/// A tile's status, the `Cache-Control` it was served with, and its bytes.
async fn tile_at(app: &axum::Router, tile: &str) -> (StatusCode, String, Vec<u8>) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(format!("/api/map_tiles/{tile}"))
                .header("x-datalib-token", TEST_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let cache_control = resp
        .headers()
        .get(header::CACHE_CONTROL)
        .map_or_else(String::new, |v| v.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, cache_control, bytes.to_vec())
}

async fn settings(app: &axum::Router) -> serde_json::Value {
    let (status, body) = call(app, "GET", "/api/map_tiles", "").await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_slice(&body).unwrap()
}

/// A tile is fetched once and served from the store while upstream says
/// it is current; nothing more is asked of upstream.
#[tokio::test]
async fn a_current_tile_is_fetched_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server(tmp.path()).await;
    for _ in 0..3 {
        let (status, body) = call(&app, "GET", "/api/map_tiles/0/0/0", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, PNG);
    }
    assert_eq!(up.sent(), (1, 0));
    let s = settings(&app).await;
    assert_eq!(s["held"]["tiles"], 1);
    assert_eq!(s["held"]["bytes"], PNG.len());
}

/// Once upstream's lifetime is over, the copy is asked about with its
/// ETag, and a 304 serves the kept bytes without sending them again.
#[tokio::test]
async fn a_stale_tile_is_revalidated_not_fetched_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server(tmp.path()).await;
    up.answer_with("max-age=0");
    for _ in 0..3 {
        let (status, body) = call(&app, "GET", "/api/map_tiles/0/0/0", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, PNG);
    }
    assert_eq!(up.sent(), (1, 2));
}

/// With upstream gone, a kept copy past its lifetime is served, marked
/// for the browser not to keep, so that a map drawn before works offline.
/// Upstream is then not asked again for a while, and a tile not kept is
/// refused without asking.
#[tokio::test]
async fn a_stale_tile_is_served_while_upstream_cannot_be_reached() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server(tmp.path()).await;
    up.answer_with("max-age=0");
    let (status, _, _) = tile_at(&app, "0/0/0").await;
    assert_eq!(status, StatusCode::OK);
    up.fail();
    for _ in 0..3 {
        let (status, cache_control, body) = tile_at(&app, "0/0/0").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache_control, "no-store");
        assert_eq!(body, PNG);
    }
    let (status, _, _) = tile_at(&app, "5/3/9").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(up.failures_sent.load(Ordering::SeqCst), 1);
}

/// `must-revalidate` forbids showing a copy past its lifetime, offline
/// or not.
#[tokio::test]
async fn a_stale_tile_upstream_said_to_revalidate_is_not_served_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server(tmp.path()).await;
    up.answer_with("max-age=0, must-revalidate");
    let (status, _, _) = tile_at(&app, "0/0/0").await;
    assert_eq!(status, StatusCode::OK);
    up.fail();
    let (status, _, _) = tile_at(&app, "0/0/0").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

/// `no-store` is served and never written.
#[tokio::test]
async fn a_tile_upstream_says_not_to_store_is_not_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server(tmp.path()).await;
    up.answer_with("no-store");
    let (status, body) = call(&app, "GET", "/api/map_tiles/0/0/0", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, PNG);
    assert_eq!(settings(&app).await["held"]["tiles"], 0);
}

/// Two libraries on one machine draw from one store: a tile one fetched
/// the other never asks for, one limit holds for both, and each keeps its
/// own switch.
#[tokio::test]
async fn two_libraries_share_the_tiles_and_the_limit_but_not_the_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let tiles = tmp.path().join("tiles");
    let (home, up) = serve(&tmp.path().join("home"), &tiles).await;
    let (work, work_up) = serve(&tmp.path().join("work"), &tiles).await;
    turn_on(&home).await;
    let (status, _, _) = tile_at(&home, "0/0/0").await;
    assert_eq!((status, up.sent()), (StatusCode::OK, (1, 0)));

    let (status, _, _) = tile_at(&work, "0/0/0").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    turn_on(&work).await;
    let (status, _, body) = tile_at(&work, "0/0/0").await;
    assert_eq!((status, body.as_slice()), (StatusCode::OK, PNG));
    assert_eq!(work_up.sent(), (0, 0));

    let limit = r#"{"limit_bytes":100000000}"#;
    let (status, _) = call(&home, "PUT", "/api/map_tiles", limit).await;
    assert_eq!(status, StatusCode::OK);
    let s = settings(&work).await;
    assert_eq!(s["limit_bytes"], 100_000_000);
    assert_eq!(s["shared"], true);
}

/// A library told to keep its tiles inside it says they are not shared.
#[tokio::test]
async fn a_library_with_its_own_tiles_shares_none() {
    let tmp = tempfile::tempdir().unwrap();
    let library = tmp.path().join("library");
    let (app, _up) = serve(&library, &library.join("system/openstreetmap-tiles")).await;
    assert_eq!(settings(&app).await["shared"], false);
}

/// What an older build kept in the library, as files and then in a store of
/// its own beside a limit, is moved to the shared store and served from it
/// with no request upstream. Nothing is left in the library but the switch.
#[tokio::test]
async fn what_an_older_build_kept_is_brought_forward() {
    let tmp = tempfile::tempdir().unwrap();
    let system = tmp.path().join("library/system");
    let file = system.join("map_tiles/1/0/0.png");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"\x89PNG a file").unwrap();
    let setting = system.join("map_tiles.json");
    std::fs::write(&setting, r#"{"on":true,"limit_bytes":70000000}"#).unwrap();
    // The table as 0.65 made it.
    let store = system.join("open_street_map_cache.sqlite");
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(datalib_runtime::plain_sqlite::uri(&store))
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    for sql in [
        test_sql!(
            "CREATE TABLE map_tiles (z INTEGER NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL, \
             size_bytes INTEGER NOT NULL, etag TEXT, last_modified TEXT, cache_control TEXT, \
             stale_at_utc TEXT NOT NULL, used_at_utc TEXT NOT NULL, tz_offset TEXT NOT NULL, \
             png BLOB NOT NULL, PRIMARY KEY (z, x, y))"
        ),
        test_sql!(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 449) \
             INSERT INTO map_tiles SELECT 9, i, 0, 11, '\"e\"', NULL, 'max-age=9', \
             '9999-01-01T00:00:00+00:00', '2026-12-01T00:00:00+00:00', '+01:00', \
             x'89504e472061207374' || printf('%02d', i % 100) FROM n"
        ),
    ] {
        sql.query().execute(&pool).await.unwrap();
    }
    pool.close().await;

    let (app, up) = server_as_found(tmp.path()).await;
    let s = settings(&app).await;
    assert_eq!(s["held"]["tiles"], 451);
    assert_eq!(s["limit_bytes"], 70_000_000);
    let (status, _, body) = tile_at(&app, "1/0/0").await;
    assert_eq!(
        (status, &body[..]),
        (StatusCode::OK, &b"\x89PNG a file"[..])
    );
    let (status, _, body) = tile_at(&app, "9/449/0").await;
    assert_eq!(
        (status, &body[..]),
        (StatusCode::OK, &b"\x89PNG a st49"[..])
    );
    assert_eq!(up.sent(), (0, 0));

    assert_eq!(std::fs::read_to_string(&setting).unwrap(), r#"{"on":true}"#);
    let left: Vec<_> = std::fs::read_dir(&system)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("tile") || name.contains("street"))
        .collect();
    assert_eq!(left, ["map_tiles.json"]);
}

/// A library starts with the switch off and no limit: no tile is served,
/// kept or not, and upstream is asked nothing. Once a person turns it on,
/// tiles are served, and the switch holds for the next launch.
#[tokio::test]
async fn the_switch_starts_off_and_decides_whether_any_tile_is_served() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server_as_found(tmp.path()).await;
    let s = settings(&app).await;
    assert_eq!(s["on"], false);
    assert_eq!(s["limit_bytes"], serde_json::Value::Null);
    let (status, _) = call(&app, "GET", "/api/map_tiles/0/0/0", "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = call(&app, "PUT", "/api/map_tiles", r#"{"on":true}"#).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/map_tiles/0/0/0", "").await;
    assert_eq!(status, StatusCode::OK);

    let (again, _) = server_as_found(tmp.path()).await;
    let s = settings(&again).await;
    assert_eq!(s["on"], true);
    assert_eq!(s["held"]["tiles"], 1);
    let (status, _) = call(&again, "PUT", "/api/map_tiles", r#"{"on":false}"#).await;
    assert_eq!(status, StatusCode::OK);
    for tile in ["0/0/0", "5/3/9"] {
        let (status, _) = call(&again, "GET", &format!("/api/map_tiles/{tile}"), "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{tile}");
    }
    assert_eq!(up.sent(), (1, 0));
}

/// The limit is changed alone, within its range or lifted, and the
/// store is emptied on request.
#[tokio::test]
async fn the_limit_is_set_and_the_store_emptied() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, _up) = server(tmp.path()).await;
    let (status, _) = call(&app, "GET", "/api/map_tiles/0/0/0", "").await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(&app, "PUT", "/api/map_tiles", r#"{"limit_bytes":1024}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(String::from_utf8_lossy(&body).contains("between"));
    let (status, body) = call(
        &app,
        "PUT",
        "/api/map_tiles",
        r#"{"limit_bytes":100000000}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let s: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(s["on"], true);
    assert_eq!(s["limit_bytes"], 100_000_000);
    let (status, body) = call(&app, "PUT", "/api/map_tiles", r#"{"on":true}"#).await;
    assert_eq!(status, StatusCode::OK);
    let s: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        s["limit_bytes"], 100_000_000,
        "a change that leaves the limit out keeps it"
    );
    let (status, body) = call(&app, "PUT", "/api/map_tiles", r#"{"limit_bytes":null}"#).await;
    assert_eq!(status, StatusCode::OK);
    let s: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(s["limit_bytes"], serde_json::Value::Null);

    let (status, body) = call(&app, "DELETE", "/api/map_tiles/tiles", "").await;
    assert_eq!(status, StatusCode::OK);
    let s: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(s["held"]["tiles"], 0);
}

/// A tile no zoom has is not found, whatever the switch says, and
/// settings that are not the ones there are are not written.
#[tokio::test]
async fn a_tile_outside_its_zoom_and_bad_settings_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, up) = server_as_found(tmp.path()).await;
    for tile in ["1/2/0", "20/0/0", "1/0/x"] {
        let (status, _) = call(&app, "GET", &format!("/api/map_tiles/{tile}"), "").await;
        assert!(status.is_client_error(), "{tile}: {status}");
    }
    for body in [r#"{"on":"no"}"#, r#"{"size":5}"#] {
        let (status, _) = call(&app, "PUT", "/api/map_tiles", body).await;
        assert!(status.is_client_error(), "{body}: {status}");
    }
    assert!(!tmp.path().join("library/system/map_tiles.json").exists());
    assert_eq!(up.sent(), (0, 0));
}
