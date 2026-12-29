//! H3 cells drawn into web map tiles: where to count a z/x/y tile's cells,
//! the resolution a zoom level draws at, and the cells with their counts as a
//! Mapbox Vector Tile (README.md).

use std::collections::{BTreeSet, HashMap};
use std::f64::consts::PI;
use std::ops::RangeInclusive;

use datalib_h3::{CellIndex, LatLng, LatLngBox, Resolution};
use prost::Message;
use vector_tile_proto::vector_tile::tile::{Feature, GeomType, Layer, Value};
use vector_tile_proto::vector_tile::Tile;

/// The finest zoom a tile is answered at; past it the map scales the last.
pub const MAX_ZOOM: u8 = 24;

/// Web Mercator stops short of the poles here, where the map is square.
pub const MAX_LAT: f64 = 85.051_128_779_806_59;

/// Tile coordinates run 0..EXTENT across a tile, as the format's default.
pub const EXTENT: u32 = 4096;

/// The layers holding the outline of each cell with nodes in it and of each
/// that tracks went through, and the one holding the point a cell's number is
/// drawn at.
pub const CELLS_LAYER: &str = "cells";
pub const TRACKS_LAYER: &str = "tracks";
pub const LABELS_LAYER: &str = "labels";

/// A map shows a tile 512 pixels across at its own zoom.
const TILE_PX: f64 = 512.0;
const EQUATOR_KM: f64 = 40_075.016_686;
/// About the area, in screen pixels, of the cells a tile is covered with
/// to find what to count: some 300 on a 1200×800 map at the equator, few
/// enough that covering a tile is quick.
const COVER_PX2: f64 = 3000.0;
/// How many resolutions finer than the cover a zoom draws: each is a
/// seventh of the area, so cells about 430 pixels in area at the equator,
/// some 20 across.
const DRAWN_FINER: i16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileId {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileId {
    pub fn new(z: u8, x: u32, y: u32) -> Option<Self> {
        let n = 1u32.checked_shl(u32::from(z))?;
        (z <= MAX_ZOOM && x < n && y < n).then_some(Self { z, x, y })
    }

    fn n(self) -> f64 {
        f64::from(1u32 << self.z)
    }

    /// The tile at zoom `z` holding a point.
    pub fn containing(lat: f64, lng: f64, z: u8) -> Option<Self> {
        let world = Self::new(0, 0, 0)?;
        let e = f64::from(EXTENT);
        let (wx, wy) = world.project(lat, lng);
        let n = f64::from(1u32.checked_shl(u32::from(z))?);
        let at = |w: f64| ((w / e * n).floor() as u32).min(n as u32 - 1);
        Self::new(z, at(wx), at(wy))
    }

    /// The tile's corners in degrees; Mercator tiles are boxes of latitude
    /// and longitude.
    pub fn bounds(self) -> LatLngBox {
        let n = self.n();
        let lat = |y: f64| (PI * (1.0 - 2.0 * y / n)).sinh().atan().to_degrees();
        LatLngBox {
            west: f64::from(self.x) / n * 360.0 - 180.0,
            south: lat(f64::from(self.y) + 1.0),
            east: f64::from(self.x + 1) / n * 360.0 - 180.0,
            north: lat(f64::from(self.y)),
        }
    }

    /// Where a point falls in the tile, in `0..EXTENT` when inside it; a
    /// longitude is taken as given, so the caller picks the copy of the
    /// world it means.
    fn project(self, lat: f64, lng: f64) -> (f64, f64) {
        let lat = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
        let wx = (lng + 180.0) / 360.0;
        let wy = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / PI) / 2.0;
        let e = f64::from(EXTENT);
        (
            (wx * self.n() - f64::from(self.x)) * e,
            (wy * self.n() - f64::from(self.y)) * e,
        )
    }

    fn center_lng(self) -> f64 {
        (f64::from(self.x) + 0.5) / self.n() * 360.0 - 180.0
    }
}

/// The resolution whose average cell is nearest [`COVER_PX2`] on screen at
/// zoom `z`.
fn cover_resolution(z: u8) -> Resolution {
    let km_per_px = EQUATOR_KM / (TILE_PX * 2f64.powi(i32::from(z)));
    let want = (COVER_PX2 * km_per_px * km_per_px).ln();
    (0..=15u8)
        .filter_map(|r| Resolution::try_from(r).ok())
        .min_by(|a, b| {
            let off = |r: &Resolution| (r.area_km2().ln() - want).abs();
            off(a).total_cmp(&off(b))
        })
        .unwrap_or(Resolution::Zero)
}

