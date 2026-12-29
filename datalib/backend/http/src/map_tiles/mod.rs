//! `GET /api/map_tiles/{z}/{x}/{y}`: one OpenStreetMap tile for the
//! places map, unless the library's switch is off. A tile is served from
//! the store (`store.rs`) while upstream's headers say it is current
//! (`freshness.rs`); once it is not, it is asked for again with its
//! validators, and a 304 keeps the copy. When upstream cannot be reached,
//! the kept copy is served however old, so a map drawn before works on a
//! plane. The address is built here from three numbers, never taken from
//! a page, so this reaches one host and nothing a stranger names.
//!
//! The store is outside the library, one for every library and map app this
//! person uses (`datalib_runtime::cache::map_tiles_dir`), but for a library
//! the desktop app keeps private, whose tiles say where its data is: that
//! one keeps its own (`datalib/tauri/src/launcher.rs`, `own_map_tiles_dir`).
//!
//! `GET`/`PUT /api/map_tiles` read and change two settings: the library's
//! switch, in `system/map_tiles.json`, and how many bytes of tiles the store
//! may hold before the least recently used go, which is in the store and so
//! holds for all that share it. `DELETE /api/map_tiles/tiles` empties it.
//!
//! OpenStreetMap's tile usage policy
//! (<https://operations.osmfoundation.org/policies/tiles/>) asks a client
//! to honour its caching headers, fetch only what a person is looking at,
//! and show the attribution, which the card draws. It forbids fetching
//! ahead for offline use, so nothing here fetches a tile no map asked
//! for. Showing a tile already fetched sends it nothing.

mod freshness;
mod store;

use std::path::Path as FsPath;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, Response, StatusCode};
use axum::response::{IntoResponse, Json};
use datalib_remote_fetch::{CacheHeaders, Refusal, RemotePolicy, Revalidated, Validators};
use datalib_time::IsoOffsetTimestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::embed::set_data_headers;
use crate::AppState;
use freshness::Keep;
use store::{Held, Kept, Said, TileStore};

const TILE_HOST: &str = "https://tile.openstreetmap.org";
/// The finest zoom OpenStreetMap's standard layer draws.
const MAX_ZOOM: u32 = 19;
/// A standard tile is tens of kilobytes; this is far past any.
const MAX_TILE_BYTES: usize = 1 << 20;
/// How many tiles this server fetches at once.
static FETCHING: Semaphore = Semaphore::const_new(2);

/// In the units a file manager shows, as the Settings card does.
const MB: u64 = 1_000_000;
/// The sizes a person may choose besides no limit: room for a few
/// thousand tiles at least, and at most far past what anyone looks at.
pub const LIMIT_RANGE: std::ops::RangeInclusive<u64> = 50 * MB..=50_000 * MB;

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

    fn url(self, origin: &str) -> String {
        format!("{origin}/{}/{}/{}.png", self.z, self.x, self.y)
    }
}

/// The library's own setting, as `system/map_tiles.json` keeps it: the
/// switch, off until a person turns it on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub on: bool,
    /// The limit an older build kept here, for the library's own store.
    /// `bring_forward` moves it to the shared one.
    #[serde(skip_serializing_if = "Option::is_none")]
    limit_bytes: Option<u64>,
}

/// What `PUT /api/map_tiles` changes; a field left out keeps its value,
/// and `"limit_bytes": null` lifts the limit.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsChange {
    on: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    limit_bytes: Option<Option<u64>>,
}

/// A field that is there, `null` included: serde reads a missing one as
/// the `default` and a `null` one as `Some(None)` only this way.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

/// What `GET /api/map_tiles` answers: the library's switch, the store's
/// limit, whether other libraries and apps use the store too, what it holds,
/// and why it holds nothing when it could not be opened.
#[derive(Debug, Serialize)]
pub struct Status {
    on: bool,
    limit_bytes: Option<u64>,
    shared: bool,
    held: Option<Held>,
    error: Option<String>,
}

