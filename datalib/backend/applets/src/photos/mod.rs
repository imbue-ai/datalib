//! `datalib-applet photos` — a photo's details and its pictures, by the
//! uuid of its node. Details are the `NormalizedPhoto` its render
//! stored in the grid index (`source_photos`); pictures are the source's
//! own previews, looked up when asked, else its original drawn turned and
//! cropped as the source shows it (where originals are not drawn, the
//! original file whole), and the answer says which. It never
//! reads a source's raw store. Which pictures a photo has, and where:
//! `datalib_photo_pictures`.

mod pictures;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{Path as UrlPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use datalib_photo_pictures::{
    best_first, original_candidates, Drawn, Found, Lookup, DRAWS_ORIGINALS,
};
use datalib_photo_schema::{NormalizedPhoto, Pictures};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_sql::sql;
use pictures::Size;

const DATA_ROOT_ENV: &str = datalib_step_protocol::env::DATALIB_DAG_DATA_ROOT;
const COMPONENT_JS: &str = include_str!("component.js");
const COMPONENT_NAME: &str = "photos";
/// Which of a header's values says where a picture came from.
const IMAGE_FROM: &str = "x-datalib-image-from";
const PAGE: i64 = 60;

#[derive(Serialize)]
struct ComponentMeta {
    title: String,
    description: String,
    component_hash: String,
    component_args: Vec<String>,
    icon: &'static str,
    /// The kinds of name this applet answers for: the UI draws a
    /// `datalib:photo/…` from this applet's routes.
    serves: Vec<&'static str>,
}

pub fn write_frontend(dir: &Path) -> Result<()> {
    let namespace = dir
        .file_name()
        .and_then(|s| s.to_str())
        .context("--frontend-dir needs a path whose last segment is the namespace")?
        .to_string();
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let hash = blake3_hex(COMPONENT_JS.as_bytes());
    let js = dir.join(format!("{hash}.js"));
    if !js.exists() {
        datalib_runtime::atomic::write(&js, COMPONENT_JS.as_bytes())
            .with_context(|| format!("write {}", js.display()))?;
    }
    let meta = ComponentMeta {
        title: "Photos".to_string(),
        description: "Photos and videos, newest taken first; open one for its details.".to_string(),
        component_hash: hash,
        component_args: vec![namespace],
        icon: "photo",
        serves: vec!["photo"],
    };
    let meta_path = dir.join(format!("{COMPONENT_NAME}.json"));
    std::fs::write(&meta_path, serde_json::to_string_pretty(&meta)?)
        .with_context(|| format!("write {}", meta_path.display()))?;
    Ok(())
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn serve(socket: PathBuf, read_only: bool) -> Result<()> {
    let root = std::env::var_os(DATA_ROOT_ENV)
        .map(PathBuf::from)
        .with_context(|| {
            format!(
                "{DATA_ROOT_ENV} is not set. The gateway sets it to the data root; \
                 to run this by hand, set it yourself"
            )
        })?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    rt.block_on(async move {
        let listener = datalib_applet_socket::listen(&socket)
            .with_context(|| format!("listen on {}", socket.display()))?;
        let gate = Arc::new(crate::gate::Gate::from_env(read_only, {
            use crate::route_list::Verb::Get;
            vec![
                (Get, "/photos"),
                (Get, "/photo/{uuid}"),
                (Get, "/photo/{uuid}/image"),
                (Get, "/photo/{uuid}/original"),
                (Get, "/health"),
            ]
        })?);
        let app = routes(Arc::new(root)).layer(middleware::from_fn_with_state(
            gate.clone(),
            crate::gate::require_gateway,
        ));
        tracing::info!(socket = %socket.display(), "listening");
        crate::print_ready(&gate);
        axum::serve(listener, app).await.context("serve")
    })
}

fn routes(root: Arc<PathBuf>) -> Router {
    Router::new()
        .route("/photos", get(list))
        .route("/photo/{uuid}", get(one))
        .route("/photo/{uuid}/image", get(image))
        .route("/photo/{uuid}/original", get(original))
        .route("/health", get(|| async { Json(json!({"ok": true})) }))
        .with_state(root)
}

type AppState = State<Arc<PathBuf>>;

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn ours(e: anyhow::Error) -> ApiError {
    let msg = format!("{e:#}");
    tracing::error!(error = %msg, "photos");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, msg)
}

fn not_found(why: impl Into<String>) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, why.into())
}