/// The resolution tiles at zoom `z` are drawn at: [`DRAWN_FINER`] finer
/// than the cover, moved `detail` resolutions finer (or coarser). A tile's
/// resolution depends on its zoom alone, so the cells on both sides of a
/// tile's edge are the same cells.
pub fn resolution_for_zoom(z: u8, detail: i8) -> Resolution {
    let r = i16::from(u8::from(cover_resolution(z))) + DRAWN_FINER + i16::from(detail);
    Resolution::try_from(r.clamp(0, 15) as u8).expect("clamped to H3's resolutions")
}

/// The ranges of stored cells (`datalib_h3::finest_range`) that
/// [`cells_touching`] covers.
pub fn ranges_touching(tile: TileId, resolution: Resolution) -> Option<Vec<RangeInclusive<i64>>> {
    Some(datalib_h3::merged_ranges(&cells_touching(
        tile, resolution,
    )?))
}

/// Cells that hold every cell at `resolution` whose outline reaches into the
/// tile, and some just outside it; `None` when the tile holds too many to
/// list. The tile is covered at the coarser of `resolution` and
/// [`cover_resolution`], so a fine resolution costs no more to cover than the
/// zoom's own.
pub fn cells_touching(tile: TileId, resolution: Resolution) -> Option<Vec<CellIndex>> {
    let b = tile.bounds();
    let top_row = tile.y == 0;
    let bottom_row = tile.y + 1 == 1 << tile.z;
    let reach = LatLngBox {
        north: if top_row { 90.0 } else { b.north },
        south: if bottom_row { -90.0 } else { b.south },
        ..b
    };
    let covered_at = resolution.min(cover_resolution(tile.z));
    datalib_h3::cover(&reach, covered_at)
}

/// The tile as a Mapbox Vector Tile: [`CELLS_LAYER`] and [`TRACKS_LAYER`]
/// hold the outlines of the cells in `nodes` and in `tracks`, and
/// [`LABELS_LAYER`] a point at each centre that falls inside this tile, with
/// the cell's [`numbers`], so a cell across a tile edge is labelled once. All
/// carry `cell` (as H3 writes it) and `count`.
pub fn encode(tile: TileId, nodes: &[(CellIndex, i64)], tracks: &[(CellIndex, i64)]) -> Vec<u8> {
    let mut labels = LayerBuilder::new(LABELS_LAYER);
    let e = f64::from(EXTENT);
    for (cell, count) in numbers(nodes, tracks) {
        let center = LatLng::from(cell);
        let shift = nearest_copy(center.lng(), tile.center_lng());
        let (x, y) = tile.project(center.lat(), center.lng() + shift);
        if (0.0..e).contains(&x) && (0.0..e).contains(&y) {
            labels.push(cell, count, GeomType::Point, point(x, y));
        }
    }
    Tile {
        layers: vec![
            outlines(tile, CELLS_LAYER, nodes),
            outlines(tile, TRACKS_LAYER, tracks),
            labels.layer,
        ],
    }
    .encode_to_vec()
}

fn outlines(tile: TileId, name: &str, counts: &[(CellIndex, i64)]) -> Layer {
    let mut cells = LayerBuilder::new(name);
    for &(cell, count) in counts {
        let center_lng = LatLng::from(cell).lng();
        let shift = nearest_copy(center_lng, tile.center_lng());
        if let Some(geometry) = polygon(tile, cell, center_lng, shift) {
            cells.push(cell, count, GeomType::Polygon, geometry);
        }
    }
    cells.layer
}

/// The number written in each cell: the nodes in it and the tracks that went
/// through it, which is what a search of that cell finds. Tracks may be held
/// in cells coarser than the nodes' are: each cell inside one of those then
/// has its tracks too, and the coarser one is numbered only when it holds no
/// numbered cell, so no number is drawn over another.
pub fn numbers(nodes: &[(CellIndex, i64)], tracks: &[(CellIndex, i64)]) -> Vec<(CellIndex, i64)> {
    let nodes: HashMap<CellIndex, i64> = nodes.iter().copied().collect();
    let tracks: HashMap<CellIndex, i64> = tracks.iter().copied().collect();
    let held: BTreeSet<Resolution> = tracks.keys().map(|cell| cell.resolution()).collect();
    let counted: BTreeSet<CellIndex> = nodes.keys().chain(tracks.keys()).copied().collect();
    let around = |cell: CellIndex| held.iter().filter_map(move |r| cell.parent(*r));
    let holds_another: BTreeSet<CellIndex> = counted
        .iter()
        .flat_map(|&cell| around(cell).filter(move |parent| *parent != cell))
        .collect();
    counted
        .difference(&holds_another)
        .map(|&cell| {
            let through: i64 = around(cell).filter_map(|c| tracks.get(&c)).sum();
            (cell, nodes.get(&cell).unwrap_or(&0) + through)
        })
        .collect()
}

