//! Remote media (issue #648): the allow-list of what a person let a
//! document load. A source's download fetches what a row covers into its
//! own blob store, and the page names each image by its key there
//! (`datalib/backend/etl/README.md` §"A document's remote media"); this
//! server fetches nothing from a remote host.
//!
//! The allow rows are the one policy, decided by
//! `app_schema::remote_media::covering`, and the page learns which of a
//! document's references are covered by asking (`POST
//! /api/remote_media/check`) rather than by reading the rows itself, so it
//! can say which held-back image waits for a download. What a `document`
//! or `source` row covers is what the caller says it is loading for.

use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::{covering, parse_record_key, AllowScope, Loading};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Response, StatusCode};
use axum::response::{IntoResponse, Json};
use datalib_columns::{ColumnSpec, ColumnType};
use datalib_remote_fetch::{host_key, target};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::AppState;

// ── The policy: which row lets a URL load ────────────────────────────

/// What the caller is loading for. A `document` row covers its
/// `document_uuid`, a `source` row the source's id.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Context {
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

/// The row that lets `url` load in `ctx`
/// (`app_schema::remote_media::covering`), or `None`.
pub fn covered<'a>(
    url: &Url,
    ctx: &Context,
    rows: &'a [RemoteMediaAllowRow],
) -> Option<&'a RemoteMediaAllowRow> {
    let host = host_key(url);
    covering(
        rows,
        &Loading {
            url: url.as_str(),
            host: &host,
            document: ctx.document.as_deref(),
            source: ctx.source.as_deref(),
        },
    )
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

// ── The allow-list as data ──────────────────────────────────────────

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
            .describe("The URL, the document's document uuid, the host, or the source's id."),
        ColumnSpec::new("created_at_utc", "Allowed", ColumnType::Timestamp),
        ColumnSpec::new("allow_uuid", "Id", ColumnType::Text).hidden(),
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
