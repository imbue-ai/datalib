//! `GET /cells/{z}/{x}/{y}?q=…`: the rows a search holds in each H3 cell
//! that touches one web map tile, as a Mapbox Vector Tile, for the places
//! map card. The map keeps the tiles it has fetched, so panning back to
//! a place it has drawn asks for nothing.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use datalib_h3_tiles::TileId;
use datalib_unified_grid_and_search_index::query::parse_query;
use serde::Deserialize;

use super::{ranked, vectors_stamp, Index};

/// How many of free text's ranked rows are placed: the best matches,
/// as the embedding map lights up, not every mention.
const FREE_TEXT_HITS: usize = 2000;

#[derive(Debug, Deserialize)]
pub struct TileParams {
    pub q: Option<String>,
    /// Resolutions finer (positive) or coarser than the zoom picks.
    pub detail: Option<i8>,
}

pub async fn handler(
    State(s): State<Index>,
    Path((z, x, y)): Path<(u8, u32, u32)>,
    Query(p): Query<TileParams>,
) -> Response {
    let Some(tile) = TileId::new(z, x, y) else {
        return refuse(format!("no tile {z}/{x}/{y}"));
    };
    let q = p.q.unwrap_or_default();
    let parsed = parse_query(&q);
    if let Some(why) = parsed.refusal() {
        return refuse(why);
    }
    let (parsed, key) = match super::with_people(&s.root, &q, parsed).await {
        Ok(read) => read,
        Err(why) => return failed(why),
    };
    let head = match s.repo.head().await {
        Ok(head) => head,
        Err(e) => return failed(format!("read the index: {e}")),
    };
    let vectors = vectors_stamp(&s, &parsed);
    let resolution = datalib_h3_tiles::resolution_for_zoom(z, p.detail.unwrap_or(0));
    let among = if parsed.free_text.is_empty() {
        None
    } else {
        match ranked(&s, &key, &parsed, head, vectors).await {
            Ok(r) => Some(
                r.list
                    .iter()
                    .take(FREE_TEXT_HITS)
                    .map(|e| e.uuid.clone())
                    .collect::<Vec<_>>(),
            ),
            Err(e) => return failed(format!("free-text search failed: {e}")),
        }
    };
    let Some(cells) = datalib_h3_tiles::cells_touching(tile, resolution) else {
        return refuse(format!(
            "tile {z}/{x}/{y} holds too many cells at {resolution}"
        ));
    };
    let ranges = datalib_h3::merged_ranges(&cells);
    let counts = match s
        .repo
        .cell_counts(&parsed, resolution, Some(&ranges), among.as_deref())
        .await
    {
        Ok(counts) => counts,
        Err(e) => return failed(format!("count rows by cell: {e}")),
    };
    let counts: Vec<_> = counts
        .into_iter()
        .filter_map(|(stored, n)| Some((datalib_h3::from_stored(stored)?, n)))
        .collect();
    (
        [(header::CONTENT_TYPE, "application/vnd.mapbox-vector-tile")],
        Body::from(datalib_h3_tiles::encode(tile, &counts)),
    )
        .into_response()
}

fn refuse(why: String) -> Response {
    (StatusCode::BAD_REQUEST, why).into_response()
}

fn failed(why: String) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
}
