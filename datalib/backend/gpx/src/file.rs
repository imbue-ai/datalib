//! A GPX file read into what Datalib uses of it: its tracks and routes with
//! their points, its waypoints, and the key that names each.
//! Pure: no I/O.

use anyhow::{bail, Context, Result};
use datalib_etl::blob_cas::blake3_hex;
use datalib_etl::xml::{attr_value, text_of};
use datalib_time::{parse_strict, IsoOffsetTimestamp};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

/// Somewhere, and when, if the file says.
#[derive(Debug, Clone, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    pub at: Option<IsoOffsetTimestamp>,
}

impl Fix {
    /// The time to the second in UTC, and the place no finer than telling
    /// points apart needs: the finer it is, the more of them another
    /// program's rounding moves. INGEST.md §"What names a file".
    pub fn normalized(&self) -> String {
        let (lat, lon) = (self.lat, self.lon);
        let at = self.at.as_ref().map(|at| {
            let secs = at.to_unix_millis().div_euclid(1000);
            let at = IsoOffsetTimestamp::from_unix_millis(secs * 1000);
            at.expect("a time that parsed").to_rfc3339_secs()
        });
        match at {
            Some(at) => format!("{:.3},{:.3},{at}", rounded(lat, 3), rounded(lon, 3)),
            None => format!("{:.4},{:.4},undated", rounded(lat, 4), rounded(lon, 4)),
        }
    }

    /// Its latitude and longitude to five decimals, which is as well as a
    /// recorder knows them.
    pub fn to_a_metre(&self) -> (f64, f64) {
        (rounded(self.lat, 5), rounded(self.lon, 5))
    }
}

fn rounded(degrees: f64, decimals: i32) -> f64 {
    let unit = 10f64.powi(decimals);
    // Adding zero turns a rounded -0 into 0.
    (degrees * unit).round() / unit + 0.0
}

#[derive(Debug, Clone, PartialEq)]
pub struct Waypoint {
    pub fix: Fix,
    pub elevation: Option<String>,
    pub name: Option<String>,
    pub comment: Option<String>,
    pub description: Option<String>,
    pub kind: Option<String>,
}

/// A `<trk>`, or a `<rte>`, whose points are its one segment.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Line {
    pub name: Option<String>,
    pub comment: Option<String>,
    pub description: Option<String>,
    /// What was being done: `hiking`.
    pub kind: Option<String>,
    /// Each unbroken stretch of points; one may have none.
    pub segments: Vec<Vec<Fix>>,
}

impl Line {
    pub fn points(&self) -> impl Iterator<Item = &Fix> {
        self.segments.iter().flatten()
    }
}

/// The first and last of `points`: by time where any has one, so that the
/// order a program writes its tracks in does not matter.
pub fn ends<'a>(points: impl IntoIterator<Item = &'a Fix>) -> Option<(&'a Fix, &'a Fix)> {
    let points: Vec<&Fix> = points.into_iter().collect();
    let dated = || points.iter().filter(|f| f.at.is_some());
    let ms = |f: &&&Fix| f.at.as_ref().map(|at| at.to_unix_millis());
    let first = dated().min_by_key(ms).or(points.first())?;
    let last = dated().max_by_key(ms).or(points.last())?;
    Some((first, last))
}

/// What names a run of points, wherever it is written; `None` where there
/// is no point. Its first point does, so that more recorded after it change
/// nothing. Without times that set the points apart, two plans that leave
/// from one place would then be one, so every point does.
pub fn key<'a>(points: impl IntoIterator<Item = &'a Fix>) -> Option<String> {
    let points: Vec<&Fix> = points.into_iter().collect();
    let (first, last) = ends(points.iter().copied())?;
    if points.len() == 1 || first.at != last.at {
        return Some(first.normalized());
    }
    let place = |f: &&Fix| format!("{:.3},{:.3}", rounded(f.lat, 3), rounded(f.lon, 3));
    let places: Vec<String> = points.iter().map(place).collect();
    let all = blake3_hex(places.join(" ").as_bytes());
    Some(format!("{} points {all}", points.len()))
}