/// Each feature of one layer of an encoded tile, as `(cell, count)`;
/// `None` when the bytes are not a tile or the layer is missing.
pub fn read_layer(bytes: &[u8], name: &str) -> Option<Vec<(String, i64)>> {
    let tile = Tile::decode(bytes).ok()?;
    let layer = tile.layers.into_iter().find(|l| l.name == name)?;
    let value = |i: u32| layer.values.get(i as usize);
    layer
        .features
        .iter()
        .map(|f| {
            let cell = value(*f.tags.get(1)?)?.string_value.clone()?;
            let count = value(*f.tags.get(3)?)?.int_value?;
            Some((cell, count))
        })
        .collect()
}

/// The multiple of 360° to add to `lng` to bring it nearest `to`.
fn nearest_copy(lng: f64, to: f64) -> f64 {
    ((to - lng) / 360.0).round() * 360.0
}

/// The cell's outline in tile coordinates as MVT commands: a ring, its
/// corners taken on the same side of the antimeridian as its centre, wound
/// as the format wants an outer ring. `None` when it rounds to nothing.
fn polygon(tile: TileId, cell: CellIndex, center_lng: f64, shift: f64) -> Option<Vec<u32>> {
    let mut ring: Vec<(i32, i32)> = Vec::new();
    for corner in cell.boundary().iter() {
        let lng = corner.lng() + nearest_copy(corner.lng(), center_lng) + shift;
        let (x, y) = tile.project(corner.lat(), lng);
        let p = (x.round() as i32, y.round() as i32);
        if ring.last() != Some(&p) {
            ring.push(p);
        }
    }
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    let twice_area: i64 = (0..ring.len())
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            i64::from(a.0) * i64::from(b.1) - i64::from(b.0) * i64::from(a.1)
        })
        .sum();
    if ring.len() < 3 || twice_area == 0 {
        return None;
    }
    if twice_area < 0 {
        ring.reverse();
    }
    let mut cmds = vec![command(MOVE_TO, 1)];
    let mut at = (0, 0);
    for (i, &p) in ring.iter().enumerate() {
        if i == 1 {
            cmds.push(command(LINE_TO, ring.len() as u32 - 1));
        }
        cmds.push(zigzag(p.0 - at.0));
        cmds.push(zigzag(p.1 - at.1));
        at = p;
    }
    cmds.push(command(CLOSE_PATH, 1));
    Some(cmds)
}

fn point(x: f64, y: f64) -> Vec<u32> {
    vec![
        command(MOVE_TO, 1),
        zigzag(x.floor() as i32),
        zigzag(y.floor() as i32),
    ]
}

const MOVE_TO: u32 = 1;
const LINE_TO: u32 = 2;
const CLOSE_PATH: u32 = 7;

fn command(id: u32, count: u32) -> u32 {
    (id & 7) | (count << 3)
}

fn zigzag(n: i32) -> u32 {
    ((n << 1) ^ (n >> 31)) as u32
}

struct LayerBuilder {
    layer: Layer,
    counts: HashMap<i64, u32>,
}

impl LayerBuilder {
    fn new(name: &str) -> Self {
        Self {
            layer: Layer {
                version: 2,
                name: name.to_string(),
                keys: vec!["cell".to_string(), "count".to_string()],
                extent: Some(EXTENT),
                ..Layer::default()
            },
            counts: HashMap::new(),
        }
    }

    fn push(&mut self, cell: CellIndex, count: i64, kind: GeomType, geometry: Vec<u32>) {
        let cell_value = self.value(Value {
            string_value: Some(cell.to_string()),
            ..Value::default()
        });
        let count_value = match self.counts.get(&count) {
            Some(&i) => i,
            None => {
                let i = self.value(Value {
                    int_value: Some(count),
                    ..Value::default()
                });
                self.counts.insert(count, i);
                i
            }
        };
        self.layer.features.push(Feature {
            tags: vec![0, cell_value, 1, count_value],
            r#type: Some(kind as i32),
            geometry,
            ..Feature::default()
        });
    }

