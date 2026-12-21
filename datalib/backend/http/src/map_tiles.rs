//! `GET /api/map_tiles/{z}/{x}/{y}`: one OpenStreetMap tile for the
//! places map, unless the library's switch (`GET`/`PUT /api/map_tiles`,
//! kept in `system/map_tiles.json`) is off. The copy under `system/map_tiles/` is served while it is
//! under a week old; otherwise the tile is fetched from
//! tile.openstreetmap.org through the guarded fetch and kept. The address
//! is built here from three numbers, never taken from a page, so this
//! reaches one host and nothing a stranger names.
//!
//! OpenStreetMap's tile usage policy
//! (<https://operations.osmfoundation.org/policies/tiles/>) asks a client
//! to keep what it fetched, fetch a few tiles at a time, and show the
//! attribution, which the card draws.

use std::path::{Path as FsPath, PathBuf};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, Response, StatusCode};
use axum::response::{IntoResponse, Json};
use datalib_remote_fetch::RemotePolicy;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::embed::set_data_headers;
use crate::AppState;

const TILE_HOST: &str = "https://tile.openstreetmap.org";
/// The finest zoom OpenStreetMap's standard layer draws.
const MAX_ZOOM: u32 = 19;
const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A standard tile is tens of kilobytes; this is far past any.
const MAX_TILE_BYTES: usize = 1 << 20;
/// How many tiles this server fetches at once, as the policy asks.
static FETCHING: Semaphore = Semaphore::const_new(2);

/// A tile that exists at its zoom: `x` and `y` each under `2^z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    z: u32,
    x: u32,
    y: u32,
}

impl Tile {
    pub fn new(z: u32, x: u32, y: u32) -> Option<Tile> {
        let side = 1u32 << z.min(MAX_ZOOM);
        (z <= MAX_ZOOM && x < side && y < side).then_some(Tile { z, x, y })
    }

    fn url(self) -> String {
        format!("{TILE_HOST}/{}/{}/{}.png", self.z, self.x, self.y)
    }

    fn kept_at(self, tiles_dir: &FsPath) -> PathBuf {
        tiles_dir
            .join(self.z.to_string())
            .join(self.x.to_string())
            .join(format!("{}.png", self.y))
    }
}

pub fn is_fresh(fetched: SystemTime, now: SystemTime) -> bool {
    now.duration_since(fetched).is_ok_and(|age| age < KEEP_FOR)
}

/// Whether the places map may fetch OpenStreetMap's tiles in this
/// library. Off until a person turns it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basemap {
    pub on: bool,
}

async fn read_basemap(root: &FsPath) -> Result<Basemap, String> {
    let path = datalib_core::layout::map_tiles_setting(root);
    match tokio::fs::read(&path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Basemap { on: false }),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn unreadable(e: String) -> Response<Body> {
    tracing::error!(error = %e, "read the map tiles switch");
    (StatusCode::INTERNAL_SERVER_ERROR, e).into_response()
}

pub async fn get_basemap(State(s): State<AppState>) -> Response<Body> {
    match read_basemap(&s.root).await {
        Ok(b) => Json(b).into_response(),
        Err(e) => unreadable(e),
    }
}

pub async fn put_basemap(State(s): State<AppState>, Json(b): Json<Basemap>) -> Response<Body> {
    let path = datalib_core::layout::map_tiles_setting(&s.root);
    let bytes = serde_json::to_vec(&b).expect("a bool serializes");
    match datalib_runtime::atomic::write(&path, &bytes) {
        Ok(()) => Json(b).into_response(),
        Err(e) => {
            tracing::error!(path = %path.display(), error = %e, "write the map tiles switch");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
}

pub async fn get_tile(
    State(s): State<AppState>,
    Path((z, x, y)): Path<(u32, u32, u32)>,
) -> Response<Body> {
    let Some(tile) = Tile::new(z, x, y) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match read_basemap(&s.root).await {
        Ok(Basemap { on: true }) => {}
        Ok(Basemap { on: false }) => {
            return (
                StatusCode::FORBIDDEN,
                "the OpenStreetMap basemap is turned off in this library",
            )
                .into_response()
        }
        Err(e) => return unreadable(e),
    }
    let kept = tile.kept_at(&datalib_core::layout::map_tiles_dir(&s.root));
    if let Some(bytes) = fresh_copy(&kept).await {
        return png(bytes);
    }
    let _turn = FETCHING
        .acquire()
        .await
        .expect("the semaphore is never closed");
    // Another request may have fetched it while this one waited.
    if let Some(bytes) = fresh_copy(&kept).await {
        return png(bytes);
    }
    match datalib_remote_fetch::fetch(&tile.url(), &RemotePolicy::default(), MAX_TILE_BYTES).await {
        Ok(fetched) if fetched.content_type == "image/png" => {
            if let Err(e) = keep(&kept, &fetched.body).await {
                tracing::warn!(path = %kept.display(), error = %e, "keep a map tile");
            }
            png(fetched.body)
        }
        Ok(fetched) => (
            StatusCode::BAD_GATEWAY,
            format!(
                "the tile server answered {}, not a PNG",
                fetched.content_type
            ),
        )
            .into_response(),
        Err(refusal) => (StatusCode::BAD_GATEWAY, refusal.logged()).into_response(),
    }
}

async fn fresh_copy(path: &FsPath) -> Option<Vec<u8>> {
    let modified = tokio::fs::metadata(path).await.ok()?.modified().ok()?;
    if !is_fresh(modified, SystemTime::now()) {
        return None;
    }
    tokio::fs::read(path).await.ok()
}

async fn keep(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().expect("a tile's path has a directory");
    tokio::fs::create_dir_all(dir).await?;
    datalib_runtime::atomic::write(path, bytes)
}

fn png(bytes: Vec<u8>) -> Response<Body> {
    let mut resp = Response::new(Body::from(bytes));
    let headers = resp.headers_mut();
    set_data_headers(headers, "image/png");
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_exists_only_inside_its_zoom() {
        assert!(Tile::new(0, 0, 0).is_some());
        assert!(Tile::new(0, 1, 0).is_none());
        assert!(Tile::new(3, 7, 7).is_some());
        assert!(Tile::new(3, 8, 0).is_none());
        assert!(Tile::new(3, 0, 8).is_none());
        assert!(Tile::new(19, (1 << 19) - 1, 0).is_some());
        assert!(Tile::new(20, 0, 0).is_none());
        assert!(Tile::new(u32::MAX, 0, 0).is_none());
    }

    #[test]
    fn a_tile_is_fetched_from_one_host_and_kept_by_its_numbers() {
        let t = Tile::new(12, 1205, 1539).unwrap();
        assert_eq!(t.url(), "https://tile.openstreetmap.org/12/1205/1539.png");
        assert_eq!(
            t.kept_at(FsPath::new("/r/system/map_tiles")),
            PathBuf::from("/r/system/map_tiles/12/1205/1539.png")
        );
    }

    #[test]
    fn a_kept_tile_is_fresh_for_a_week() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        assert!(is_fresh(now - Duration::from_secs(60), now));
        assert!(is_fresh(now - KEEP_FOR + Duration::from_secs(1), now));
        assert!(!is_fresh(now - KEEP_FOR, now));
        // A copy stamped in the future (a clock moved back) is not trusted.
        assert!(!is_fresh(now + Duration::from_secs(60), now));
    }
}