// ── The index ────────────────────────────────────────────────────────────

/// The grid index, read-only, or `None` before the first `unified_grid_and_search_index`.
async fn open_index(root: &Path) -> Result<Option<SqlitePool>> {
    datalib_etl_render::grid_index::open_for_reading(&datalib_runtime::layout::grid_index_db(root))
        .await
}

async fn find(root: &Path, uuid: &str) -> Result<Option<NormalizedPhoto>> {
    let Some(pool) = open_index(root).await? else {
        return Ok(None);
    };
    let json: Result<Option<String>, sqlx::Error> = sql!(
        "applets.photos.read_photo_json",
        "SELECT photo_json FROM source_photos WHERE photo_uuid = ? LIMIT 1"
    )
    .query_scalar()
    .bind(uuid)
    .fetch_optional(&pool)
    .await;
    pool.close().await;
    let json = json.context("read source_photos")?;
    json.map(|j| serde_json::from_str(&j).context("a stored photo"))
        .transpose()
}

#[derive(Deserialize, Default)]
struct ListQuery {
    source_id: Option<String>,
    offset: Option<i64>,
}

#[derive(Serialize)]
struct Listed {
    uuid: String,
    source_id: String,
    title: String,
    captured_at: Option<String>,
    kind: &'static str,
}

/// Photos newest taken first, a page at a time: what the gallery card
/// draws as a contact sheet.
async fn list(
    State(root): AppState,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let offset = q.offset.unwrap_or(0).max(0);
    let Some(pool) = open_index(&root).await.map_err(ours)? else {
        return Ok(Json(json!({ "photos": [], "next_offset": null })));
    };
    let rows = sql!(
        "applets.photos.list_photos_by_touched",
        "SELECT sp.photo_uuid, sp.photo_json FROM source_photos sp \
           JOIN datalib_nodes g ON g.uuid = sp.photo_uuid \
          WHERE ?1 IS NULL OR sp.source_id = ?1 \
          ORDER BY g.touched_at_utc DESC, sp.photo_uuid \
          LIMIT ?2 OFFSET ?3"
    )
    .query()
    .bind(q.source_id.as_deref())
    .bind(PAGE + 1)
    .bind(offset)
    .fetch_all(&pool)
    .await;
    pool.close().await;
    let rows = rows.context("list source_photos").map_err(ours)?;
    let more = rows.len() as i64 > PAGE;
    let photos: Vec<NormalizedPhoto> = rows
        .iter()
        .take(PAGE as usize)
        .map(|r| {
            serde_json::from_str(r.get("photo_json")).with_context(|| {
                let uuid: String = r.get("photo_uuid");
                format!("the stored photo {uuid} does not read")
            })
        })
        .collect::<Result<_>>()
        .map_err(ours)?;
    let photos: Vec<Listed> = photos
        .into_iter()
        .map(|p| Listed {
            title: p
                .title
                .clone()
                .or(p.headline.clone())
                .unwrap_or_else(|| p.file_name.clone()),
            uuid: p.uuid,
            source_id: p.source_id,
            captured_at: p.captured_at,
            kind: p.kind.as_str(),
        })
        .collect();
    Ok(Json(json!({
        "photos": photos,
        "next_offset": more.then_some(offset + PAGE),
    })))
}