struct Cache {
    store: TileStore,
    /// Whether the store is outside the library this server serves.
    shared: bool,
    origin: String,
    policy: RemotePolicy,
    /// When upstream last could not be reached; `None` once it answers.
    unreachable_at: Mutex<Option<Instant>>,
}

impl Cache {
    fn worth_asking(&self) -> bool {
        let at = *self.unreachable_at.lock().expect("never poisoned");
        freshness::worth_asking(at, Instant::now())
    }

    fn note_reached(&self, reached: bool) {
        *self.unreachable_at.lock().expect("never poisoned") = (!reached).then(Instant::now);
    }
}

/// The tile store this server opened, or why it could not.
#[derive(Clone)]
pub struct MapTiles(Result<Arc<Cache>, Arc<str>>);

impl Default for MapTiles {
    fn default() -> Self {
        MapTiles(Err("this server opened no map tile store".into()))
    }
}

impl MapTiles {
    /// This machine's store, fetching from tile.openstreetmap.org, for the
    /// library at `root`.
    pub async fn open(root: &FsPath) -> Self {
        match datalib_runtime::cache::map_tiles_dir() {
            Ok(dir) => Self::open_from(root, &dir, TILE_HOST, RemotePolicy::default()).await,
            Err(e) => {
                tracing::error!(error = %e, "find the map tile store");
                MapTiles(Err(e.into()))
            }
        }
    }

    /// The store in `dir`, fetching from `origin` under `policy`: a test's
    /// stand-in host.
    pub async fn open_from(
        root: &FsPath,
        dir: &FsPath,
        origin: &str,
        policy: RemotePolicy,
    ) -> Self {
        match TileStore::open(dir).await {
            Ok(store) => MapTiles(Ok(Arc::new(Cache {
                store,
                shared: !dir.starts_with(root),
                origin: origin.to_string(),
                policy,
                unreachable_at: Mutex::new(None),
            }))),
            Err(e) => {
                let e = format!("{e:#}");
                tracing::error!(dir = %dir.display(), error = %e, "open the map tile store");
                MapTiles(Err(e.into()))
            }
        }
    }

    /// Move what an older build kept in the library into the store: the
    /// limit, the tiles in `system/open_street_map_cache.sqlite`, and before
    /// those the files under `system/map_tiles/`. Run once at boot, beside
    /// the requests: a tile asked for meanwhile is fetched, and the older
    /// copy then gives way to it.
    pub async fn bring_forward(&self, root: &FsPath) {
        let Ok(cache) = &self.0 else { return };
        if let Err(e) = bring_forward(&cache.store, root).await {
            tracing::error!(error = %format!("{e:#}"), "move an older build's map tiles out of the library; what is left stays there");
        }
    }

    fn cache(&self) -> Result<&Cache, Response<Body>> {
        self.0.as_deref().map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the map tile store is not open: {e}"),
            )
                .into_response()
        })
    }
}

async fn bring_forward(store: &TileStore, root: &FsPath) -> anyhow::Result<()> {
    let settings = read_settings(root).await.map_err(anyhow::Error::msg)?;
    if let Some(limit) = settings.limit_bytes {
        store.take_limit(limit).await?;
        let on = settings.on;
        write_settings(
            root,
            &Settings {
                on,
                limit_bytes: None,
            },
        )?;
    }
    let older = datalib_core::layout::open_street_map_cache_db(root);
    if older.is_file() {
        let moved = store.take_store(&older).await?;
        tracing::info!(moved, "moved the library's map tiles into the shared store");
    }
    let dir = datalib_core::layout::map_tiles_dir(root);
    if dir.is_dir() {
        let moved = store.take_files(&dir).await?;
        tracing::info!(
            moved,
            "moved the library's map tile files into the shared store"
        );
    }
    Ok(())
}