/// The time in a [`key`], in unix milliseconds: that of the point that
/// names it, to the second. `None` where a time is no part of the name.
pub fn time_in(key: &str) -> Option<i64> {
    let (_, at) = key.rsplit_once(',')?;
    Some(parse_strict(at).ok()?.to_unix_millis())
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Gpx {
    /// What the file calls itself, else its first named track or route.
    pub name: Option<String>,
    pub creator: Option<String>,
    pub tracks: Vec<Line>,
    /// Where someone planned to go.
    pub routes: Vec<Line>,
    pub waypoints: Vec<Waypoint>,
    /// Points with no place on the globe, which are left out.
    pub unplaced: usize,
    /// Points kept with a time that does not read as one.
    pub misdated: usize,
}

impl Gpx {
    pub fn track_points(&self) -> impl Iterator<Item = &Fix> {
        self.tracks.iter().flat_map(Line::points)
    }

    pub fn route_points(&self) -> impl Iterator<Item = &Fix> {
        self.routes.iter().flat_map(Line::points)
    }

    /// The points that name the file: of the tracks, else of the routes,
    /// else of the waypoints.
    fn naming(&self) -> Vec<&Fix> {
        let of_waypoints = || self.waypoints.iter().map(|w| &w.fix).collect();
        [self.track_points().collect(), self.route_points().collect()]
            .into_iter()
            .find(|points: &Vec<&Fix>| !points.is_empty())
            .unwrap_or_else(of_waypoints)
    }

    pub fn ends(&self) -> Option<(&Fix, &Fix)> {
        ends(self.naming())
    }

    /// What names the recording, whatever its file is called; `None` where
    /// it holds no point.
    pub fn key(&self) -> Option<String> {
        key(self.naming())
    }
}

/// Which list a point is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum In {
    Track,
    Route,
    Waypoints,
}

/// The point being read, before its place is known to be one.
struct Reading {
    list: In,
    /// How many elements hold its children.
    depth: usize,
    lat: Option<f64>,
    lon: Option<f64>,
    time: Option<String>,
    elevation: Option<String>,
    name: Option<String>,
    comment: Option<String>,
    description: Option<String>,
    kind: Option<String>,
}

