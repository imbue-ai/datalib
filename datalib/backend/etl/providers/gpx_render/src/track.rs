//! Where a recording went and when: its points gathered by H3 cell and
//! stretch of time.

use std::collections::BTreeMap;

use datalib_etl_gpx::gpx::Fix;
use datalib_h3::Resolution;
use datalib_schema::track_cells::{TrackCell, UNDATED};

/// How finely points are gathered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grain {
    pub resolution: Resolution,
    pub bucket_ms: i64,
}

/// The cells of several files of one recording. What two copies both hold
/// is counted once.
#[derive(Default)]
pub struct Cells(BTreeMap<(i64, i64), TrackCell>);

impl Cells {
    pub fn add<'a>(&mut self, points: impl IntoIterator<Item = &'a Fix>, grain: Grain) {
        for (key, new) in gather(points, grain) {
            let had = self.0.entry(key).or_insert(new);
            had.first_ms = had.first_ms.min(new.first_ms);
            had.last_ms = had.last_ms.max(new.last_ms);
            had.point_count = had.point_count.max(new.point_count);
        }
    }

    pub fn into_rows(self) -> Vec<TrackCell> {
        self.0.into_values().collect()
    }
}

fn gather<'a>(
    points: impl IntoIterator<Item = &'a Fix>,
    grain: Grain,
) -> BTreeMap<(i64, i64), TrackCell> {
    let mut cells: BTreeMap<(i64, i64), TrackCell> = BTreeMap::new();
    for point in points {
        let cell = datalib_h3::locate(point.lat, point.lon)
            .and_then(|finest| datalib_h3::ancestor(finest, grain.resolution))
            .map(datalib_h3::stored);
        let cell = cell.expect("a point read from a file is on the globe");
        let at = point.at.as_ref().map(|at| at.to_unix_millis());
        let bucket_ms = match at {
            Some(ms) => ms.div_euclid(grain.bucket_ms) * grain.bucket_ms,
            None => UNDATED,
        };
        let held = cells.entry((cell, bucket_ms)).or_insert(TrackCell {
            cell,
            bucket_ms,
            first_ms: at,
            last_ms: at,
            point_count: 0,
        });
        held.first_ms = held.first_ms.min(at);
        held.last_ms = held.last_ms.max(at);
        held.point_count += 1;
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOURLY: Grain = Grain {
        resolution: Resolution::Nine,
        bucket_ms: 3_600_000,
    };

    fn fix(lat: f64, at: Option<&str>) -> Fix {
        Fix {
            lat,
            lon: -122.4,
            at: at.map(|at| datalib_time::parse_strict(at).unwrap()),
        }
    }

    fn cells(points: &[Fix], grain: Grain) -> Vec<TrackCell> {
        let mut cells = Cells::default();
        cells.add(points, grain);
        cells.into_rows()
    }

    #[test]
    fn points_in_one_cell_in_one_hour_are_one_row() {
        let made = cells(
            &[
                fix(37.80000, Some("2364-04-13T08:59:59Z")),
                fix(37.80001, Some("2364-04-13T08:10:00Z")),
                fix(37.80000, Some("2364-04-13T09:00:00Z")),
                fix(37.90000, Some("2364-04-13T08:10:00Z")),
                fix(37.80000, None),
            ],
            HOURLY,
        );
        let mut counts: Vec<i64> = made.iter().map(|c| c.point_count).collect();
        counts.sort();
        assert_eq!(counts, [1, 1, 1, 2]);
        let both = made.iter().find(|c| c.point_count == 2).unwrap();
        // First by its time, not by its place in the file.
        assert_eq!(both.last_ms.unwrap() - both.first_ms.unwrap(), 2_999_000);
        assert_eq!(both.bucket_ms % HOURLY.bucket_ms, 0);
        let undated = made.iter().find(|c| c.first_ms.is_none()).unwrap();
        assert_eq!((undated.bucket_ms, undated.last_ms), (UNDATED, None));
    }

    #[test]
    fn a_coarser_grain_makes_fewer_rows_each_the_parent_of_the_finer() {
        let minutes = 0..60;
        let points: Vec<Fix> = minutes
            .map(|m| {
                fix(
                    37.8 + f64::from(m) * 1e-3,
                    Some(&format!("2364-04-13T08:{m:02}:00Z")),
                )
            })
            .collect();
        let fine = cells(&points, HOURLY);
        let coarse = Grain {
            resolution: Resolution::Seven,
            ..HOURLY
        };
        let coarser = cells(&points, coarse);
        assert!(
            coarser.len() < fine.len(),
            "{} {}",
            coarser.len(),
            fine.len()
        );
        for row in &fine {
            let cell = datalib_h3::from_stored(row.cell).unwrap();
            let parent = datalib_h3::ancestor(cell, Resolution::Seven).unwrap();
            assert!(coarser.iter().any(|c| c.cell == datalib_h3::stored(parent)));
        }
        let quarters = Grain {
            bucket_ms: 900_000,
            ..HOURLY
        };
        assert!(cells(&points, quarters).len() >= fine.len());
    }

    /// Both hold the whole recording but for what was cut from one.
    #[test]
    fn an_edited_copy_adds_only_what_the_other_lacks() {
        let at = |m: u32| fix(37.8, Some(&format!("2364-04-13T08:{m:02}:00Z")));
        let (a, b) = ([at(1), at(2), at(3)], [at(1), at(3), at(4)]);
        let mut both = Cells::default();
        both.add(&a, HOURLY);
        both.add(&b, HOURLY);
        let rows = both.into_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].point_count, 3);
        assert_eq!(rows[0].last_ms, at(4).at.map(|at| at.to_unix_millis()));
    }
}
