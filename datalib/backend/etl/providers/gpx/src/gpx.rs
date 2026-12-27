//! A GPX file read into what Datalib uses of it: its track points, its
//! waypoints, and the first and last point that name it. Pure: no I/O.

use anyhow::{bail, Context, Result};
use datalib_etl::xml::{attr_value, text_of};
use datalib_time::IsoOffsetTimestamp;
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
    /// The place to five decimals, about a metre, and the time to the
    /// second in UTC, so that one written with more digits or on another
    /// clock names the same point. INGEST.md §"What names a file".
    pub fn normalized(&self) -> String {
        let at = self.at.as_ref().map(|at| {
            let secs = at.to_unix_millis().div_euclid(1000);
            let at = IsoOffsetTimestamp::from_unix_millis(secs * 1000);
            at.expect("a time that parsed").to_rfc3339_secs()
        });
        let at = at.unwrap_or_else(|| "undated".to_string());
        let (lat, lon) = self.to_a_metre();
        format!("{lat:.5},{lon:.5},{at}")
    }

    /// Its latitude and longitude to five decimals, which is as well as a
    /// recorder knows them.
    pub fn to_a_metre(&self) -> (f64, f64) {
        // Adding zero turns a rounded -0 into 0.
        let round = |degrees: f64| (degrees * 1e5).round() / 1e5 + 0.0;
        (round(self.lat), round(self.lon))
    }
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

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Gpx {
    /// What the file calls itself, else its first named track or route.
    pub name: Option<String>,
    pub creator: Option<String>,
    /// Every track's points, in the file's order.
    pub track: Vec<Fix>,
    /// Every route's points: where someone planned to go.
    pub route: Vec<Fix>,
    pub waypoints: Vec<Waypoint>,
    /// Points with no place on the globe, which are left out.
    pub unplaced: usize,
    /// Points kept with a time that does not read as one.
    pub misdated: usize,
}

impl Gpx {
    /// The first and last point: of the tracks, else of the routes, else
    /// of the waypoints. By time where any has one, so that the order a
    /// program writes its tracks in does not matter.
    pub fn ends(&self) -> Option<(&Fix, &Fix)> {
        let fixes: Vec<&Fix> = if !self.track.is_empty() {
            self.track.iter().collect()
        } else if !self.route.is_empty() {
            self.route.iter().collect()
        } else {
            self.waypoints.iter().map(|w| &w.fix).collect()
        };
        let dated = || fixes.iter().filter(|f| f.at.is_some());
        let ms = |f: &&&Fix| f.at.as_ref().map(|at| at.to_unix_millis());
        let first = dated().min_by_key(ms).or(fixes.first())?;
        let last = dated().max_by_key(ms).or(fixes.last())?;
        Some((first, last))
    }

    /// What names the recording, whatever its file is called; `None` where
    /// it holds no point.
    pub fn key(&self) -> Option<String> {
        let (first, last) = self.ends()?;
        Some(format!("{} {}", first.normalized(), last.normalized()))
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
    let mut names: [Option<String>; 3] = [None, None, None];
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
                    None if tag == "name" => {
                        // The file's own, a track's, then a route's.
                        let which = match open.last().map(String::as_str) {
                            Some("metadata" | "gpx") => Some(0),
                            Some("trk") => Some(1),
                            Some("rte") => Some(2),
                            _ => None,
                        };
                        if let Some(name) = which.map(|i| &mut names[i]) {
                            *name = name.take().or_else(value);
                        }
                    }
                    None => {}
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
    gpx.name = names.into_iter().flatten().next();
    Ok(gpx)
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
            In::Track => self.track.push(fix),
            In::Route => self.route.push(fix),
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
        assert_eq!(written, "37.80002,0.00000,2364-04-13T08:00:00+00:00");
        assert_eq!(key("37.80002", "2364-04-13T09:00:00+01:00"), written);
        assert_eq!(key("37.800021", "2364-04-13T08:00:00"), written);
        assert_ne!(key("37.80003", "2364-04-13T08:00:00Z"), written);
        assert_ne!(key("37.80002", "2364-04-13T08:00:01Z"), written);
        assert_ne!(key("37.80002", "stardate"), written);
    }

    /// Some programs write the newest track first.
    #[test]
    fn a_file_is_named_by_when_it_starts_and_ends_not_by_its_order() {
        let day = |d: u8, lat: f64| point("trkpt", lat, &format!("2364-04-{d:02}T08:00:00Z"));
        let (a, b, c) = (day(13, 1.0), day(14, 2.0), day(15, 3.0));
        let forward = read(
            &[
                track(&[a.clone(), b.clone()]),
                track(std::slice::from_ref(&c)),
            ]
            .concat(),
        );
        let backward = read(
            &[
                track(std::slice::from_ref(&c)),
                track(&[a.clone(), b.clone()]),
            ]
            .concat(),
        );
        let key = forward.unwrap().key().unwrap();
        assert_eq!(
            key,
            "1.00000,-122.40000,2364-04-13T08:00:00+00:00 3.00000,-122.40000,2364-04-15T08:00:00+00:00"
        );
        assert_eq!(backward.unwrap().key().unwrap(), key);
        // Neither a waypoint, a name nor a point in the middle is in it.
        let edited = [point("wpt", 9.0, "2399-01-01T00:00:00Z"), track(&[a, c])].concat();
        assert_eq!(read(&edited).unwrap().key().unwrap(), key);
    }

    #[test]
    fn a_file_with_no_track_is_named_by_its_route_then_its_waypoints() {
        let route = "<rte><rtept lat='1' lon='2'/><rtept lat='3' lon='4'/></rte>";
        let waypoint = "<wpt lat='5' lon='6'/>";
        let both = read(&[waypoint, route].concat()).unwrap().key();
        assert_eq!(
            both.unwrap(),
            "1.00000,2.00000,undated 3.00000,4.00000,undated"
        );
        let one = read(waypoint).unwrap().key().unwrap();
        assert_eq!(one, "5.00000,6.00000,undated 5.00000,6.00000,undated");
        assert_eq!(read("").unwrap().key(), None);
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
    fn a_point_with_no_place_is_counted_and_one_with_no_time_is_kept() {
        let points = [
            "<trkpt lat='91' lon='0'/>".to_string(),
            "<trkpt lon='0'/>".to_string(),
            "<trkpt lat='NaN' lon='0'/>".to_string(),
            point("trkpt", 1.0, "yesterday"),
        ];
        let gpx = read(&track(&points)).unwrap();
        assert_eq!((gpx.track.len(), gpx.unplaced, gpx.misdated), (1, 3, 1));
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