    fn value(&mut self, v: Value) -> u32 {
        self.layer.values.push(v);
        self.layer.values.len() as u32 - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> Tile {
        Tile::decode(bytes).unwrap()
    }

    fn layer<'a>(t: &'a Tile, name: &str) -> &'a Layer {
        t.layers.iter().find(|l| l.name == name).unwrap()
    }

    fn cells_in(l: &Layer) -> Vec<String> {
        l.features
            .iter()
            .map(|f| l.values[f.tags[1] as usize].string_value.clone().unwrap())
            .collect()
    }

    fn cell_at(lat: f64, lng: f64, r: Resolution) -> CellIndex {
        LatLng::new(lat, lng).unwrap().to_cell(r)
    }

    #[test]
    fn a_tile_is_a_box_of_latitude_and_longitude() {
        let world = TileId::new(0, 0, 0).unwrap().bounds();
        assert_eq!((world.west, world.east), (-180.0, 180.0));
        assert!((world.north - MAX_LAT).abs() < 1e-9 && (world.south + MAX_LAT).abs() < 1e-9);
        let ne = TileId::new(1, 1, 0).unwrap().bounds();
        assert_eq!((ne.west, ne.east), (0.0, 180.0));
        assert!(ne.south.abs() < 1e-9);
        assert!(TileId::new(1, 2, 0).is_none());
        assert!(TileId::new(MAX_ZOOM + 1, 0, 0).is_none());
    }

    #[test]
    fn the_resolution_grows_with_the_zoom_from_the_coarsest_to_the_finest() {
        assert_eq!(resolution_for_zoom(0, -2), Resolution::Zero);
        assert_eq!(resolution_for_zoom(0, 0), Resolution::One);
        assert_eq!(resolution_for_zoom(MAX_ZOOM, 0), Resolution::Fifteen);
        let mut last = Resolution::One;
        for z in 0..=MAX_ZOOM {
            let r = resolution_for_zoom(z, 0);
            assert!(r >= last, "zoom {z}");
            assert!(
                u8::from(r) <= u8::from(last) + 1,
                "zoom {z} skipped a resolution"
            );
            last = r;
        }
        assert_eq!(
            resolution_for_zoom(10, 2),
            Resolution::try_from(u8::from(resolution_for_zoom(10, 0)) + 2).unwrap()
        );
    }

    /// Every cell a point in the tile or on its edge falls in is inside the
    /// ranges counted, at every detail the map offers, so no cell that
    /// reaches into the tile goes undrawn or is counted in part.
    #[test]
    fn the_ranges_touching_a_tile_hold_every_cell_inside_it() {
        for (tile, detail) in [
            TileId::new(11, 327, 791).unwrap(),
            TileId::new(4, 0, 5).unwrap(),
            TileId::new(4, 15, 0).unwrap(),
            TileId::new(0, 0, 0).unwrap(),
        ]
        .into_iter()
        .flat_map(|t| (-3..=3).map(move |d| (t, d)))
        {
            let r = resolution_for_zoom(tile.z, detail);
            let ranges = ranges_touching(tile, r).unwrap();
            let b = tile.bounds();
            for i in 0..=20 {
                for j in 0..=20 {
                    let lat = b.south + (b.north - b.south) * f64::from(i) / 20.0;
                    let lng = b.west + (b.east - b.west) * f64::from(j) / 20.0;
                    let lng = if lng >= 180.0 { lng - 360.0 } else { lng };
                    let c = cell_at(lat, lng, r);
                    let held = datalib_h3::finest_range(c);
                    assert!(
                        ranges
                            .iter()
                            .any(|r| r.start() <= held.start() && held.end() <= r.end()),
                        "{tile:?} at detail {detail} misses {c} at {lat},{lng}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_cell_is_outlined_in_every_tile_it_touches_and_labelled_in_one() {
        let z = 12;
        let r = resolution_for_zoom(z, 0);
        let tile = TileId::new(z, 655, 1583).unwrap();
        let b = tile.bounds();
        let at_edge = cell_at((b.north + b.south) / 2.0, b.east, r);
        let other = TileId::new(z, 656, 1583).unwrap();
        let mut labelled = 0;
        for t in [tile, other] {
            let decoded = decode(&encode(t, &[(at_edge, 7)], &[]));
            assert_eq!(
                cells_in(layer(&decoded, CELLS_LAYER)),
                [at_edge.to_string()],
                "{t:?}"
            );
            labelled += layer(&decoded, LABELS_LAYER).features.len();
        }
        assert_eq!(labelled, 1);
    }

    #[test]
    fn a_cells_number_is_its_nodes_and_the_tracks_through_it() {
        let r = Resolution::Nine;
        let [here, there, elsewhere] =
            [(47.0, 6.0), (47.1, 6.1), (48.0, 7.0)].map(|(lat, lng)| cell_at(lat, lng, r));
        let numbered = numbers(&[(here, 5), (there, 2)], &[(there, 3), (elsewhere, 1)]);
        let expected = BTreeSet::from([(here, 5), (there, 5), (elsewhere, 1)]);
        assert_eq!(BTreeSet::from_iter(numbered), expected);
    }

    /// Zoomed in, nodes are counted in cells finer than a track is held in.
    #[test]
    fn a_track_held_coarser_counts_in_each_finer_cell_and_alone_where_there_is_none() {
        let fine = cell_at(47.0, 6.0, Resolution::Eleven);
        let around = fine.parent(Resolution::Nine).unwrap();
        let empty = cell_at(48.0, 7.0, Resolution::Nine);
        let numbered = numbers(&[(fine, 2)], &[(around, 3), (empty, 1)]);
        assert_eq!(
            BTreeSet::from_iter(numbered),
            BTreeSet::from([(fine, 5), (empty, 1)])
        );
    }

    /// The format wants an outer ring wound so its area, by the shoelace
    /// formula with y down, is positive; a ring the other way is a hole.
    #[test]
    fn an_outline_is_one_closed_outer_ring_inside_its_tile() {
        let tile = TileId::new(9, 81, 197).unwrap();
        let b = tile.bounds();
        let r = resolution_for_zoom(tile.z, 0);
        let cell = cell_at((b.north + b.south) / 2.0, (b.east + b.west) / 2.0, r);
        let decoded = decode(&encode(tile, &[(cell, 3)], &[]));
        let f = &layer(&decoded, CELLS_LAYER).features[0];
        let g = &f.geometry;
        assert_eq!(g[0], command(MOVE_TO, 1));
        assert_eq!(g[3] & 7, LINE_TO);
        let n = (g[3] >> 3) as usize;
        assert_eq!(g.len(), 4 + 2 * n + 1);
        assert_eq!(*g.last().unwrap(), command(CLOSE_PATH, 1));
        let unzig = |v: u32| ((v >> 1) as i32) ^ -((v & 1) as i32);
        let mut at = (0i64, 0i64);
        let mut ring = Vec::new();
        for k in 0..=n {
            let i = if k == 0 { 1 } else { 4 + 2 * (k - 1) };
            at = (
                at.0 + i64::from(unzig(g[i])),
                at.1 + i64::from(unzig(g[i + 1])),
            );
            ring.push(at);
        }
        let area: i64 = (0..ring.len())
            .map(|i| {
                let (a, c) = (ring[i], ring[(i + 1) % ring.len()]);
                a.0 * c.1 - c.0 * a.1
            })
            .sum();
        assert!(area > 0);
        for (x, y) in ring {
            assert!((0..i64::from(EXTENT)).contains(&x) && (0..i64::from(EXTENT)).contains(&y));
        }
    }

    /// A cell across the antimeridian is drawn whole beside the tile it
    /// touches, not stretched round the world.
    #[test]
    fn a_cell_across_the_antimeridian_stays_whole() {
        let r = Resolution::Three;
        let cell = cell_at(0.0, 179.9, r);
        assert!(
            cell.boundary().iter().any(|c| c.lng() < 0.0),
            "the test cell crosses"
        );
        for tile in [
            TileId::new(4, 15, 7).unwrap(),
            TileId::new(4, 0, 7).unwrap(),
        ] {
            let decoded = decode(&encode(tile, &[(cell, 1)], &[]));
            let f = &layer(&decoded, CELLS_LAYER).features[0];
            let unzig = |v: u32| ((v >> 1) as i32) ^ -((v & 1) as i32);
            let width: i32 = f.geometry[4..f.geometry.len() - 1]
                .chunks(2)
                .map(|p| unzig(p[0]).abs())
                .max()
                .unwrap();
            assert!(width < EXTENT as i32, "{tile:?}: a side {width} long");
        }
    }

    #[test]
    fn zigzag_and_commands_match_the_specification() {
        assert_eq!([zigzag(0), zigzag(-1), zigzag(1), zigzag(-2)], [0, 1, 2, 3]);
        assert_eq!(command(MOVE_TO, 1), 9);
        assert_eq!(command(LINE_TO, 3), 26);
        assert_eq!(command(CLOSE_PATH, 1), 15);
    }
}
