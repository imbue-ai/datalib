//! Where a thing is, as H3 cells, over `h3o`, which does all the geometry.
//! A location is kept as its finest cell, and a cell at any resolution is
//! one run of finest cells, so "inside this cell" is a `BETWEEN` on an
//! indexed integer column. README.md has the facts this rests on; each is
//! a test in `h3_facts`.

use std::ops::RangeInclusive;

pub use h3o::{CellIndex, LatLng, Resolution};

/// The resolution every location is kept at: hexagons of about a square
/// metre.
pub const FINEST: Resolution = Resolution::Fifteen;

/// The finest cell holding a point, or `None` for a point off the globe.
/// `h3o` wraps any finite pair around the sphere, so a latitude of 91 is a
/// bad record, not a place.
pub fn locate(latitude: f64, longitude: f64) -> Option<CellIndex> {
    let on_the_globe = (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude);
    if !on_the_globe {
        return None;
    }
    Some(h3o::LatLng::new(latitude, longitude).ok()?.to_cell(FINEST))
}

/// A cell as a column stores it. H3 never sets the top bit, so the cast
/// keeps the order.
pub fn stored(cell: CellIndex) -> i64 {
    u64::from(cell) as i64
}

pub fn from_stored(value: i64) -> Option<CellIndex> {
    CellIndex::try_from(u64::try_from(value).ok()?).ok()
}

/// The stored finest cells inside `cell`: every one of them, and nothing
/// else that is a finest cell.
pub fn finest_range(cell: CellIndex) -> RangeInclusive<i64> {
    range_at(cell, FINEST)
}

/// The same at any `resolution`: the cells in `cell`, or for one coarser
/// than it, the cell it is in.
pub fn range_at(cell: CellIndex, resolution: Resolution) -> RangeInclusive<i64> {
    if let Some(over) = cell.parent(resolution) {
        return stored(over)..=stored(over);
    }
    let last = cell.children_count(resolution) - 1;
    let first = cell.child_at(0, resolution);
    let first = first.expect("a cell has a first child");
    let last = cell.child_at(last, resolution).expect("and a last one");
    stored(first)..=stored(last)
}

/// Every cell of one resolution: a stored cell starts with it.
pub fn all_stored_at(resolution: Resolution) -> RangeInclusive<i64> {
    const IS_A_CELL: i64 = 1 << 59;
    let first = IS_A_CELL | (i64::from(u8::from(resolution)) << RESOLUTION_SHIFT);
    first..=(first | ((1 << RESOLUTION_SHIFT) - 1))
}

/// The cell holding `cell` at `resolution`, by H3's parent links. A coarse
/// cell is always found this way, never by locating the point again at
/// that resolution: the two disagree near a cell's edge, and only this one
/// agrees with [`finest_range`].
pub fn ancestor(cell: CellIndex, resolution: Resolution) -> Option<CellIndex> {
    cell.parent(resolution)
}

/// The bits that turn a stored finest cell into its ancestor at one
/// resolution, `(stored & keep) | set`, so SQL can group rows by any
/// coarser cell without storing it (README §"A coarser cell by bits").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentBits {
    pub keep: i64,
    pub set: i64,
}

/// Where H3 keeps a cell's resolution, and how wide each digit below
/// the base cell is.
const RESOLUTION_SHIFT: u32 = 52;
const DIGIT_BITS: u32 = 3;

pub fn parent_bits(resolution: Resolution) -> ParentBits {
    let r = u8::from(resolution) as u32;
    let unused_digits: u64 = (1u64 << (DIGIT_BITS * (15 - r))) - 1;
    let resolution_field: u64 = 0xF << RESOLUTION_SHIFT;
    ParentBits {
        keep: !(resolution_field | unused_digits) as i64,
        set: ((u64::from(r) << RESOLUTION_SHIFT) | unused_digits) as i64,
    }
}

/// A box of latitude and longitude, in degrees, west to east.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLngBox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

const EARTH_RADIUS_KM: f64 = 6_371.007_180_918_475;