pub fn parse(bytes: &[u8]) -> Result<Gpx> {
    let text = std::str::from_utf8(bytes).context("it is not UTF-8 text")?;
    let mut reader = Reader::from_str(text.trim_start_matches('\u{feff}'));
    reader.config_mut().expand_empty_elements = true;
    let mut gpx = Gpx::default();
    let mut open: Vec<String> = Vec::new();
    let mut said = String::new();
    let mut point: Option<Reading> = None;
    let mut is_gpx = false;
    loop {
        let event = reader
            .read_event()
            .with_context(|| format!("read its XML at byte {}", reader.error_position()))?;
        match &event {
            Event::Eof => break,
            Event::Start(e) => {
                let tag: &str = e.local_name().into_inner();
                if open.is_empty() {
                    if tag != "gpx" {
                        bail!("it is not GPX: its first element is <{tag}>");
                    }
                    is_gpx = true;
                    gpx.creator = attribute(e, "creator")?.and_then(filled);
                }
                let list = match (tag, open.last().map(String::as_str)) {
                    ("trkpt", Some("trkseg")) => Some(In::Track),
                    ("rtept", Some("rte")) => Some(In::Route),
                    ("wpt", Some("gpx")) => Some(In::Waypoints),
                    _ => None,
                };
                match tag {
                    "trk" => gpx.tracks.push(Line::default()),
                    "rte" => gpx.routes.push(Line::default()),
                    "trkseg" => last(&mut gpx.tracks).segments.push(Vec::new()),
                    _ => {}
                }
                open.push(tag.to_string());
                if let Some(list) = list {
                    point = Some(Reading {
                        list,
                        depth: open.len(),
                        lat: degrees(e, "lat", 90.0)?,
                        lon: degrees(e, "lon", 180.0)?,
                        time: None,
                        elevation: None,
                        name: None,
                        comment: None,
                        description: None,
                        kind: None,
                    });
                }
                said.clear();
            }
            Event::End(_) => {
                let tag = open.pop().context("an element ends that never began")?;
                let mut value = || filled(std::mem::take(&mut said));
                match &mut point {
                    Some(p) if open.len() == p.depth => match tag.as_str() {
                        "time" => p.time = value(),
                        "ele" => p.elevation = value(),
                        "name" => p.name = value(),
                        "cmt" => p.comment = value(),
                        "desc" => p.description = value(),
                        "type" => p.kind = value(),
                        _ => {}
                    },
                    Some(p) if open.len() < p.depth => {
                        let read = point.take().expect("just matched");
                        gpx.take(read);
                    }
                    Some(_) => {}
                    None => {
                        let said_of = match open.last().map(String::as_str) {
                            Some("metadata" | "gpx") if tag == "name" => Some(&mut gpx.name),
                            Some("trk") => last(&mut gpx.tracks).says(&tag),
                            Some("rte") => last(&mut gpx.routes).says(&tag),
                            _ => None,
                        };
                        if let Some(said_of) = said_of {
                            *said_of = said_of.take().or_else(value);
                        }
                    }
                }
                said.clear();
            }
            other => said.extend(text_of(other, false)),
        }
    }
    if let Some(unclosed) = open.last() {
        bail!("it ends partway, inside <{unclosed}>");
    }
    if !is_gpx {
        bail!("it is empty");
    }
    let named = gpx.tracks.iter().chain(&gpx.routes);
    gpx.name = gpx
        .name
        .or_else(|| named.filter_map(|l| l.name.clone()).next());
    Ok(gpx)
}

/// The one being read, or a new one where its element is missing.
fn last<T: Default>(of: &mut Vec<T>) -> &mut T {
    if of.is_empty() {
        of.push(T::default());
    }
    of.last_mut().expect("just filled")
}

impl Line {
    /// Where the text of its child `tag` goes.
    fn says(&mut self, tag: &str) -> Option<&mut Option<String>> {
        match tag {
            "name" => Some(&mut self.name),
            "cmt" => Some(&mut self.comment),
            "desc" => Some(&mut self.description),
            "type" => Some(&mut self.kind),
            _ => None,
        }
    }
}

impl Gpx {
    fn take(&mut self, p: Reading) {
        let (Some(lat), Some(lon)) = (p.lat, p.lon) else {
            self.unplaced += 1;
            return;
        };
        // GPX times are UTC, said or not.
        let at = p.time.map(|t| datalib_time::parse_with_assumed_utc(&t));
        self.misdated += usize::from(matches!(at, Some(Err(_))));
        let fix = Fix {
            lat,
            lon,
            at: at.and_then(Result::ok),
        };
        match p.list {
            In::Track => last(&mut last(&mut self.tracks).segments).push(fix),
            In::Route => last(&mut last(&mut self.routes).segments).push(fix),
            In::Waypoints => self.waypoints.push(Waypoint {
                fix,
                elevation: p.elevation,
                name: p.name,
                comment: p.comment,
                description: p.description,
                kind: p.kind,
            }),
        }
    }
}

fn filled(said: String) -> Option<String> {
    let said = said.trim();
    (!said.is_empty()).then(|| said.to_string())
}

fn attribute(e: &BytesStart<'_>, name: &str) -> Result<Option<String>> {
    let Some(attr) = e.try_get_attribute(name)? else {
        return Ok(None);
    };
    Ok(Some(attr_value(&attr)?.into_owned()))
}

