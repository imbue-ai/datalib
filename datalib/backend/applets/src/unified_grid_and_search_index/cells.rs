//! `GET /cells?q=…&west=…&south=…&east=…&north=…`: how many rows a search
//! holds in each H3 cell over a box of the map, at the resolution that
//! cuts the box into a few hundred cells, for the places map card.
//! `datalib/backend/h3/README.md` has why a row's coarse cell is its
//! stored cell with some bits changed.

use axum::extract::{Query, State};
use axum::response::Json;
use datalib_h3::{LatLngBox, Resolution};
use datalib_unified_grid_and_search_index::query::parse_query;
use serde::{Deserialize, Serialize};

use super::{ranked, vectors_stamp, Index};

/// About how many cells the box is cut into: the finest resolution
/// whose average cell leaves no more than this many in the box.
const MOST_CELLS: f64 = 400.0;

/// The cells that bound which rows are read are this many resolutions
/// coarser than the cells counted: a handful of them cover the box.
const COVER_COARSER_BY: u8 = 2;

/// How far past the box each answer reaches, as a share of the box's
/// width and height on each side, so a pan within it needs no new answer.
const MARGIN: f64 = 0.5;

/// How many of free text's ranked rows are placed: the best matches,
/// as the embedding map lights up, not every mention.
const FREE_TEXT_HITS: usize = 2000;

#[derive(Debug, Deserialize)]
pub struct CellsParams {
    pub q: Option<String>,
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
    /// Resolutions finer (positive) or coarser than the one the box
    /// picks.
    pub detail: Option<i8>,
}

