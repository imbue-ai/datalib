//! `GET /cells/{z}/{x}/{y}?q=…`: the rows a search holds in each H3 cell
//! that touches one web map tile, as a Mapbox Vector Tile, for the places
//! map card; `/track_cells/…` the recorded tracks that went through each. The
//! map keeps the tiles it has fetched, so panning back to
//! a place it has drawn asks for nothing.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use datalib_h3_tiles::TileId;
use datalib_unified_grid_and_search_index::query::{parse_query, ParsedQuery};
use serde::Deserialize;

use super::{ranked_documents, Index};

#[derive(Debug, Deserialize)]
pub struct TileParams {
    pub q: Option<String>,
    /// Resolutions finer (positive) or coarser than the zoom picks.
    pub detail: Option<i8>,
}

/// `GET /cells/{z}/{x}/{y}`: the nodes that have a place.
pub async fn handler(
    State(s): State<Index>,
    Path(zxy): Path<(u8, u32, u32)>,
    Query(p): Query<TileParams>,
) -> Response {
    let asked = match ask(&s, zxy, p).await {
        Ok(asked) => asked,
        Err(answer) => return answer,
    };
    let Some(ranges) = datalib_h3_tiles::ranges_touching(asked.tile, asked.resolution) else {
        return too_many(&asked, asked.resolution);
    };
    let counts = s
        .repo
        .cell_counts(
            &asked.q,
            asked.resolution,
            Some(&ranges),
            asked.among.as_deref(),
        )
        .await;
    match counts {
        Ok(counts) => drawn(asked.tile, counts),
        Err(e) => failed(format!("count rows by cell: {e}")),
    }
}

/// `GET /track_cells/{z}/{x}/{y}`: the recorded tracks that went through
/// each cell. Zoomed in past the resolution a source's tracks are held at,
/// its cells are drawn at that one, larger and larger on screen.
pub async fn tracks_handler(
    State(s): State<Index>,
    Path(zxy): Path<(u8, u32, u32)>,
    Query(p): Query<TileParams>,
) -> Response {
    let asked = match ask(&s, zxy, p).await {
        Ok(asked) => asked,
        Err(answer) => return answer,
    };
    let all_held = match s.repo.track_resolutions().await {
        Ok(held) => held,
        Err(e) => return failed(e.to_string()),
    };
    let mut counts = Vec::new();
    for held in all_held {
        let resolution = asked.resolution.min(held);
        let Some(cells) = datalib_h3_tiles::cells_touching(asked.tile, resolution) else {
            return too_many(&asked, resolution);
        };
        let ranges = datalib_h3::merged_ranges_at(&cells, held);
        let counted = s
            .repo
            .track_counts(&asked.q, resolution, &ranges, asked.among.as_deref())
            .await;
        match counted {
            Ok(counted) => counts.extend(counted),
            Err(e) => return failed(e.to_string()),
        }
    }
    drawn(asked.tile, summed(counts))
}

/// Two sources' tracks, held at two resolutions, can be drawn at one.
fn summed(counts: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    let mut by_cell = std::collections::BTreeMap::new();
    for (cell, n) in counts {
        *by_cell.entry(cell).or_insert(0) += n;
    }
    by_cell.into_iter().collect()
}

/// What a tile's URL asks for, read.
struct Asked {
    tile: TileId,
    q: ParsedQuery,
    /// The documents a free text search finds, when there is any text.
    among: Option<Vec<String>>,
    resolution: datalib_h3::Resolution,
}

async fn ask(s: &Index, (z, x, y): (u8, u32, u32), p: TileParams) -> Result<Asked, Response> {
    let tile = TileId::new(z, x, y).ok_or_else(|| refuse(format!("no tile {z}/{x}/{y}")))?;
    let q = p.q.unwrap_or_default();
    let parsed = parse_query(&q);
    if let Some(why) = parsed.refusal() {
        return Err(refuse(why));
    }
    let (parsed, key) = super::with_people(s, &q, parsed).await.map_err(failed)?;
    let among = if parsed.free_text.is_empty() {
        None
    } else {
        let documents = ranked_documents(s, &key, &parsed).await;
        Some(documents.map_err(|e| failed(format!("free-text search failed: {e}")))?)
    };
    Ok(Asked {
        tile,
        q: parsed,
        among,
        resolution: datalib_h3_tiles::resolution_for_zoom(z, p.detail.unwrap_or(0)),
    })
}

fn drawn(tile: TileId, counts: Vec<(i64, i64)>) -> Response {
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

fn too_many(asked: &Asked, resolution: datalib_h3::Resolution) -> Response {
    let TileId { z, x, y } = asked.tile;
    refuse(format!(
        "tile {z}/{x}/{y} holds too many cells at {resolution}"
    ))
}

fn refuse(why: String) -> Response {
    (StatusCode::BAD_REQUEST, why).into_response()
}

fn failed(why: String) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, why).into_response()
}
