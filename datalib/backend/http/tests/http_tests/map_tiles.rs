//! `/api/map_tiles`: the places map's OpenStreetMap switch, and its tiles
//! as this server keeps them. Nothing here reaches the network: a tile is
//! either kept already or refused by the switch.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use datalib_http::router;
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};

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

/// A library starts with the switch off: no tile is served, kept or not.
/// Once a person turns it on, a kept tile is served from disk, and the
/// switch holds for the next launch.
#[tokio::test]
async fn the_switch_starts_off_and_decides_whether_any_tile_is_served() {
    let tmp = tempfile::tempdir().unwrap();
    let kept = tmp.path().join("system/map_tiles/0/0/0.png");
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, b"\x89PNG kept").unwrap();
    let app = router(state(tmp.path()).await);

    let (status, body) = call(&app, "GET", "/api/map_tiles", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, br#"{"on":false}"#);
    for tile in ["0/0/0", "5/3/9"] {
        let (status, _) = call(&app, "GET", &format!("/api/map_tiles/{tile}"), "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{tile}");
    }

    let (status, _) = call(&app, "PUT", "/api/map_tiles", r#"{"on":true}"#).await;
    assert_eq!(status, StatusCode::OK);
    let again = router(state(tmp.path()).await);
    let (status, body) = call(&again, "GET", "/api/map_tiles", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, br#"{"on":true}"#);
    let (status, body) = call(&again, "GET", "/api/map_tiles/0/0/0", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"\x89PNG kept");

    let (status, _) = call(&again, "PUT", "/api/map_tiles", r#"{"on":false}"#).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&again, "GET", "/api/map_tiles/0/0/0", "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A tile no zoom has is not found, whatever the switch says, and a
/// switch that is not `{"on": bool}` is not written.
#[tokio::test]
async fn a_tile_outside_its_zoom_and_a_bad_switch_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let app = router(state(tmp.path()).await);
    for tile in ["1/2/0", "20/0/0", "1/0/x"] {
        let (status, _) = call(&app, "GET", &format!("/api/map_tiles/{tile}"), "").await;
        assert!(status.is_client_error(), "{tile}: {status}");
    }
    let (status, _) = call(&app, "PUT", "/api/map_tiles", r#"{"on":"no"}"#).await;
    assert!(status.is_client_error(), "{status}");
    assert!(!tmp.path().join("system/map_tiles.json").exists());
}