impl LatLngBox {
    pub fn area_km2(&self) -> f64 {
        let width = (self.east - self.west).clamp(0.0, 360.0).to_radians();
        let band = self.north.clamp(-90.0, 90.0).to_radians().sin()
            - self.south.clamp(-90.0, 90.0).to_radians().sin();
        EARTH_RADIUS_KM * EARTH_RADIUS_KM * width * band.max(0.0)
    }
}

/// The finest resolution at which `area` holds no more than `most`
/// cells of average size.
pub fn resolution_for(area_km2: f64, most: f64) -> Resolution {
    let mut best = Resolution::Zero;
    for r in Resolution::range(Resolution::Zero, FINEST) {
        if area_km2 / r.area_km2() <= most {
            best = r;
        }
    }
    best
}

/// The cells at `resolution` that the box touches, and the ring around
/// them: found by locating a lattice of points spaced at half a cell's
/// edge, so no cell the box covers is missed, then widened by one ring
/// so every finer cell in view whose parent lies just outside is held
/// too. `None` when that lattice would be more points than is quick.
pub fn cover(area: &LatLngBox, resolution: Resolution) -> Option<Vec<CellIndex>> {
    const MOST_POINTS: f64 = 20_000.0;
    let edge_km = (resolution.area_km2() * 2.0 / (3.0 * 3f64.sqrt())).sqrt();
    let step_lat = edge_km / 2.0 / 111.2;
    // A degree of longitude is longest where the box is nearest the
    // equator, so the lattice is spaced for there.
    let nearest_equator = if area.south <= 0.0 && area.north >= 0.0 {
        0.0
    } else {
        area.south.abs().min(area.north.abs())
    };
    let step_lng = step_lat / nearest_equator.to_radians().cos();
    let rows = ((area.north - area.south) / step_lat).ceil() + 1.0;
    let cols = ((area.east - area.west) / step_lng).ceil() + 1.0;
    if rows * cols > MOST_POINTS {
        return None;
    }
    let mut cells = std::collections::BTreeSet::new();
    for i in 0..rows as usize {
        let lat = (area.south + i as f64 * step_lat)
            .min(area.north)
            .clamp(-90.0, 90.0);
        for j in 0..cols as usize {
            let lng = (area.west + j as f64 * step_lng).min(area.east);
            let lng = (lng + 180.0).rem_euclid(360.0) - 180.0;
            if let Ok(point) = h3o::LatLng::new(lat, lng) {
                cells.insert(point.to_cell(resolution));
            }
        }
    }
    let ringed: std::collections::BTreeSet<CellIndex> = cells
        .iter()
        .flat_map(|c| c.grid_disk::<Vec<_>>(1))
        .collect();
    Some(ringed.into_iter().collect())
}

/// How finely a `bbox:` is covered: cells small enough that about this
/// many fit in it, so what the cover holds beyond the box is a thin rim.
const BOX_CELLS: f64 = 150.0;

/// A box as `bbox:` reads it, `west,south,east,north` in degrees, as
/// GeoJSON orders it. A west east of its east crosses the antimeridian.
pub fn parse_box(text: &str) -> Option<LatLngBox> {
    let n: Vec<f64> = text
        .split(',')
        .map(|v| v.trim().parse::<f64>().ok().filter(|f| f.is_finite()))
        .collect::<Option<_>>()?;
    let [west, south, east, north] = n[..] else {
        return None;
    };
    let lat_ok = |v: f64| (-90.0..=90.0).contains(&v);
    let lng_ok = |v: f64| (-180.0..=180.0).contains(&v);
    if !(lat_ok(south) && lat_ok(north) && lng_ok(west) && lng_ok(east) && south <= north) {
        return None;
    }
    let east = if east < west { east + 360.0 } else { east };
    Some(LatLngBox {
        west,
        south,
        east,
        north,
    })
}

/// The stored finest cells in the cells that cover `area`: every row in
/// the box, and some just outside it.
pub fn box_ranges(area: &LatLngBox) -> Vec<RangeInclusive<i64>> {
    merged_ranges(&box_cells(area))
}

