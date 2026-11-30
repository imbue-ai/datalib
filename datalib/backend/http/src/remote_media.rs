//! Remote media (issue #648): the allow-list of what a person let a
//! document load, and the download CAS the bytes land in. The app page
//! may not reach a remote host itself (`embed::APP_CSP`), so a
//! reference the person chose to load comes through `GET
//! /api/remote_media?url=…`, which is `'self'`: the first time the URL
//! is fetched — no cookie, no referrer, no browser fingerprint — and
//! kept under `system/remote_media/<sha256>`; after that it is served
//! from there and the host never hears of it again. A target that
//! resolves to a loopback, private or link-local address is refused:
//! with the token the route is reachable by anything the page runs,
//! and it must not become a way to read from the machine's own network.
//!
//! The allow rows are the one policy, and it is decided here: nothing
//! is fetched or served that no row covers, and the page learns which
//! of a document's references are covered by asking
//! (`POST /api/remote_media/check`) rather than by reading the rows
//! itself. What a `document` or `source` row covers is what the caller
//! says it is loading for. The server cannot work that out for itself: it
//! does not read render stores, and a document's references exist only
//! once the page has parsed its markdown. So the claim is believed from
//! the page's own loads, whose URLs the sanitizer alone writes, and never
//! from a link, whose URL the sender wrote ([`believed_context`]).

// The remote media CAS is keyed by sha256 until it is replaced
// (AGENTS.md §"Hashes").
#![allow(clippy::disallowed_types)]

use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::media::RemoteMediaRow;
use app_schema::remote_media::{parse_record_key, AllowScope};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use axum::response::{IntoResponse, Json};
use datalib_columns::{ColumnSpec, ColumnType};
use datalib_remote_fetch::{fetch, target, Refusal, RemotePolicy, MAX_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::embed::set_data_headers;
use crate::AppState;

/// The route that serves remote media, `?url=` naming what to load.
pub const ROUTE: &str = "/api/remote_media";

/// The status a refusal answers with: a malformed request is the
/// caller's (400), a private target or a URL no allow row covers is
/// refused (403), and everything upstream did or failed to do is a bad
/// gateway (502) with the reason in the body.
pub fn status_of(refusal: &Refusal) -> StatusCode {
    match refusal {
        Refusal::NotHttp(_) | Refusal::NoHost => StatusCode::BAD_REQUEST,
        Refusal::PrivateAddress(_) | Refusal::NotAllowed(_) => StatusCode::FORBIDDEN,
        _ => StatusCode::BAD_GATEWAY,
    }
}

// ── The policy: which row lets a URL load ────────────────────────────

/// What the caller is loading for. A `document` row covers its
/// `markdown_uuid`, a `source` row the source's id.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Context {
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

/// What a request gets to say it is loading for. A link in an email, opened
/// by the app, is a same-origin navigation whose query string is the
/// sender's, and it could name a source the person allowed to fetch a URL of
/// the sender's choosing.
pub fn believed_context(context: Context, headers: &HeaderMap) -> Context {
    if crate::auth::link_a_page_wrote(headers) {
        Context::default()
    } else {
        context
    }
}

/// What a log line keeps of a URL a page asked for: its host, or nothing
/// when it is not a URL.
pub fn logged_host(raw: &str) -> String {
    Url::parse(raw).map(|u| host_key(&u)).unwrap_or_default()
}

/// The host as a `host` row names it — the same spelling the page's
/// `URL.host` gives: the port only when it is written and not the
/// scheme's own.
pub fn host_key(url: &Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        (None, _) => String::new(),
    }
}

/// The row that lets `url` load in `ctx`, widest first — so the
/// answer names the broadest reason — or `None`.
pub fn covered<'a>(
    url: &Url,
    ctx: &Context,
    rows: &'a [RemoteMediaAllowRow],
) -> Option<&'a RemoteMediaAllowRow> {
    let scoped = |scope: AllowScope, key: Option<&str>| {
        let key = key?;
        rows.iter()
            .find(|r| AllowScope::parse(&r.scope) == Some(scope) && r.key == key)
    };
    let host = host_key(url);
    scoped(AllowScope::Source, ctx.source.as_deref())
        .or_else(|| scoped(AllowScope::Document, ctx.document.as_deref()))
        .or_else(|| {
            scoped(
                AllowScope::Host,
                Some(host.as_str()).filter(|h| !h.is_empty()),
            )
        })
        .or_else(|| scoped(AllowScope::Url, Some(url.as_str())))
}

#[derive(Deserialize)]
pub struct CheckRequest {
    #[serde(flatten)]
    pub context: Context,
    pub urls: Vec<String>,
}

#[derive(Serialize)]
pub struct Covered {
    /// The URL as the caller wrote it.
    pub url: String,
    pub rule: RemoteMediaAllowRow,
}

#[derive(Serialize)]
pub struct CheckResponse {
    /// Every URL asked about that a row covers, with the row. A URL not
    /// here is not loaded.
    pub allowed: Vec<Covered>,
}

