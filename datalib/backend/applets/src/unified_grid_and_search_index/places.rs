//! `GET /node/{uuid}`: one node of a source's tree by its uuid, what a
//! `/name/node/<uuid>` address opens. The tree's levels are the Library
//! routes' (`library.rs`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_unified_grid_and_search_index::places::Node;

use super::Index;

/// An error is `{"error": …}`, as the gateway's own are.
pub(super) type Refusal = (StatusCode, Json<serde_json::Value>);

pub(super) fn refuse(status: StatusCode, why: String) -> Refusal {
    (status, Json(serde_json::json!({ "error": why })))
}

/// `GET /node/{uuid}`: the node a `datalib:node/…` link names, or 404.
pub async fn node_handler(
    State(s): State<Index>,
    Path(uuid): Path<String>,
) -> Result<Json<Node>, Refusal> {
    match s.repo.node(&uuid).await {
        Ok(Some(node)) => Ok(Json(node)),
        Ok(None) => Err(refuse(
            StatusCode::NOT_FOUND,
            format!("this library has no node {uuid}"),
        )),
        Err(e) => Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}