#[derive(Debug, Default, Serialize)]
pub struct CellsResponse {
    pub resolution: u8,
    /// The box the cells were read over: the box asked for and its
    /// margin, or the whole globe.
    pub covered: [f64; 4],
    /// The areas of a box, in km², that pick this same resolution: a box
    /// inside `covered` with an area in this span gets this answer again.
    pub holds_km2: [f64; 2],
    pub cells: Vec<CellOut>,
    /// Rows counted, over every cell answered.
    pub total: i64,
    /// True when free text placed only its best matches.
    pub ranked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct CellOut {
    /// As H3 writes it, which `place:` reads.
    pub cell: String,
    pub count: i64,
    pub lat: f64,
    pub lng: f64,
    /// The cell's corners, `[lat, lng]`.
    pub boundary: Vec<[f64; 2]>,
}

/// The resolution to count at: what the box picks, moved by `detail`.
pub fn resolution(area: &LatLngBox, detail: i8) -> Resolution {
    let picked = u8::from(datalib_h3::resolution_for(area.area_km2(), MOST_CELLS)) as i16;
    let r = (picked + i16::from(detail)).clamp(0, 15) as u8;
    Resolution::try_from(r).expect("clamped to H3's resolutions")
}

/// The span of box areas that pick `picked` before any `detail`:
/// [`datalib_h3::resolution_for`] takes the finest resolution with no
/// more than [`MOST_CELLS`] in the box.
fn holds_km2(picked: Resolution) -> [f64; 2] {
    let finer = Resolution::try_from(u8::from(picked) + 1).ok();
    let lo = finer.map_or(0.0, |f| f.area_km2() * MOST_CELLS);
    let hi = if picked == Resolution::Zero {
        f64::MAX
    } else {
        picked.area_km2() * MOST_CELLS
    };
    [lo, hi]
}

/// `area` with [`MARGIN`] on each side, or `None` when that reaches
/// halfway round the globe, where reading every located row is as quick.
fn with_margin(area: &LatLngBox) -> Option<LatLngBox> {
    let dx = (area.east - area.west) * MARGIN;
    let dy = (area.north - area.south) * MARGIN;
    let wide = LatLngBox {
        west: area.west - dx,
        south: (area.south - dy).max(-90.0),
        east: area.east + dx,
        north: (area.north + dy).min(90.0),
    };
    (wide.east - wide.west < 180.0).then_some(wide)
}

pub async fn handler(State(s): State<Index>, Query(p): Query<CellsParams>) -> Json<CellsResponse> {
    let area = LatLngBox {
        west: p.west,
        south: p.south.max(-90.0),
        east: p.east,
        north: p.north.min(90.0),
    };
    let picked = resolution(&area, 0);
    let res = resolution(&area, p.detail.unwrap_or(0));
    let wide = with_margin(&area);
    let cover = u8::from(res)
        .checked_sub(COVER_COARSER_BY)
        .and_then(|c| Resolution::try_from(c).ok())
        .zip(wide)
        .and_then(|(c, wide)| datalib_h3::cover(&wide, c));
    let ranges = cover.as_deref().map(datalib_h3::merged_ranges);
    let covered = match (&cover, wide) {
        (Some(_), Some(w)) => [w.west, w.south, w.east, w.north],
        _ => [-540.0, -90.0, 540.0, 90.0],
    };
    let mut out = CellsResponse {
        resolution: u8::from(res),
        covered,
        holds_km2: holds_km2(picked),
        ..Default::default()
    };
    let q = p.q.unwrap_or_default();
    let parsed = parse_query(&q);
    if let Some(why) = parsed.refusal() {
        out.errors.push(why);
        return Json(out);
    }
    let (parsed, q) = match super::with_people(&s.root, &q, parsed).await {
        Ok(read) => read,
        Err(why) => {
            out.errors.push(why);
            return Json(out);
        }
    };
    let among = if parsed.free_text.is_empty() {
        None
    } else {
        out.ranked = true;
        let head = match s.repo.head().await {
            Ok(head) => head,
            Err(e) => {
                out.errors.push(format!("read the index: {e}"));
                return Json(out);
            }
        };
        match ranked(&s, &q, &parsed, head, vectors_stamp(&s, &parsed)).await {
            Ok(r) => Some(
                r.list
                    .iter()
                    .take(FREE_TEXT_HITS)
                    .map(|e| e.uuid.clone())
                    .collect::<Vec<_>>(),
            ),
            Err(e) => {
                out.errors.push(format!("free-text search failed: {e}"));
                return Json(out);
            }
        }
    };
    let counts = s
        .repo
        .cell_counts(&parsed, res, ranges.as_deref(), among.as_deref())
        .await;
    match counts {
        Ok(counts) => {
            out.total = counts.iter().map(|(_, n)| n).sum();
            out.cells = counts
                .into_iter()
                .filter_map(|(cell, count)| cell_out(cell, count))
                .collect();
        }
        Err(e) => out.errors.push(format!("count rows by cell: {e}")),
    }
    Json(out)
}

fn cell_out(stored: i64, count: i64) -> Option<CellOut> {
    let cell = datalib_h3::from_stored(stored)?;
    let center = datalib_h3::LatLng::from(cell);
    Some(CellOut {
        cell: cell.to_string(),
        count,
        lat: center.lat(),
        lng: center.lng(),
        boundary: cell.boundary().iter().map(|c| [c.lat(), c.lng()]).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The card fetches again only when a box's area leaves `holds_km2`,
    /// so every area inside it must pick the resolution it was made for.
    #[test]
    fn an_area_inside_holds_km2_picks_the_same_resolution() {
        for picked in 0..=15u8 {
            let picked = Resolution::try_from(picked).unwrap();
            let [lo, hi] = holds_km2(picked);
            let hi = hi.min(5.1e8);
            for area in [lo * 1.0001 + 1e-9, (lo + hi) / 2.0, hi * 0.9999] {
                assert_eq!(
                    datalib_h3::resolution_for(area, MOST_CELLS),
                    picked,
                    "{area} km² in {picked:?}'s span [{lo}, {hi}]"
                );
            }
        }
    }

    #[test]
    fn a_margin_is_half_the_box_each_side_until_it_reaches_halfway_round() {
        let paris = LatLngBox {
            west: 2.2,
            south: 48.8,
            east: 2.5,
            north: 48.9,
        };
        let wide = with_margin(&paris).unwrap();
        assert!((wide.west - 2.05).abs() < 1e-9 && (wide.east - 2.65).abs() < 1e-9);
        assert!((wide.south - 48.75).abs() < 1e-9 && (wide.north - 48.95).abs() < 1e-9);
        let pole = LatLngBox {
            west: 0.0,
            south: 80.0,
            east: 10.0,
            north: 89.0,
        };
        assert_eq!(with_margin(&pole).unwrap().north, 90.0);
        let half = LatLngBox {
            west: -45.0,
            south: -10.0,
            east: 45.0,
            north: 10.0,
        };
        assert!(with_margin(&half).is_none());
    }
}