fn write_settings(root: &FsPath, settings: &Settings) -> anyhow::Result<()> {
    let path = datalib_core::layout::map_tiles_setting(root);
    let bytes = serde_json::to_vec(settings).expect("settings serialize");
    datalib_runtime::atomic::write(&path, &bytes)
        .map_err(|e| anyhow::anyhow!("write {}: {e}", path.display()))
}

async fn read_settings(root: &FsPath) -> Result<Settings, String> {
    let path = datalib_core::layout::map_tiles_setting(root);
    match tokio::fs::read(&path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn internal(what: &str, e: impl std::fmt::Display) -> Response<Body> {
    let e = format!("{what}: {e:#}");
    tracing::error!(error = %e, "map tiles");
    (StatusCode::INTERNAL_SERVER_ERROR, e).into_response()
}

async fn status(s: &AppState) -> Response<Body> {
    let settings = match read_settings(&s.root).await {
        Ok(settings) => settings,
        Err(e) => return internal("read the map tile settings", e),
    };
    let (limit_bytes, held, error) = match s.map_tiles.0.as_deref() {
        Ok(cache) => match tokio::try_join!(cache.store.limit(), cache.store.held()) {
            Ok((limit, held)) => (limit, Some(held), None),
            Err(e) => (None, None, Some(format!("{e:#}"))),
        },
        Err(e) => (None, None, Some(e.to_string())),
    };
    Json(Status {
        on: settings.on,
        limit_bytes,
        shared: s.map_tiles.0.as_deref().is_ok_and(|c| c.shared),
        held,
        error,
    })
    .into_response()
}

pub async fn get_settings(State(s): State<AppState>) -> Response<Body> {
    status(&s).await
}

pub async fn put_settings(
    State(s): State<AppState>,
    Json(change): Json<SettingsChange>,
) -> Response<Body> {
    if let Some(limit) = change
        .limit_bytes
        .flatten()
        .filter(|l| !LIMIT_RANGE.contains(l))
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "limit_bytes {limit} is not between {} and {}",
                LIMIT_RANGE.start(),
                LIMIT_RANGE.end()
            ),
        )
            .into_response();
    }
    if let Some(limit) = change.limit_bytes {
        let cache = match s.map_tiles.cache() {
            Ok(cache) => cache,
            Err(refused) => return refused,
        };
        if let Err(e) = cache.store.set_limit(limit).await {
            return internal("set the map tile store's limit", e);
        }
    }
    if let Some(on) = change.on {
        let mut settings = match read_settings(&s.root).await {
            Ok(settings) => settings,
            Err(e) => return internal("read the map tile settings", e),
        };
        settings.on = on;
        if let Err(e) = write_settings(&s.root, &settings) {
            return internal("change the map tile settings", e);
        }
    }
    status(&s).await
}

pub async fn delete_tiles(State(s): State<AppState>) -> Response<Body> {
    let cache = match s.map_tiles.cache() {
        Ok(cache) => cache,
        Err(refused) => return refused,
    };
    if let Err(e) = cache.store.empty().await {
        return internal("empty the map tile store", e);
    }
    status(&s).await
}

