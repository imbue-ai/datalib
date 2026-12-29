//! What the files of one recording hold between them, once each. They are
//! an app's exports of it, a person's edits, a part of it: most of what is
//! in one is in the others.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use crate::{ids, key, Fix, Gpx, Line, Waypoint};

/// `copies` with the one that has the most points first: another may be an
/// earlier export of it, or a part.
pub fn fullest_first<'a, C>(mut copies: Vec<(&'a C, &'a Gpx)>) -> Vec<(&'a C, &'a Gpx)> {
    let points = |gpx: &Gpx| gpx.track_points().chain(gpx.route_points()).count();
    copies.sort_by_key(|(_, gpx)| Reverse(points(gpx)));
    copies
}

/// What names a thing among those of its file: its points, and which it is
/// of those with the same.
pub type Own = (String, usize);

/// What a recording holds, in the order a page lists it. A `C` is what the
/// caller knows of the file each thing was read from.
pub struct Holds<'a, C> {
    pub waypoints: Vec<Placed<'a, C>>,
    /// Routes, then tracks.
    pub lines: Vec<Drawn<'a, C>>,
}

/// A waypoint, and a file that has it.
pub struct Placed<'a, C> {
    pub waypoint: &'a Waypoint,
    pub copy: &'a C,
    pub own: Own,
}

/// A track or a route, and the fullest file that has it.
pub struct Drawn<'a, C> {
    /// [`ids::ROUTE`] or [`ids::TRACK`].
    pub is: &'static str,
    pub line: &'a Line,
    pub copy: &'a C,
    pub own: Own,
    /// It as each file has it, which may have points the others lack.
    pub copies: Vec<&'a Line>,
    /// A track's; none for a route.
    pub segments: Vec<Segment<'a, C>>,
}

pub struct Segment<'a, C> {
    pub points: &'a [Fix],
    pub copy: &'a C,
    pub own: Own,
}

impl<'a, C> Holds<'a, C> {
    /// Of files already in the order [`fullest_first`] puts them.
    pub fn of(copies: &[(&'a C, &'a Gpx)]) -> Self {
        let mut holds = Holds {
            waypoints: Vec::new(),
            lines: Vec::new(),
        };
        let mut waypoints = BTreeMap::new();
        let mut lines = BTreeMap::new();
        let mut segments = BTreeMap::new();
        for &(copy, gpx) in copies {
            let mut here = Counted::default();
            for waypoint in &gpx.waypoints {
                let own = here.next(ids::WAYPOINT, waypoint.fix.normalized());
                waypoints.entry(own.clone()).or_insert_with(|| {
                    holds.waypoints.push(Placed {
                        waypoint,
                        copy,
                        own,
                    })
                });
            }
            let routes = gpx.routes.iter().map(|line| (ids::ROUTE, line));
            let tracks = gpx.tracks.iter().map(|line| (ids::TRACK, line));
            for (is, line) in routes.chain(tracks) {
                let own = here.next(is, key_of(line.points()));
                let at = *lines.entry((is, own.clone())).or_insert_with(|| {
                    holds.lines.push(Drawn {
                        is,
                        line,
                        copy,
                        own,
                        copies: Vec::new(),
                        segments: Vec::new(),
                    });
                    holds.lines.len() - 1
                });
                let drawn = &mut holds.lines[at];
                drawn.copies.push(line);
                if is == ids::ROUTE {
                    continue;
                }
                for points in line.segments.iter().filter(|points| !points.is_empty()) {
                    let own = here.next(ids::SEGMENT, key_of(points));
                    segments.entry(own.clone()).or_insert_with(|| {
                        drawn.segments.push(Segment { points, copy, own });
                    });
                }
            }
        }
        holds
    }

    /// What each of `lines` is called, in a recording called `title`.
    pub fn called(&self, title: &str) -> Vec<String> {
        let alone = self.lines.len() == 1;
        let mut nth: BTreeMap<&str, usize> = BTreeMap::new();
        let called = self.lines.iter().map(|line| {
            let nth = nth.entry(line.is).or_default();
            *nth += 1;
            match (&line.line.name, alone) {
                (Some(name), _) => name.clone(),
                (None, true) => title.to_string(),
                (None, false) => format!("{title}, {} {nth}", line.is),
            }
        });
        called.collect()
    }
}

/// How many things of each sort and key one file has had so far.
#[derive(Default)]
struct Counted(BTreeMap<(&'static str, String), usize>);

impl Counted {
    fn next(&mut self, is: &'static str, key: String) -> Own {
        let had = self.0.entry((is, key.clone())).or_default();
        *had += 1;
        (key, *had - 1)
    }
}

fn key_of<'a>(points: impl IntoIterator<Item = &'a Fix>) -> String {
    key(points).unwrap_or_else(|| "no points".to_string())
}
