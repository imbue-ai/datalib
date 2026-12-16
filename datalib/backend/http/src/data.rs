//! `GET /data/<group>/<function>/<kind>/…`: what a step keeps, by the
//! address a page links it with. The route knows the blob store's shape
//! (`datalib/backend/blob_store/README.md`) and nothing else about a
//! step; it picks a handler by the kind the path names.

use std::collections::{BTreeMap, HashSet};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, Response, StatusCode};
use axum::response::{IntoResponse, Json};
use serde::{Deserialize, Serialize};
use strum::EnumString;

use crate::embed::set_data_headers;
use crate::AppState;
use datalib_blob_store::KeyAddress;

/// What an address under a step names; a kind this build does not know
/// is "not found", like any address it cannot answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString)]
#[strum(serialize_all = "snake_case")]
enum DataKind {
    /// A row of the step's blob store, by its hash; or a MIME part of a
    /// message stored there, `<hash>/part/<hash of the part's bytes>`.
    Blob,
    /// What a key holds, `<edge table>/<ref>`, as a document names it
    /// whether or not its bytes are held; with `/part/<hash>`, a MIME part
    /// of the message it holds. "Not found" until the bytes land.
    Ref,
}

pub async fn get_data(
    State(s): State<AppState>,
    Path((group, function, kind, rest)): Path<(String, String, String, String)>,
) -> Response<Body> {
    if !is_a_groups_tree(&s, &group, &function) {
        return not_found();
    }
    match kind.parse::<DataKind>() {
        Ok(DataKind::Blob) => blob(&s, &group, &function, &rest).await,
        Ok(DataKind::Ref) => key(&s, &group, &function, &rest).await,
        Err(_) => not_found(),
    }
}

/// Whether `<group>/<function>` is a tree under one of the config's
/// groups. The group is looked up, never taken as given, and the function
/// must be one folder name (the router decodes `%2F`, so it can arrive
/// holding a `/`), so the path cannot reach `system/` or anything else
/// that is not a group's. The step itself need not be declared: a source
/// can be render-only, its render reading an `ingest` tree no step of
/// this config writes.
fn is_a_groups_tree(s: &AppState, group: &str, function: &str) -> bool {
    datalib_config::usable_function(function)
        && datalib_step_graph::config_check::load_config(&s.root)
            .is_ok_and(|c| c.cfg.groups.iter().any(|g| g.id == group))
}

/// The key `rest` names: its edge table, then its ref, which the router
/// has decoded and which may hold `/`, then an optional `/part/<hash>`.
fn key_of(rest: &str) -> Option<(&str, &str, Option<&str>)> {
    let (edge, r) = rest.split_once('/')?;
    let (r, part) = match r.rsplit_once("/part/") {
        Some((r, part)) if datalib_blob_store::is_hash(part) => (r, Some(part)),
        _ => (r, None),
    };
    (datalib_blob_store::is_edge(edge) && !r.is_empty()).then_some((edge, r, part))
}

async fn key(s: &AppState, group: &str, function: &str, rest: &str) -> Response<Body> {
    let Some((edge, r, part)) = key_of(rest) else {
        return not_held();
    };
    let path = s
        .root
        .join(group)
        .join(function)
        .join(datalib_blob_store::BLOBS_DB);
    match datalib_blob_store::read_ref(&path, edge, r, part).await {
        Ok(Some(stored)) => {
            let content_type = stored
                .content_type
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let mut resp = response(&content_type, stored.bytes);
            // A key's bytes can be replaced in place (Notion re-uploads a
            // file under the same slot), so the answer is asked again.
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-cache"),
            );
            resp
        }
        Ok(None) => not_held(),
        Err(e) => {
            tracing::error!(store = %path.display(), error = %e, "read a key");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read the blob store",
            )
                .into_response()
        }
    }
}

/// The most addresses one ask may name: more than any page draws.
const MOST_ASKED: usize = 10_000;

#[derive(Deserialize)]
pub struct HeldAsk {
    addresses: Vec<String>,
}

#[derive(Serialize)]
struct HeldAnswer {
    held: Vec<String>,
}