pub async fn get_tile(
    State(s): State<AppState>,
    Path((z, x, y)): Path<(u32, u32, u32)>,
) -> Response<Body> {
    let Some(tile) = Tile::new(z, x, y) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let settings = match read_settings(&s.root).await {
        Ok(settings) => settings,
        Err(e) => return internal("read the map tile settings", e),
    };
    if !settings.on {
        return (
            StatusCode::FORBIDDEN,
            "the OpenStreetMap basemap is turned off in this library",
        )
            .into_response();
    }
    let cache = match s.map_tiles.cache() {
        Ok(cache) => cache,
        Err(refused) => return refused,
    };
    let now = IsoOffsetTimestamp::now_local();
    let kept = match cache.store.read(tile).await {
        Ok(kept) => kept,
        Err(e) => return internal("read a map tile", e),
    };
    if let Some(served) = serve_current(cache, tile, &kept, &now).await {
        return served;
    }
    if !cache.worth_asking() {
        return serve_stale(cache, tile, kept, &now)
            .await
            .unwrap_or_else(not_asked);
    }
    let _turn = FETCHING
        .acquire()
        .await
        .expect("the semaphore is never closed");
    // Another request may have fetched it, or found upstream gone, while
    // this one waited.
    let now = IsoOffsetTimestamp::now_local();
    let kept = match cache.store.read(tile).await {
        Ok(kept) => kept,
        Err(e) => return internal("read a map tile", e),
    };
    if let Some(served) = serve_current(cache, tile, &kept, &now).await {
        return served;
    }
    if !cache.worth_asking() {
        return serve_stale(cache, tile, kept, &now)
            .await
            .unwrap_or_else(not_asked);
    }
    let held = kept
        .as_ref()
        .map_or_else(Validators::default, |k| k.said.validators.clone());
    let answer = datalib_remote_fetch::fetch_revalidating(
        &tile.url(&cache.origin),
        &cache.policy,
        MAX_TILE_BYTES,
        &held,
    )
    .await;
    let refusal = match (answer, kept.as_ref()) {
        (Ok(Revalidated::Unchanged(headers)), Some(k)) => {
            cache.note_reached(true);
            let headers = still_said(headers, &k.said);
            let answered = Answered::Unchanged;
            return keep_answer(cache, tile, k.png.clone(), &headers, &now, answered).await;
        }
        (Ok(Revalidated::Changed(fetched, headers)), _) if fetched.content_type == "image/png" => {
            cache.note_reached(true);
            let answered = Answered::New;
            return keep_answer(cache, tile, fetched.body, &headers, &now, answered).await;
        }
        (Ok(Revalidated::Unchanged(_)), None) => Refusal::UpstreamStatus(304),
        (Ok(Revalidated::Changed(fetched, _)), _) => Refusal::NotMedia(fetched.content_type),
        (Err(refusal), _) => refusal,
    };
    cache.note_reached(!freshness::is_unreachable(&refusal));
    serve_stale(cache, tile, kept, &now)
        .await
        .unwrap_or_else(|| refused(refusal))
}

/// A 304's headers over what the kept copy was served with: RFC 9111
/// §4.3.4 has the ones it sends replace the stored ones, and the rest
/// stand.
fn still_said(headers: CacheHeaders, said: &Said) -> CacheHeaders {
    CacheHeaders {
        cache_control: headers.cache_control.or(said.cache_control.clone()),
        etag: headers.etag.or(said.validators.etag.clone()),
        last_modified: headers
            .last_modified
            .or(said.validators.last_modified.clone()),
        ..headers
    }
}

/// The kept copy while it is current.
async fn serve_current(
    cache: &Cache,
    tile: Tile,
    kept: &Option<Kept>,
    now: &IsoOffsetTimestamp,
) -> Option<Response<Body>> {
    let kept = kept
        .as_ref()
        .filter(|k| freshness::is_current(k.said.stale_at, now.timestamp()))?;
    note_use(cache, tile, kept, now).await;
    Some(png(kept.png.clone(), kept.said.stale_at, now))
}

/// The kept copy past its lifetime, when upstream gave no tile and the
/// copy's headers allow it (`freshness::may_serve_stale`). The browser is
/// told not to keep it, so that it asks again and gets the current tile
/// once upstream answers.
async fn serve_stale(
    cache: &Cache,
    tile: Tile,
    kept: Option<Kept>,
    now: &IsoOffsetTimestamp,
) -> Option<Response<Body>> {
    let kept = kept.filter(|k| freshness::may_serve_stale(k.said.cache_control.as_deref()))?;
    note_use(cache, tile, &kept, now).await;
    Some(png_no_store(kept.png))
}