/// What the card draws: the photo, which preview sizes its current
/// render has, and whether its original is there to fall back to.
async fn one(
    State(root): AppState,
    UrlPath(uuid): UrlPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let photo = find(&root, &uuid)
        .await
        .map_err(ours)?
        .ok_or_else(|| not_found(format!("no photo {uuid}")))?;
    let drawn = drawn_of(&photo).await.map_err(ours)?;
    let app_drew: Vec<&Drawn> = drawn
        .iter()
        .filter(|d| !matches!(d, Drawn::Original { .. }))
        .collect();
    let previews = (!app_drew.is_empty()).then(|| {
        let long_edges: Vec<i64> = app_drew.iter().filter_map(|d| d.long_edge()).collect();
        if long_edges.is_empty() {
            json!({})
        } else {
            json!({ "long_edges": long_edges })
        }
    });
    let full_from = best_first(&drawn, Size::Full.long_edge())
        .first()
        .map(|d| match d {
            Drawn::Original { shown: Some(_), .. } => "original_as_shown",
            Drawn::Original { shown: None, .. } => "original",
            Drawn::Lightroom { .. } | Drawn::ApplePhotos { .. } => "preview",
        });
    let original = original_file(&photo).await;
    Ok(Json(json!({
        "photo": photo,
        "previews_by": previews_by(&photo.pictures),
        "previews": previews,
        "full_from": full_from,
        "original": original.as_ref().map(|(path, content_type)| json!({
            "path": path,
            "content_type": content_type,
            "drawable": content_type.is_some_and(pictures::drawable),
        })),
    })))
}

// ── The pictures ─────────────────────────────────────────────────────────

/// The program whose previews a photo's pictures are, as a person knows it.
fn previews_by(pictures: &Pictures) -> &'static str {
    match pictures {
        Pictures::Lightroom { .. } => "Lightroom",
        Pictures::ApplePhotos { .. } => "Photos",
    }
}

/// The pictures of `photo` on this computer; none, and why, when there
/// are none.
async fn lookup(photo: &NormalizedPhoto) -> Result<Result<Vec<Drawn>, String>> {
    let found = Found::of_one(photo.into()).await?;
    Ok(match found.lookup(photo.into()) {
        Lookup::Drawn(drawn) => Ok(drawn),
        Lookup::Missing(why) => Err(why),
        Lookup::Unreachable => Err(format!(
            "{}'s pictures are not on this computer",
            previews_by(&photo.pictures)
        )),
    })
}

async fn drawn_of(photo: &NormalizedPhoto) -> Result<Vec<Drawn>> {
    Ok(lookup(photo).await?.unwrap_or_default())
}

/// The original that is on disk, with the type its bytes say.
async fn original_file(photo: &NormalizedPhoto) -> Option<(PathBuf, Option<&'static str>)> {
    for path in original_candidates(&photo.original, &photo.pictures) {
        if let Ok(mut file) = tokio::fs::File::open(&path).await {
            use tokio::io::AsyncReadExt;
            let mut head = [0u8; 16];
            let n = file.read(&mut head).await.unwrap_or(0);
            return Some((path, pictures::sniff(&head[..n])));
        }
    }
    None
}

#[derive(Deserialize)]
struct ImageQuery {
    size: Size,
}

async fn image(
    State(root): AppState,
    UrlPath(uuid): UrlPath<String>,
    Query(q): Query<ImageQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let photo = find(&root, &uuid)
        .await
        .map_err(ours)?
        .ok_or_else(|| not_found(format!("no photo {uuid}")))?;
    let drawn = match lookup(&photo).await.map_err(ours)? {
        Ok(drawn) => drawn,
        Err(why) => {
            return match whole_where_not_drawn(&photo, &headers).await? {
                Some(whole) => Ok(whole),
                None => Err(not_found(why)),
            }
        }
    };
    let mut failed = Vec::new();
    for at in best_first(&drawn, q.size.long_edge()) {
        // A full view of an unedited photo is its original, before a
        // smaller picture of it.
        if q.size == Size::Full && !at.as_shown() {
            if let Some((path, Some(ct))) = original_file(&photo).await {
                if ct.starts_with("image/") && pictures::drawable(ct) {
                    return whole_original(&path, &headers).await;
                }
            }
        }
        let etag = format!("\"{}\"", at.words());
        let from = match at {
            Drawn::Original { .. } => "original",
            Drawn::Lightroom { .. } | Drawn::ApplePhotos { .. } => "preview",
        };
        if is_fresh(&headers, &etag) {
            return Ok(not_modified(from, &etag));
        }
        match at.bytes(q.size.long_edge()).await {
            Ok(Some(bytes)) => {
                let bytes = turned(bytes, at, &uuid);
                return Ok(picture(bytes, from, &etag, &headers));
            }
            Ok(None) => failed.push(format!("{at}, is not on disk")),
            Err(e) => {
                tracing::warn!(photo = %uuid, picture = %at, "could not read: {e:#}");
                failed.push(format!("{e:#}"));
            }
        }
    }
    if let Some(whole) = whole_where_not_drawn(&photo, &headers).await? {
        return Ok(whole);
    }
    Err(not_found(format!(
        "no picture of it could be read: {}",
        failed.join("; ")
    )))
}

