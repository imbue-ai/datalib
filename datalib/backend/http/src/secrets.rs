//! `GET /api/secrets`, `PUT`/`DELETE /api/secrets/{name}`: the secrets a
//! person pasted for steps, kept by `datalib_runtime::secrets`. A value
//! goes in and is never sent back: the list says only which names are set
//! and when. A value travels in the request body, which the request log
//! does not record (`request_log.rs`).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;

use datalib_runtime::secrets;

use crate::AppState;

#[derive(Debug, Serialize)]
pub struct SecretEntry {
    pub name: String,
    pub set_at: String,
}

pub async fn list(State(s): State<AppState>) -> Result<Json<Vec<SecretEntry>>, StatusCode> {
    let listed = secrets::list(&s.root).map_err(|e| {
        tracing::error!("secrets: list: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(
        listed
            .into_iter()
            .map(|(name, at)| SecretEntry {
                name,
                set_at: chrono::DateTime::<chrono::Local>::from(at)
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            })
            .collect(),
    ))
}

/// The body is the value, as text.
pub async fn put(State(s): State<AppState>, Path(name): Path<String>, body: Bytes) -> StatusCode {
    if !secrets::valid_name(&name) {
        return StatusCode::BAD_REQUEST;
    }
    if body.len() > secrets::MAX_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE;
    }
    let Ok(value) = std::str::from_utf8(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    if value.trim().is_empty() {
        return StatusCode::BAD_REQUEST;
    }
    match secrets::write(&s.root, &name, value) {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(e) => {
            tracing::error!("secrets: write {name}: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

pub async fn delete(State(s): State<AppState>, Path(name): Path<String>) -> StatusCode {
    if !secrets::valid_name(&name) {
        return StatusCode::BAD_REQUEST;
    }
    match secrets::delete(&s.root, &name) {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(e) => {
            tracing::error!("secrets: delete {name}: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