/// `POST /api/data/held`: which of the key addresses a page found in a
/// body hold bytes, so it can draw the rest as not downloaded. One open
/// and one query per step's blob store; an address that is not a key
/// address, or names no group's tree, is not held.
pub async fn post_held(State(s): State<AppState>, Json(ask): Json<HeldAsk>) -> Response<Body> {
    if ask.addresses.len() > MOST_ASKED {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("ask about at most {MOST_ASKED} addresses at once"),
        )
            .into_response();
    }
    let mut by_step: BTreeMap<(String, String), Vec<(&str, KeyAddress)>> = BTreeMap::new();
    for address in &ask.addresses {
        if let Some(key) = datalib_blob_store::parse_ref_address(address) {
            by_step
                .entry((key.group.clone(), key.function.clone()))
                .or_default()
                .push((address, key));
        }
    }
    let mut held = Vec::new();
    for ((group, function), keys) in by_step {
        if !is_a_groups_tree(&s, &group, &function) {
            continue;
        }
        let path = s
            .root
            .join(&group)
            .join(&function)
            .join(datalib_blob_store::BLOBS_DB);
        let pairs: Vec<(&str, &str)> = keys
            .iter()
            .map(|(_, k)| (k.edge.as_str(), k.r.as_str()))
            .collect();
        match datalib_blob_store::held_refs(&path, &pairs).await {
            Ok(found) => {
                let found: HashSet<(String, String)> = found.into_iter().collect();
                held.extend(
                    keys.into_iter()
                        .filter(|(_, k)| found.contains(&(k.edge.clone(), k.r.clone())))
                        .map(|(address, _)| address.to_string()),
                );
            }
            Err(e) => {
                tracing::error!(store = %path.display(), error = %e, "read which keys are held");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not read the blob store",
                )
                    .into_response();
            }
        }
    }
    Json(HeldAnswer { held }).into_response()
}

/// A key nothing has been stored under yet. Asked again each time, since
/// a fetch can land at any moment.
fn not_held() -> Response<Body> {
    let mut resp = StatusCode::NOT_FOUND.into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn blob(s: &AppState, group: &str, function: &str, rest: &str) -> Response<Body> {
    let (hash, part) = match rest.split('/').collect::<Vec<_>>()[..] {
        [hash] => (hash, None),
        [hash, "part", part] => (hash, Some(part)),
        _ => return not_found(),
    };
    if !datalib_blob_store::is_hash(hash) || part.is_some_and(|p| !datalib_blob_store::is_hash(p)) {
        return not_found();
    }
    let path = s
        .root
        .join(group)
        .join(function)
        .join(datalib_blob_store::BLOBS_DB);
    let read = match part {
        None => datalib_blob_store::read(&path, hash).await,
        Some(part) => datalib_blob_store::read_part(&path, hash, part).await,
    };
    match read {
        Ok(Some(stored)) => {
            let content_type = stored
                .content_type
                .unwrap_or_else(|| "application/octet-stream".to_string());
            response(&content_type, stored.bytes)
        }
        Ok(None) => not_found(),
        Err(e) => {
            tracing::error!(store = %path.display(), error = %e, "read a blob");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read the blob store",
            )
                .into_response()
        }
    }
}

/// The bytes, kept by the browser for good since an address never names
/// other bytes, and served as data: they run nothing in our origin.
fn response(content_type: &str, body: Vec<u8>) -> Response<Body> {
    let mut resp = Response::new(Body::from(body));
    let headers = resp.headers_mut();
    set_data_headers(headers, content_type);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    resp
}

fn not_found() -> Response<Body> {
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key is its edge table, then its ref whatever it holds, then an
    /// optional part; nothing else names one.
    #[test]
    fn a_key_is_an_edge_then_a_ref_then_a_part() {
        let part = "a".repeat(64);
        assert_eq!(
            key_of("slack_attachments/F0TEA"),
            Some(("slack_attachments", "F0TEA", None))
        );
        assert_eq!(
            key_of("notion_attachments/https://f.example/ws/9c/tea.png"),
            Some((
                "notion_attachments",
                "https://f.example/ws/9c/tea.png",
                None
            ))
        );
        assert_eq!(
            key_of(&format!("email_blobs/M1/part/{part}")),
            Some(("email_blobs", "M1", Some(part.as_str())))
        );
        for bad in [
            "",
            "slack_attachments",
            "slack_attachments/",
            "../system/x",
            "Slack/F0",
        ] {
            assert_eq!(key_of(bad), None, "{bad:?}");
        }
    }
}