/// On a computer that does not draw originals, a photo with no picture
/// to serve is its original whole, when a browser draws its type.
async fn whole_where_not_drawn(
    photo: &NormalizedPhoto,
    headers: &HeaderMap,
) -> Result<Option<Response>, ApiError> {
    if DRAWS_ORIGINALS {
        return Ok(None);
    }
    match original_file(photo).await {
        Some((path, Some(ct))) if ct.starts_with("image/") && pictures::drawable(ct) => {
            whole_original(&path, headers).await.map(Some)
        }
        _ => Ok(None),
    }
}

/// An original drawn whole, as a picture.
async fn whole_original(path: &Path, headers: &HeaderMap) -> Result<Response, ApiError> {
    let bytes = tokio::fs::read(path)
        .await
        .with_context(|| format!("read {}", path.display()))
        .map_err(ours)?;
    let etag = format!("\"{}\"", blake3_hex(&bytes));
    Ok(picture(bytes, "original", &etag, headers))
}

/// A picture as its app shows it: its stored pixels, told how to turn
/// where the app says so apart from them (Lightroom).
fn turned(bytes: Vec<u8>, drawn: &Drawn, uuid: &str) -> Vec<u8> {
    let orientation = match drawn.orientation() {
        Ok(Some(orientation)) => orientation,
        Ok(None) => return bytes,
        Err(why) => {
            tracing::warn!(photo = %uuid, why, "serving the preview unturned");
            return bytes;
        }
    };
    if orientation == 1 {
        return bytes;
    }
    match pictures::with_orientation(&bytes, orientation) {
        Some(out) => out,
        None => {
            tracing::warn!(photo = %uuid, orientation, "preview is not a JPEG this can turn; serving it unturned");
            bytes
        }
    }
}

/// Whether the browser already holds the picture named `etag`.
fn is_fresh(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == etag)
}

fn picture_headers(from: &'static str, etag: &str) -> axum::http::response::Builder {
    Response::builder()
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::ETAG, etag)
        .header(IMAGE_FROM, from)
}

/// The browser's copy is current: an original is not drawn again.
fn not_modified(from: &'static str, etag: &str) -> Response {
    picture_headers(from, etag)
        .status(StatusCode::NOT_MODIFIED)
        .body(Body::empty())
        .unwrap_or_default()
}

/// A picture's bytes, typed by what they are. Not cached as immutable:
/// an edit in Lightroom changes the picture at the same address.
fn picture(bytes: Vec<u8>, from: &'static str, etag: &str, headers: &HeaderMap) -> Response {
    if is_fresh(headers, etag) {
        return not_modified(from, etag);
    }
    let builder = picture_headers(from, etag);
    let content_type = pictures::sniff(&bytes).unwrap_or("application/octet-stream");
    builder
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .unwrap_or_default()
}