/// A latitude or longitude no further from zero than `most`.
fn degrees(e: &BytesStart<'_>, name: &str, most: f64) -> Result<Option<f64>> {
    let said = attribute(e, name)?;
    let value = said.and_then(|v| v.trim().parse::<f64>().ok());
    Ok(value.filter(|v| v.abs() <= most))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(inside: &str) -> Result<Gpx> {
        parse(format!("<gpx creator='Tricorder'>{inside}</gpx>").as_bytes())
    }

    fn point(tag: &str, lat: f64, time: &str) -> String {
        format!("<{tag} lat='{lat}' lon='-122.4'><time>{time}</time></{tag}>")
    }

    fn track(points: &[String]) -> String {
        format!("<trk><trkseg>{}</trkseg></trk>", points.concat())
    }

    #[test]
    fn a_point_is_itself_at_any_precision_and_on_any_clock() {
        let key = |lat: &str, time: &str| {
            let point = format!("<wpt lat='{lat}' lon='-0.0000001'><time>{time}</time></wpt>");
            read(&point).unwrap().waypoints[0].fix.normalized()
        };
        let written = key("37.8000200", "2364-04-13T08:00:00.000Z");
        assert_eq!(written, "37.800,0.000,2364-04-13T08:00:00+00:00");
        assert_eq!(key("37.80002", "2364-04-13T09:00:00+01:00"), written);
        assert_eq!(key("37.80041", "2364-04-13T08:00:00"), written);
        assert_ne!(key("37.80100", "2364-04-13T08:00:00Z"), written);
        assert_ne!(key("37.80002", "2364-04-13T08:00:01Z"), written);
        assert_ne!(key("37.80002", "stardate"), written);
    }

    /// Some programs write the newest track first.
    #[test]
    fn a_file_is_named_by_where_and_when_it_starts_not_by_its_order() {
        let day = |d: u8, lat: f64| point("trkpt", lat, &format!("2364-04-{d:02}T08:00:00Z"));
        let (a, b, c) = (day(13, 1.0), day(14, 2.0), day(15, 3.0));
        let forward = read(
            &[
                track(&[a.clone(), b.clone()]),
                track(std::slice::from_ref(&c)),
            ]
            .concat(),
        );
        let backward = read(&[track(&[c]), track(&[a.clone(), b.clone()])].concat());
        let key = forward.unwrap().key().unwrap();
        assert_eq!(key, "1.000,-122.400,2364-04-13T08:00:00+00:00");
        let began = parse_strict("2364-04-13T08:00:00Z").unwrap();
        assert_eq!(time_in(&key), Some(began.to_unix_millis()));
        assert_eq!(backward.unwrap().key().unwrap(), key);
        // Neither a waypoint, a name nor any later point is in it.
        let edited = [point("wpt", 9.0, "2399-01-01T00:00:00Z"), track(&[a, b])].concat();
        assert_eq!(read(&edited).unwrap().key().unwrap(), key);
    }

    #[test]
    fn a_file_with_no_track_is_named_by_its_route_then_its_waypoints() {
        let route = "<rte><rtept lat='1' lon='2'/><rtept lat='3' lon='4'/></rte>";
        let waypoint = "<wpt lat='5' lon='6'/>";
        let key = |points: &str| read(points).unwrap().key().unwrap();
        assert_eq!(key(&[waypoint, route].concat()), key(route));
        assert!(key(route).starts_with("2 points "), "{}", key(route));
        assert_eq!(key(waypoint), "5.0000,6.0000,undated");
        assert_eq!(time_in(&key(waypoint)), None);
        assert_eq!(time_in(&key(route)), None);
        assert_eq!(read("").unwrap().key(), None);
    }

    /// Points that share one time were stamped when the file was made, which
    /// says as little of them as no time.
    #[test]
    fn two_plans_between_the_same_places_are_two() {
        let plan = |middle: &str, at: &str| {
            let stop = |lat: &str| format!("<rtept lat='{lat}' lon='2'>{at}</rtept>");
            read(&format!(
                "<rte>{}{}{}</rte>",
                stop("1"),
                stop(middle),
                stop("3")
            ))
            .unwrap()
            .key()
            .unwrap()
        };
        for at in ["", "<time>1970-01-01T00:00:00Z</time>"] {
            assert_ne!(plan("2", at), plan("2.5", at));
            assert_eq!(time_in(&plan("2", at)), None);
            assert_eq!(plan("2", at), plan("2.00001", at));
        }
    }

    #[test]
    fn what_a_waypoint_says_is_its_own_not_its_extensions() {
        let gpx = read(
            "<metadata><name>Away team</name></metadata>\
             <wpt lat='1' lon='2'><ele>13.9</ele><name>Beam-up <![CDATA[point]]></name>\
             <desc>Riker &amp; Worf</desc><extensions><x:name xmlns:x='x'>no</x:name>\
             <time>1999-01-01T00:00:00Z</time></extensions></wpt>\
             <trk><name>Presidio</name></trk>",
        )
        .unwrap();
        let w = &gpx.waypoints[0];
        assert_eq!(w.name.as_deref(), Some("Beam-up point"));
        assert_eq!(w.description.as_deref(), Some("Riker & Worf"));
        assert_eq!(w.elevation.as_deref(), Some("13.9"));
        assert_eq!(w.fix.at, None);
        assert_eq!(gpx.name.as_deref(), Some("Away team"));
        assert_eq!(gpx.creator.as_deref(), Some("Tricorder"));
    }

    #[test]
    fn a_track_has_its_own_words_and_segments() {
        let gpx = read(
            "<trk><name>Ridge</name><cmt>windy</cmt><desc>Up &amp; over</desc>\
             <type>hiking</type><extensions><name>no</name></extensions>\
             <trkseg><trkpt lat='1' lon='2'><name>nor this</name></trkpt></trkseg><trkseg/>\
             <trkseg><trkpt lat='3' lon='4'/><trkpt lat='5' lon='6'/></trkseg></trk>\
             <trk/><rte><name>Way home</name><rtept lat='7' lon='8'/></rte>",
        )
        .unwrap();
        let sizes = |line: &Line| line.segments.iter().map(Vec::len).collect::<Vec<_>>();
        let [ridge, unnamed] = &gpx.tracks[..] else {
            panic!("{:?}", gpx.tracks)
        };
        assert_eq!(sizes(ridge), [1, 0, 2]);
        let said = [&ridge.name, &ridge.comment, &ridge.description, &ridge.kind];
        let said = said.map(|s| s.as_deref().unwrap());
        assert_eq!(said, ["Ridge", "windy", "Up & over", "hiking"]);
        assert_eq!(*unnamed, Line::default());
        assert_eq!(gpx.routes[0].name.as_deref(), Some("Way home"));
        assert_eq!(sizes(&gpx.routes[0]), [1]);
        assert_eq!(gpx.name.as_deref(), Some("Ridge"));
    }

    #[test]
    fn a_point_with_no_place_is_counted_and_one_with_no_time_is_kept() {
        let points = [
            "<trkpt lat='91' lon='0'/>".to_string(),
            "<trkpt lon='0'/>".to_string(),
            "<trkpt lat='NaN' lon='0'/>".to_string(),
            point("trkpt", 1.0, "yesterday"),
        ];
        let gpx = read(&track(&points)).unwrap();
        let kept = gpx.track_points().count();
        assert_eq!((kept, gpx.unplaced, gpx.misdated), (1, 3, 1));
    }

    /// A recorder that lost power leaves half a file, which names itself by
    /// a last point that is not the recording's.
    #[test]
    fn a_file_that_is_not_whole_gpx_says_why() {
        let why = |bytes: &[u8]| format!("{:#}", parse(bytes).unwrap_err());
        let cut = "<gpx><trk><trkseg><trkpt lat='1' lon='2'></trkpt>";
        assert!(why(cut.as_bytes()).contains("inside <trkseg>"));
        assert!(why(b"<kml></kml>").contains("<kml>"));
        assert!(why(b"").contains("empty"));
        assert!(why(b"<gpx><trk></gpx>").contains("XML"));
        assert!(why(&[0xff, 0xfe]).contains("UTF-8"));
        assert!(parse("\u{feff}<gpx/>".as_bytes()).is_ok());
    }
}