/// Write down that `kept` was drawn, at most hourly. A store that cannot
/// be written is logged and the tile served regardless.
async fn note_use(cache: &Cache, tile: Tile, kept: &Kept, now: &IsoOffsetTimestamp) {
    if !freshness::needs_touch(kept.used_at, now.timestamp()) {
        return;
    }
    if let Err(e) = cache.store.touch(tile, now).await {
        tracing::error!(error = %format!("{e:#}"), "note a map tile's use");
    }
}

/// What upstream sent for a tile.
enum Answered {
    /// New bytes.
    New,
    /// A 304: the kept bytes stand.
    Unchanged,
}

/// Serve `bytes` and keep them as upstream's `headers` allow. A
/// store that cannot be written is logged and the tile served regardless:
/// upstream's answer is good, and the next request asks again.
async fn keep_answer(
    cache: &Cache,
    tile: Tile,
    bytes: Vec<u8>,
    headers: &CacheHeaders,
    now: &IsoOffsetTimestamp,
    answered: Answered,
) -> Response<Body> {
    let kept = match freshness::keep(headers, now.timestamp()) {
        Keep::No => cache.store.forget(tile).await.map(|()| None),
        Keep::Until(stale_at) => {
            let said = Said {
                validators: Validators {
                    etag: headers.etag.clone(),
                    last_modified: headers.last_modified.clone(),
                },
                cache_control: headers.cache_control.clone(),
                stale_at,
            };
            match answered {
                Answered::New => cache.store.write(tile, &bytes, &said, now).await,
                Answered::Unchanged => cache.store.confirm(tile, &said, now).await,
            }
            .map(|()| Some(stale_at))
        }
    };
    match kept {
        Ok(Some(stale_at)) => png(bytes, stale_at, now),
        Ok(None) => png_no_store(bytes),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "keep a map tile");
            png_no_store(bytes)
        }
    }
}

fn refused(refusal: Refusal) -> Response<Body> {
    (StatusCode::BAD_GATEWAY, refusal.logged()).into_response()
}

fn not_asked() -> Response<Body> {
    (
        StatusCode::BAD_GATEWAY,
        format!(
            "the tile server could not be reached in the last {} seconds, and no copy of this tile may be shown",
            freshness::RETRY_UNREACHABLE_AFTER.as_secs()
        ),
    )
        .into_response()
}

fn png(bytes: Vec<u8>, stale_at: jiff::Timestamp, now: &IsoOffsetTimestamp) -> Response<Body> {
    let max_age = freshness::browser_max_age(stale_at, now.timestamp());
    png_with(
        bytes,
        HeaderValue::from_str(&format!("private, max-age={max_age}"))
            .expect("digits are a header value"),
    )
}

fn png_no_store(bytes: Vec<u8>) -> Response<Body> {
    png_with(bytes, HeaderValue::from_static("no-store"))
}

fn png_with(bytes: Vec<u8>, cache_control: HeaderValue) -> Response<Body> {
    let mut resp = Response::new(Body::from(bytes));
    let headers = resp.headers_mut();
    set_data_headers(headers, "image/png");
    headers.insert(header::CACHE_CONTROL, cache_control);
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
    fn a_tile_is_fetched_from_one_host_by_its_numbers() {
        let t = Tile::new(12, 1205, 1539).unwrap();
        assert_eq!(
            t.url(TILE_HOST),
            "https://tile.openstreetmap.org/12/1205/1539.png"
        );
    }

    /// The limit an older build kept in the file is still read, and stays
    /// through a change to the switch until it is moved.
    #[test]
    fn an_older_settings_file_keeps_its_limit_until_it_is_moved() {
        let written =
            |s: &str| serde_json::to_string(&serde_json::from_str::<Settings>(s).unwrap()).unwrap();
        let chosen = r#"{"on":true,"limit_bytes":50000000}"#;
        assert_eq!(written(chosen), chosen);
        assert_eq!(
            written(r#"{"on":false,"limit_bytes":null}"#),
            r#"{"on":false}"#
        );
        assert!(serde_json::from_str::<Settings>(r#"{"on":true,"size":1}"#).is_err());
    }
}