/// The original file, a byte range at a time when asked, so a video can
/// play and seek. Only a type a browser draws is sent.
async fn original(
    State(root): AppState,
    UrlPath(uuid): UrlPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let photo = find(&root, &uuid)
        .await
        .map_err(ours)?
        .ok_or_else(|| not_found(format!("no photo {uuid}")))?;
    let Some((path, content_type)) = original_file(&photo).await else {
        return Err(not_found("its original is not on this computer"));
    };
    let Some(content_type) = content_type.filter(|ct| pictures::drawable(ct)) else {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("{} is not a type a browser draws", path.display()),
        ));
    };
    let file = tokio::fs::File::open(&path)
        .await
        .with_context(|| format!("open {}", path.display()))
        .map_err(ours)?;
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let range = pictures::byte_range(
        headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
        len,
    );
    let (start, end) = range.unwrap_or((0, len.saturating_sub(1)));
    let body = Body::from_stream(chunks(file, start, end + 1 - start));
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(
            header::CONTENT_LENGTH,
            if len == 0 { 0 } else { end + 1 - start },
        )
        .header(IMAGE_FROM, "original");
    if range.is_some() {
        builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{len}"))
                .map_err(|e| ours(anyhow::anyhow!("a Content-Range header: {e}")))?,
        );
    }
    builder
        .body(body)
        .map_err(|e| ours(anyhow::anyhow!("build the response: {e}")))
}