pub async fn check(State(s): State<AppState>, Json(req): Json<CheckRequest>) -> Response<Body> {
    let rows = match s.app.list_remote_allows().await {
        Ok(rows) => rows,
        Err(e) => return internal(e),
    };
    let allowed = req
        .urls
        .iter()
        .filter_map(|raw| {
            let url = target(raw).ok()?;
            let rule = covered(&url, &req.context, &rows)?;
            Some(Covered {
                url: raw.clone(),
                rule: rule.clone(),
            })
        })
        .collect();
    Json(CheckResponse { allowed }).into_response()
}

// ── The route: the CAS first, the host once ──────────────────────────

#[derive(Deserialize)]
pub struct MediaQuery {
    pub url: String,
    #[serde(flatten)]
    pub context: Context,
}

fn cas_path(root: &std::path::Path, sha256: &str) -> std::path::PathBuf {
    datalib_core::layout::remote_media_dir(root).join(sha256)
}

/// The bytes for a URL some row lets load in `ctx`: from the CAS when
/// it has been fetched before, else fetched, kept, and recorded.
async fn bytes_for(s: &AppState, q: &MediaQuery) -> Result<(String, Vec<u8>), Refusal> {
    let parsed = target(&q.url)?;
    let rows = s
        .app
        .list_remote_allows()
        .await
        .map_err(|e| Refusal::Transport(format!("read the allow-list: {e}")))?;
    if covered(&parsed, &q.context, &rows).is_none() {
        return Err(Refusal::NotAllowed(parsed.to_string()));
    }
    let url = parsed.to_string();
    if let Ok(Some(row)) = s.app.get_remote_media(&url).await {
        if let Ok(body) = tokio::fs::read(cas_path(&s.root, &row.sha256)).await {
            return Ok((row.content_type, body));
        }
        tracing::warn!(
            host = %host_key(&parsed),
            sha256 = row.sha256,
            "remote media: recorded but not in the CAS; fetching again"
        );
    }
    let fetched = fetch(&url, &RemotePolicy::current(), MAX_BYTES).await?;
    let sha256 = hex(&Sha256::digest(&fetched.body));
    let dir = datalib_core::layout::remote_media_dir(&s.root);
    let io = |e: std::io::Error| Refusal::Transport(format!("keep in the CAS: {e}"));
    tokio::fs::create_dir_all(&dir).await.map_err(io)?;
    let dest = cas_path(&s.root, &sha256);
    let body = fetched.body;
    let body = tokio::task::spawn_blocking(move || {
        datalib_runtime::atomic::write(&dest, &body).map(|()| body)
    })
    .await
    .map_err(|e| Refusal::Transport(format!("keep in the CAS: {e}")))?
    .map_err(io)?;
    let (fetched_at_utc, tz_offset) =
        datalib_time::IsoOffsetTimestamp::now_local().to_utc_and_offset();
    s.app
        .record_remote_media(RemoteMediaRow {
            url: url.clone(),
            sha256,
            content_type: fetched.content_type.clone(),
            byte_size: body.len() as i64,
            fetched_at_utc,
            tz_offset: Some(tz_offset),
        })
        .await
        .map_err(|e| Refusal::Transport(format!("record the fetch: {e}")))?;
    Ok((fetched.content_type, body))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn response(content_type: &str, body: Vec<u8>) -> Response<Body> {
    let mut resp = Response::new(Body::from(body));
    let headers = resp.headers_mut();
    set_data_headers(headers, content_type);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    resp
}

pub async fn get_media(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MediaQuery>,
) -> Response<Body> {
    let q = MediaQuery {
        context: believed_context(q.context, &headers),
        ..q
    };
    match bytes_for(&s, &q).await {
        Ok((content_type, body)) => response(&content_type, body),
        Err(refusal) => {
            let host = logged_host(&q.url);
            tracing::info!(host, "remote media from {host}: {}", refusal.logged());
            (status_of(&refusal), refusal.to_string()).into_response()
        }
    }
}

// ── The allow-list, and both tables as data ──────────────────────────

/// A typed table (`docs/dev/cards.md` § "Typed tables") over one of
/// the store's tables, so `tableView({url})` shows it as it is.
#[derive(Debug, Serialize)]
pub struct TableResponse<T: Serialize> {
    pub columns: Vec<ColumnSpec>,
    pub row_key: &'static str,
    pub rows: Vec<T>,
}

fn allow_columns() -> Vec<ColumnSpec> {
    vec![
        ColumnSpec::new("scope", "Scope", ColumnType::Text).describe(
            "What the row lets load: one url, everything in one document, everything on one \
             host, or everything from one source.",
        ),
        ColumnSpec::new("key", "Key", ColumnType::Text)
            .describe("The URL, the document's markdown uuid, the host, or the source's id."),
        ColumnSpec::new("created_at_utc", "Allowed", ColumnType::Timestamp),
        ColumnSpec::new("allow_uuid", "Id", ColumnType::Text).hidden(),
    ]
}

fn media_columns() -> Vec<ColumnSpec> {
    vec![
        ColumnSpec::new("url", "URL", ColumnType::Text),
        ColumnSpec::new("content_type", "Type", ColumnType::Text),
        ColumnSpec::new("byte_size", "Size", ColumnType::Bytes),
        ColumnSpec::new("fetched_at_utc", "Fetched", ColumnType::Timestamp),
        ColumnSpec::new("sha256", "Content hash", ColumnType::Text)
            .describe("The file under system/remote_media/ holding the bytes.")
            .hidden(),
    ]
}

fn internal(e: impl std::fmt::Display) -> Response<Body> {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
}

pub async fn list_allows(State(s): State<AppState>) -> Response<Body> {
    match s.app.list_remote_allows().await {
        Ok(rows) => Json(TableResponse {
            columns: allow_columns(),
            row_key: "allow_uuid",
            rows,
        })
        .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct AllowRequest {
    pub scope: AllowScope,
    pub key: String,
}

pub async fn post_allow(
    State(s): State<AppState>,
    Json(req): Json<AllowRequest>,
) -> Response<Body> {
    let key = req.key.trim();
    if key.is_empty() {
        return (StatusCode::BAD_REQUEST, "an allow needs a key").into_response();
    }
    if req.scope == AllowScope::Record && parse_record_key(key).is_none() {
        return (
            StatusCode::BAD_REQUEST,
            "a record allow's key is `<source id>/<file id>`",
        )
            .into_response();
    }
    match s.app.allow_remote(req.scope, key).await {
        Ok(row) => (StatusCode::CREATED, Json::<RemoteMediaAllowRow>(row)).into_response(),
        Err(e) => internal(e),
    }
}

pub async fn delete_allow(
    State(s): State<AppState>,
    Path(allow_uuid): Path<String>,
) -> Response<Body> {
    match s.app.delete_remote_allow(&allow_uuid).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => internal(e),
    }
}

pub async fn list_media(State(s): State<AppState>) -> Response<Body> {
    match s.app.list_remote_media().await {
        Ok(rows) => Json(TableResponse {
            columns: media_columns(),
            row_key: "url",
            rows,
        })
        .into_response(),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_refusal_has_the_status_its_kind_deserves() {
        assert_eq!(
            status_of(&Refusal::NotHttp(String::new())),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status_of(&Refusal::PrivateAddress("127.0.0.1".parse().unwrap())),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status_of(&Refusal::UpstreamStatus(404)),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            status_of(&Refusal::NotMedia(String::new())),
            StatusCode::BAD_GATEWAY
        );
    }

    fn row(scope: AllowScope, key: &str) -> RemoteMediaAllowRow {
        RemoteMediaAllowRow {
            allow_uuid: format!("{}:{key}", scope.as_str()),
            scope: scope.as_str().to_string(),
            key: key.to_string(),
            created_at_utc: String::new(),
            tz_offset: None,
        }
    }

    /// The four scopes, widest first; a `document` or `source` row
    /// only for the context the caller names.
    #[test]
    fn a_row_covers_by_url_host_document_or_source() {
        let url = Url::parse("https://cdn.example/a.png").unwrap();
        let ctx = Context {
            document: Some("doc-1".into()),
            source: Some("mail".into()),
        };
        assert!(covered(&url, &ctx, &[]).is_none());
        let by = |rows: &[RemoteMediaAllowRow]| covered(&url, &ctx, rows).map(|r| r.scope.clone());
        assert_eq!(
            by(&[row(AllowScope::Url, url.as_str())]).as_deref(),
            Some("url")
        );
        assert_eq!(
            by(&[row(AllowScope::Host, "cdn.example")]).as_deref(),
            Some("host")
        );
        assert_eq!(
            by(&[row(AllowScope::Document, "doc-1")]).as_deref(),
            Some("document")
        );
        assert!(by(&[row(AllowScope::Document, "doc-2")]).is_none());
        assert_eq!(
            by(&[row(AllowScope::Source, "mail")]).as_deref(),
            Some("source")
        );
        assert!(covered(
            &url,
            &Context::default(),
            &[row(AllowScope::Source, "mail")]
        )
        .is_none());
        assert_eq!(
            by(&[
                row(AllowScope::Url, url.as_str()),
                row(AllowScope::Host, "cdn.example"),
                row(AllowScope::Source, "mail"),
            ])
            .as_deref(),
            Some("source")
        );
        // A row this build cannot read covers nothing.
        let mut unknown = row(AllowScope::Host, "cdn.example");
        unknown.scope = "planet".into();
        assert!(by(&[unknown]).is_none());
    }

    #[test]
    fn a_host_key_carries_only_a_written_non_default_port() {
        let key = |u: &str| host_key(&Url::parse(u).unwrap());
        assert_eq!(key("https://cdn.example/a.png"), "cdn.example");
        assert_eq!(key("https://cdn.example:443/a.png"), "cdn.example");
        assert_eq!(key("http://cdn.example:8080/a.png"), "cdn.example:8080");
        assert_eq!(key("https://CDN.Example/a.png"), "cdn.example");
    }
}
