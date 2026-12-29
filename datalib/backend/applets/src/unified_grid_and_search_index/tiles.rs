//! `GET /cells/{z}/{x}/{y}?q=…`: the rows a search holds in each H3 cell
//! that touches one web map tile and, with `tracks=true`, the recorded tracks
//! that went through each, as a Mapbox Vector Tile, for the places map card.
//! The map keeps the tiles it has fetched, so panning back to a place it has
//! drawn asks for nothing.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use datalib_h3::CellIndex;
use datalib_h3_tiles::TileId;
use datalib_unified_grid_and_search_index::query::{parse_query, ParsedQuery};
use serde::Deserialize;

use super::{ranked_documents, Index, Unread};

#[derive(Debug, Deserialize)]
pub struct TileParams {
    pub q: Option<String>,
    /// Resolutions finer (positive) or coarser than the zoom picks.
    pub detail: Option<i8>,
    /// Whether to count the recorded tracks through each cell too.
    #[serde(default)]
    pub tracks: bool,
}

pub async fn handler(
    State(s): State<Index>,
    Path(zxy): Path<(u8, u32, u32)>,
    Query(p): Query<TileParams>,
) -> Response {
    let with_tracks = p.tracks;
    let counted = async {
        let asked = ask(&s, zxy, p).await?;
        let nodes = nodes_by_cell(&s, &asked).await?;
        let tracks = match with_tracks {
            true => tracks_by_cell(&s, &asked).await?,
            false => Vec::new(),
        };
        Ok(datalib_h3_tiles::encode(asked.tile, &nodes, &tracks))
    };
    match counted.await {
        Ok(tile) => (
            [(header::CONTENT_TYPE, "application/vnd.mapbox-vector-tile")],
            Body::from(tile),
        )
            .into_response(),
        Err(answer) => answer,
    }
}

type Counts = Vec<(CellIndex, i64)>;

async fn nodes_by_cell(s: &Index, asked: &Asked) -> Result<Counts, Response> {
    let ranges = datalib_h3_tiles::ranges_touching(asked.tile, asked.resolution)
        .ok_or_else(|| too_many(asked, asked.resolution))?;
    let among = asked.among.as_deref();
    let counts = s
        .repo
        .cell_counts(&asked.q, asked.resolution, Some(&ranges), among)
        .await
        .map_err(|e| failed(format!("count rows by cell: {e}")))?;
    Ok(cells_of(counts))
}

/// Zoomed in past the resolution a source's tracks are held at, its cells
/// are drawn at that one, larger and larger on screen.
async fn tracks_by_cell(s: &Index, asked: &Asked) -> Result<Counts, Response> {
    let all_held = s.repo.track_resolutions().await;
    let mut counts = Vec::new();
    for held in all_held.map_err(|e| failed(e.to_string()))? {
        let resolution = asked.resolution.min(held);
        let cells = datalib_h3_tiles::cells_touching(asked.tile, resolution)
            .ok_or_else(|| too_many(asked, resolution))?;
        let ranges = datalib_h3::merged_ranges_at(&cells, held);
        let counted = s
            .repo
            .track_counts(&asked.q, resolution, &ranges, asked.among.as_deref())
            .await;
        counts.extend(counted.map_err(|e| failed(e.to_string()))?);
    }
    Ok(cells_of(summed(counts)))
}

fn cells_of(counts: Vec<(i64, i64)>) -> Counts {
    counts
        .into_iter()
        .filter_map(|(stored, n)| Some((datalib_h3::from_stored(stored)?, n)))
        .collect()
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
    let (parsed, key) = super::with_people(s, &q, parsed)
        .await
        .map_err(|unread| match unread {
            Unread::Refused(why) => refuse(why),
            Unread::Failed(why) => failed(why),
        })?;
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