/// `len` bytes of `file` from `start`, read 256 KiB at a time.
fn chunks(
    file: tokio::fs::File,
    start: u64,
    len: u64,
) -> impl futures::Stream<Item = std::io::Result<Vec<u8>>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    futures::stream::unfold(
        (file, start, len, false),
        |(mut file, at, left, seeked)| async move {
            if left == 0 {
                return None;
            }
            if !seeked {
                if let Err(e) = file.seek(std::io::SeekFrom::Start(at)).await {
                    return Some((Err(e), (file, at, 0, true)));
                }
            }
            let mut buf = vec![0u8; left.min(256 * 1024) as usize];
            match file.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(buf), (file, at + n as u64, left - n as u64, true)))
                }
                Err(e) => Some((Err(e), (file, at, 0, true))),
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::test_sql;
    fn ten_forward() -> NormalizedPhoto {
        use datalib_photo_schema::{Exposure, MediaKind, Original, Place};
        NormalizedPhoto {
            uuid: "ten-forward".into(),
            source_id: "lr".into(),
            kind: MediaKind::Photo,
            title: Some("Ten Forward".into()),
            headline: None,
            caption: None,
            copyright: None,
            creator: None,
            captured_at: Some("2369-04-01T20:00:00-08:00".into()),
            offset_from: None,
            edited_at_utc: None,
            camera: None,
            lens: None,
            exposure: Exposure::default(),
            rating: None,
            pick: None,
            favorite: false,
            color_label: None,
            keywords: Vec::new(),
            people: Vec::new(),
            albums: Vec::new(),
            place: Place::default(),
            geo: None,
            h3: Vec::new(),
            width: None,
            height: None,
            duration_seconds: None,
            file_name: "ten_forward.jpg".into(),
            folder: None,
            original: Original::default(),
            pictures: Pictures::Lightroom {
                catalog: None,
                image_id_local: 1,
                file_uuid: "F1".into(),
            },
        }
    }

    /// The grid index, as its step makes it, with one more photo in it
    /// each call.
    async fn index_photo(root: &Path, uuid: &str, photo_json: &str, touched: &str) {
        let db = datalib_runtime::layout::grid_index_db(root);
        let pool = datalib_etl_render::grid_index::open_index(&db)
            .await
            .unwrap();
        test_sql!("INSERT INTO source_photos VALUES (?1, ?1, 'lr', ?2)")
            .query()
            .bind(uuid)
            .bind(photo_json)
            .execute(&pool)
            .await
            .unwrap();
        test_sql!(
            "INSERT INTO datalib_nodes (uuid, provider, kind, source_label, \
     sort_key, preview, is_document, touched_at_utc) \
     VALUES (?1, 'lightroom', 'Photo', 'Lightroom', ?1, '', 0, ?2)"
        )
        .query()
        .bind(uuid)
        .bind(touched)
        .execute(&pool)
        .await
        .unwrap();
        datalib_etl_render::grid_index::close_index(pool)
            .await
            .unwrap();
    }

    async fn list_all(root: &Path) -> Result<serde_json::Value, ApiError> {
        let listed = list(
            State(Arc::new(root.to_path_buf())),
            Query(ListQuery::default()),
        )
        .await;
        listed.map(|Json(body)| body)
    }

    /// A photo a newer build wrote, with a kind this one does not know,
    /// left the gallery as if the photo were not there.
    #[tokio::test]
    async fn a_photo_that_does_not_read_fails_the_list() {
        let root = tempfile::tempdir().unwrap();
        let good = serde_json::to_string(&ten_forward()).unwrap();
        index_photo(root.path(), "ten-forward", &good, "2369-04-01T00:00:00Z").await;
        let Ok(body) = list_all(root.path()).await else {
            panic!("a readable photo failed the list");
        };
        assert_eq!(body["photos"][0]["uuid"], "ten-forward");
        assert_eq!(body["photos"][0]["title"], "Ten Forward");

        let bad = r#"{"uuid": "holodeck-3", "kind": "hologram"}"#;
        index_photo(root.path(), "holodeck-3", bad, "2369-04-02T00:00:00Z").await;
        match list_all(root.path()).await {
            Ok(body) => panic!("listed as {body}"),
            Err(ApiError(status, msg)) => {
                assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
                assert!(msg.contains("holodeck-3"), "{msg}");
            }
        }
    }

    /// An Apple Photos photo is drawn from the pictures Photos keeps in
    /// its library: a thumbnail from the small one, a full view from the
    /// original, and either from Photos' drawing of an edit once there is
    /// one.
    #[tokio::test]
    async fn an_apple_photos_photo_is_drawn_from_its_library() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("Tng.photoslibrary");
        let file = |rel: &str, bytes: &[u8]| {
            let path = library.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
        };
        let jpeg = |what: &str| [&[0xFF, 0xD8, 0xFF][..], what.as_bytes()].concat();
        file("originals/1/1A2B.jpeg", &jpeg("original"));
        file(
            "resources/derivatives/masters/1/1A2B_4_5005_c.jpeg",
            &jpeg("small"),
        );
        let photo = NormalizedPhoto {
            source_id: "ap".into(),
            original: datalib_photo_schema::Original {
                absolute: Some(library.join("originals/1/1A2B.jpeg").display().to_string()),
                relative_to_catalog: None,
                shown: None,
            },
            pictures: Pictures::ApplePhotos {
                library: Some(library.display().to_string()),
                directory: "1".into(),
                uuid: "1A2B".into(),
            },
            ..ten_forward()
        };
        let json = serde_json::to_string(&photo).unwrap();
        index_photo(root.path(), "ten-forward", &json, "2369-04-01T00:00:00Z").await;

        let state = || State(Arc::new(root.path().to_path_buf()));
        let drawn = |size: Size| async move {
            let Ok(response) = image(
                state(),
                UrlPath("ten-forward".to_string()),
                Query(ImageQuery { size }),
                HeaderMap::new(),
            )
            .await
            else {
                panic!("no picture at {size:?}");
            };
            let from = response.headers()[IMAGE_FROM].to_str().unwrap().to_string();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (from, String::from_utf8_lossy(&body[3..]).into_owned())
        };
        assert_eq!(drawn(Size::Thumb).await, ("preview".into(), "small".into()));
        assert_eq!(
            drawn(Size::Full).await,
            ("original".into(), "original".into())
        );
        let Ok(Json(one_body)) = one(state(), UrlPath("ten-forward".to_string())).await else {
            panic!("no photo");
        };
        assert_eq!(one_body["previews_by"], "Photos");
        assert!(!one_body["previews"].is_null(), "{one_body}");

        file("resources/derivatives/1/1A2B_1_105_c.jpeg", &jpeg("edited"));
        assert_eq!(
            drawn(Size::Thumb).await,
            ("preview".into(), "edited".into())
        );
        assert_eq!(drawn(Size::Full).await, ("preview".into(), "edited".into()));
    }
}