/// The cells that cover `area`.
pub fn box_cells(area: &LatLngBox) -> Vec<CellIndex> {
    let mut r = resolution_for(area.area_km2(), BOX_CELLS);
    loop {
        if let Some(cells) = cover(area, r) {
            return cells;
        }
        r = Resolution::try_from(u8::from(r) - 1).expect("resolution 0 covers in few points");
    }
}

/// A circle on the globe, as `near:` reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Circle {
    pub centre: LatLng,
    pub radius_km: f64,
}

/// A circle as `near:` reads it: `lat,lng,radius` in degrees, or
/// `cell,radius` around the cell's centre, the radius in `m` or `km`.
/// Latitude comes first, as a map app copies a point.
pub fn parse_circle(text: &str) -> Option<Circle> {
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    let (centre, radius) = match parts[..] {
        [lat, lng, radius] => {
            let (lat, lng) = (number(lat)?, number(lng)?);
            let on_the_globe = (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng);
            (on_the_globe.then(|| LatLng::new(lat, lng).ok())??, radius)
        }
        [cell, radius] => (LatLng::from(parse(cell)?), radius),
        _ => return None,
    };
    let radius = radius.to_ascii_lowercase();
    let radius_km = match radius.strip_suffix("km") {
        Some(km) => number(km)?,
        None => number(radius.strip_suffix('m')?)? / 1000.0,
    };
    (radius_km > 0.0).then_some(Circle { centre, radius_km })
}

fn number(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|f| f.is_finite())
}

/// How finely a `near:` is covered: cells small enough that about this
/// many fit in the circle, so the rim [`circle_ranges`] adds is about a
/// tenth of the radius. That is a thousand-odd ranges, each one index
/// seek of a few microseconds.
const CIRCLE_CELLS: f64 = 2000.0;

/// How far from a cell's centre a point whose finest cell descends from
/// it can lie, in average edges at its resolution: the point lies on the
/// map in the cell or a neighbour (README, fact 4), whose centre is
/// `√3` edges away and whose corners one edge further, with room for
/// cells larger than the average.
const DESCENDANTS_REACH: f64 = 3.5;

/// The stored finest cells in the cells that cover `circle`: every row
/// within its radius, and some in a rim just outside it.
pub fn circle_ranges(circle: &Circle) -> Vec<RangeInclusive<i64>> {
    merged_ranges(&circle_cells(circle))
}

/// The cells that cover `circle`.
pub fn circle_cells(circle: &Circle) -> Vec<CellIndex> {
    let area = std::f64::consts::PI * circle.radius_km * circle.radius_km;
    let r = resolution_for(area, CIRCLE_CELLS);
    let edge = r.edge_length_km();
    let reach = circle.radius_km + DESCENDANTS_REACH * edge;
    // Ring k's nearest centres are 1.5·k edges out, and an edge may be
    // shorter than the average.
    let rings = (reach / (1.2 * edge)).ceil() as u32 + 1;
    circle
        .centre
        .to_cell(r)
        .grid_disk::<Vec<_>>(rings)
        .into_iter()
        .filter(|c| LatLng::from(*c).distance_km(circle.centre) <= reach)
        .collect()
}

/// The stored finest cells inside any of `cells`, as few ranges as
/// there are runs of them: siblings' ranges meet end to end.
pub fn merged_ranges(cells: &[CellIndex]) -> Vec<RangeInclusive<i64>> {
    merged_ranges_at(cells, FINEST)
}

/// The same over an index that keeps its cells at `resolution`: every row
/// of a point in `cells`, and those of the rest of each cell they are in.
pub fn merged_ranges_at(cells: &[CellIndex], resolution: Resolution) -> Vec<RangeInclusive<i64>> {
    let ranges = cells.iter().map(|c| range_at(*c, resolution));
    let mut ranges: Vec<RangeInclusive<i64>> = ranges.collect();
    ranges.sort_by_key(|r| *r.start());
    let mut merged: Vec<RangeInclusive<i64>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match merged.last_mut() {
            Some(last) if *r.start() <= last.end().saturating_add(1) => {
                *last = *last.start()..=(*last.end()).max(*r.end());
            }
            _ => merged.push(r),
        }
    }
    merged
}

/// A cell written as H3 writes it, 15 lowercase hex digits; `None` for
/// anything else.
pub fn parse(text: &str) -> Option<CellIndex> {
    let hex = text.len() == 15 && text.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| text.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_off_the_globe_has_no_cell() {
        assert_eq!(locate(91.0, 0.0), None);
        assert_eq!(locate(0.0, 181.0), None);
        assert_eq!(locate(f64::NAN, 0.0), None);
        assert!(locate(37.8199, -122.4783).is_some());
    }

    /// An index of coarser cells holds a point by the cell it is in there,
    /// so what covers a place names that cell whether it is finer or not.
    #[test]
    fn a_cover_names_the_cell_of_every_point_in_it_at_any_resolution() {
        let circle = parse_circle("37.8199,-122.4783,2km").unwrap();
        let cells = circle_cells(&circle);
        for r in Resolution::range(Resolution::Zero, FINEST) {
            let ranges = merged_ranges_at(&cells, r);
            let all = all_stored_at(r);
            assert!(ranges
                .iter()
                .all(|x| all.contains(x.start()) && all.contains(x.end())));
            for i in 0..100 {
                let turn = f64::from(i) * 0.7;
                let out = 0.0179 * f64::from(i) / 100.0;
                let (lat, lng) = (37.8199 + out * turn.sin(), -122.4783 + out * turn.cos());
                let held = stored(ancestor(locate(lat, lng).unwrap(), r).unwrap());
                assert!(ranges.iter().any(|x| x.contains(&held)), "{i} at {r}");
            }
        }
        let one = |r| range_at(ancestor(cells[0], Resolution::Five).unwrap(), r);
        assert_eq!(one(Resolution::Three).count(), 1);
        assert!(one(Resolution::Seven).count() > 1);
    }

    #[test]
    fn a_stored_cell_reads_back() {
        let cell = locate(37.8199, -122.4783).unwrap();
        assert_eq!(from_stored(stored(cell)), Some(cell));
        assert_eq!(from_stored(-1), None);
        assert_eq!(from_stored(0), None);
    }

    #[test]
    fn a_resolution_fits_the_count_asked_for() {
        let city = LatLngBox {
            west: -122.52,
            south: 37.70,
            east: -122.35,
            north: 37.83,
        };
        let r = resolution_for(city.area_km2(), 400.0);
        let n = city.area_km2() / r.area_km2();
        assert!(n <= 400.0 && n * 7.0 > 400.0, "{r}: {n} cells");
    }

    /// Every point in the box lands in a cell the cover holds.
    #[test]
    fn a_cover_holds_every_point_in_the_box() {
        let area = LatLngBox {
            west: 2.2,
            south: 48.8,
            east: 2.45,
            north: 48.92,
        };
        let r = Resolution::Seven;
        let cells = cover(&area, r).unwrap();
        let ranges = merged_ranges(&cells);
        assert!(ranges.len() <= cells.len());
        for i in 0..50 {
            for j in 0..50 {
                let lat = area.south + (area.north - area.south) * i as f64 / 49.0;
                let lng = area.west + (area.east - area.west) * j as f64 / 49.0;
                let at = stored(locate(lat, lng).unwrap());
                assert!(ranges.iter().any(|r| r.contains(&at)), "{lat},{lng}");
            }
        }
        let world = LatLngBox {
            west: -180.0,
            south: -85.0,
            east: 180.0,
            north: 85.0,
        };
        assert_eq!(cover(&world, Resolution::Nine), None);
        assert!(cover(&world, Resolution::Zero).is_some());
    }

    /// `bbox:` reads GeoJSON's order, and its ranges hold every point in
    /// the box, across the antimeridian too.
    #[test]
    fn a_box_holds_every_point_inside_it() {
        assert_eq!(parse_box("1,2,3"), None);
        assert_eq!(parse_box("2.2,48.92,2.45,48.8"), None);
        assert_eq!(parse_box("Paris"), None);
        for text in [
            "2.2,48.8,2.45,48.92",
            "179.5,-17.0,-179.5,-16.0",
            "-180,-90,180,90",
        ] {
            let area = parse_box(text).unwrap();
            let ranges = box_ranges(&area);
            for i in 0..30 {
                for j in 0..30 {
                    let lat = area.south + (area.north - area.south) * i as f64 / 29.0;
                    let lng = area.west + (area.east - area.west) * j as f64 / 29.0;
                    let lng = (lng + 180.0).rem_euclid(360.0) - 180.0;
                    let at = stored(locate(lat, lng).unwrap());
                    assert!(
                        ranges.iter().any(|r| r.contains(&at)),
                        "{text}: {lat},{lng}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_a_cell_parses_as_one() {
        let cell = locate(37.8199, -122.4783).unwrap();
        assert_eq!(parse(&cell.to_string()), Some(cell));
        assert_eq!(parse("cafe"), None);
        assert_eq!(parse("Golden Gate"), None);
        assert_eq!(parse("fffffffffffffff"), None);
    }

    /// The point `km` from `from` on a bearing, on a sphere of H3's radius.
    fn travel(from: LatLng, bearing: f64, km: f64) -> LatLng {
        let d = km / EARTH_RADIUS_KM;
        let (lat, lng) = (from.lat_radians(), from.lng_radians());
        let lat2 = (lat.sin() * d.cos() + lat.cos() * d.sin() * bearing.cos()).asin();
        let lng2 =
            lng + (bearing.sin() * d.sin() * lat.cos()).atan2(d.cos() - lat.sin() * lat2.sin());
        LatLng::from_radians(
            lat2,
            (lng2 + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI,
        )
        .unwrap()
    }

    /// Every point within the radius is in a range, wherever the circle
    /// is: on a pentagon, across the antimeridian, over a pole, and from
    /// a metre across to half the globe.
    #[test]
    fn a_circle_holds_every_point_within_it() {
        let pentagon = LatLng::from(Resolution::Seven.pentagons().next().unwrap());
        let centres = [
            LatLng::new(48.8566, 2.3522).unwrap(),
            LatLng::new(-16.5, 179.99).unwrap(),
            LatLng::new(89.9, 10.0).unwrap(),
            LatLng::new(-0.0001, -0.0001).unwrap(),
            pentagon,
        ];
        for centre in centres {
            for radius_km in [0.001, 0.05, 2.0, 37.0, 800.0, 9000.0] {
                let ranges = circle_ranges(&Circle { centre, radius_km });
                for i in 0..36 {
                    for step in 0..=10 {
                        let bearing = (i as f64 * 10.0).to_radians();
                        let p = travel(centre, bearing, radius_km * step as f64 / 10.0);
                        let at = stored(p.to_cell(FINEST));
                        assert!(
                            ranges.iter().any(|r| r.contains(&at)),
                            "{centre} {radius_km} km: {p}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_circle_is_a_point_or_a_cell_and_a_radius() {
        let at = |text: &str| parse_circle(text).map(|c| (c.centre, c.radius_km));
        let paris = LatLng::new(48.8566, 2.3522).unwrap();
        assert_eq!(at("48.8566,2.3522,2km"), Some((paris, 2.0)));
        assert_eq!(at("48.8566, 2.3522, 500M"), Some((paris, 0.5)));
        let cell = locate(48.8566, 2.3522).unwrap();
        let centre = LatLng::from(cell);
        assert_eq!(at(&format!("{cell},1.5km")), Some((centre, 1.5)));
        for refused in [
            "48.8566,2.3522",
            "48.8566,2.3522,2",
            "48.8566,2.3522,0km",
            "48.8566,2.3522,-1km",
            "91,2.3522,2km",
            "48.8566,181,2km",
            "Paris,2km",
            "48.8566,2.3522,2mi",
            &cell.to_string(),
        ] {
            assert_eq!(parse_circle(refused), None, "{refused}");
        }
    }
}
