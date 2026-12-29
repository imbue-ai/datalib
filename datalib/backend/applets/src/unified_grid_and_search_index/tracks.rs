//! `GET /tracks/{document_uuid}`: where a recording went, point by point,
//! and its waypoints, each with the uuid of its node. The points are read
//! from the recording's own files, not from what the index holds of it.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_gpx::stored::{self, Read, Stored};
use datalib_gpx::{fullest_first, ids, Fix, Gpx, Holds, Own};
use serde::Serialize;

use super::places::{refuse, Refusal};
use super::Index;

#[derive(Debug, Serialize)]
pub struct Tracks {
    pub title: String,
    /// Routes, then tracks.
    pub lines: Vec<TrackLine>,
    pub waypoints: Vec<TrackWaypoint>,
    /// What of the recording is not here, and why, a sentence for each file.
    pub unread: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct TrackLine {
    pub uuid: String,
    /// `route` or `track`.
    pub is: &'static str,
    pub name: String,
    pub description: String,
    pub segments: Vec<TrackSegment>,
}

/// Its points as columns, in the order they were recorded.
#[derive(Debug, Serialize)]
pub struct TrackSegment {
    /// Its node; none for the points of a route, which are the route's.
    pub uuid: Option<String>,
    pub lng: Vec<f64>,
    pub lat: Vec<f64>,
    /// Unix milliseconds; null where a point has no time.
    pub at: Vec<Option<i64>>,
}

#[derive(Debug, Serialize)]
pub struct TrackWaypoint {
    pub uuid: String,
    pub name: String,
    pub description: String,
    pub lng: f64,
    pub lat: f64,
    pub at: Option<i64>,
}

pub async fn handler(
    State(s): State<Index>,
    Path(document): Path<String>,
) -> Result<Json<Tracks>, Refusal> {
    let broke = |e: String| refuse(StatusCode::INTERNAL_SERVER_ERROR, e);
    let node = s.repo.node(&document).await;
    let node = node.map_err(|e| broke(e.to_string()))?;
    let none = |why: String| refuse(StatusCode::NOT_FOUND, why);
    let node = node.ok_or_else(|| none(format!("this library has no node {document}")))?;
    let Some(recording) = node
        .upstream_id
        .clone()
        .filter(|recording| ids::file(&node.source_id, recording).uuid == node.uuid)
    else {
        return Err(none(format!(
            "{} is not a recording of where someone went",
            node.label()
        )));
    };
    let raw = datalib_etl::layout::ingest_root(&s.root, &node.source_id);
    let files = stored::files(&raw, &recording).await;
    let files = files.map_err(|e| broke(format!("read {}: {e:#}", node.label())))?;
    if files.is_empty() {
        return Err(none(format!("no file holds {} now", node.label())));
    }
    let title = node.label();
    let drawn =
        tokio::task::spawn_blocking(move || draw(&node.source_id, &recording, title, &files));
    drawn.await.map(Json).map_err(|e| broke(e.to_string()))
}

fn draw(source_id: &str, recording: &str, title: String, files: &[Stored]) -> Tracks {
    let mut read = Vec::new();
    let mut unread = Vec::new();
    for file in files {
        let path = &file.path;
        match &file.read {
            Read::Gpx(gpx) => read.push((file, gpx.as_ref() as &Gpx)),
            Read::Changed => unread.push(format!(
                "{path} has changed since the last sync. The next sync reads it as it is now."
            )),
            Read::Failed(why) => unread.push(format!("{path} could not be read: {why}")),
        }
    }
    let holds = Holds::of(&fullest_first(read));
    let uuid = |is, (key, nth): &Own| ids::within(source_id, recording, is, key, *nth).uuid;
    let segment = |uuid, points: &[Fix]| TrackSegment {
        uuid,
        lng: points.iter().map(|p| short(p.lon)).collect(),
        lat: points.iter().map(|p| short(p.lat)).collect(),
        at: points.iter().map(millis).collect(),
    };
    let called = holds.called(&title);
    let lines = holds.lines.iter().zip(called).map(|(drawn, name)| {
        let line = drawn.line;
        let segments = match drawn.is {
            ids::ROUTE => line
                .segments
                .iter()
                .map(|points| segment(None, points))
                .collect(),
            _ => {
                let segments = drawn.segments.iter();
                let own = segments.map(|s| segment(Some(uuid(ids::SEGMENT, &s.own)), s.points));
                own.collect()
            }
        };
        TrackLine {
            uuid: uuid(drawn.is, &drawn.own),
            is: drawn.is,
            name,
            description: joined([&line.kind, &line.comment, &line.description]),
            segments,
        }
    });
    let lines = lines.collect();
    let waypoints = holds.waypoints.iter().map(|placed| {
        let w = placed.waypoint;
        TrackWaypoint {
            uuid: uuid(ids::WAYPOINT, &placed.own),
            name: w.name.clone().unwrap_or_else(|| "Waypoint".to_string()),
            description: joined([&w.comment, &w.description]),
            lng: short(w.fix.lon),
            lat: short(w.fix.lat),
            at: millis(&w.fix),
        }
    });
    let waypoints = waypoints.collect();
    Tracks {
        title,
        lines,
        waypoints,
        unread,
    }
}

fn joined<const N: usize>(said: [&Option<String>; N]) -> String {
    let said: Vec<&str> = said.into_iter().flatten().map(String::as_str).collect();
    said.join("\n")
}

fn millis(fix: &Fix) -> Option<i64> {
    fix.at.as_ref().map(|at| at.to_unix_millis())
}

/// To a centimetre, so that a week of points is not mostly digits no
/// recorder knows.
fn short(degrees: f64) -> f64 {
    (degrees * 1e7).round() / 1e7
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATROL: &str = "<gpx>\
        <wpt lat='1.5' lon='2.5'><name>Beam-up point</name><cmt>Riker waits</cmt></wpt>\
        <rte><name>Course</name><rtept lat='5' lon='6'/><rtept lat='5.123456789' lon='6'/></rte>\
        <trk><trkseg>\
          <trkpt lat='1' lon='2'><time>2364-04-13T08:00:00Z</time></trkpt>\
          <trkpt lat='1.1' lon='2'/>\
        </trkseg></trk></gpx>";

    fn file(path: &str, read: Read) -> Stored {
        Stored {
            path: path.to_string(),
            read,
        }
    }

    #[test]
    fn a_recording_is_drawn_from_what_could_be_read_of_it() {
        let gpx = datalib_gpx::parse(PATROL.as_bytes()).unwrap();
        let files = [
            file("patrol.gpx", Read::Gpx(Box::new(gpx))),
            file("edited.gpx", Read::Changed),
            file("half.gpx", Read::Failed("it ends too soon".to_string())),
        ];
        let drawn = draw("tng", "the recording", "Patrol".to_string(), &files);

        let [course, walk] = &drawn.lines[..] else {
            panic!("{drawn:?}");
        };
        assert_eq!((course.is, course.name.as_str()), ("route", "Course"));
        assert_eq!(course.segments[0].uuid, None);
        assert_eq!(course.segments[0].lat, [5.0, 5.1234568]);
        assert_eq!(course.segments[0].at, [None, None]);
        assert_eq!((walk.is, walk.name.as_str()), ("track", "Patrol, track 1"));
        assert!(walk.segments[0].uuid.is_some());
        assert_eq!(walk.segments[0].lng, [2.0, 2.0]);
        assert_eq!(walk.segments[0].at, [Some(12_442_320_000_000), None]);

        let [waypoint] = &drawn.waypoints[..] else {
            panic!("{drawn:?}");
        };
        assert_eq!(waypoint.name, "Beam-up point");
        assert_eq!(waypoint.description, "Riker waits");
        assert_eq!((waypoint.lng, waypoint.lat, waypoint.at), (2.5, 1.5, None));

        let said =
            "edited.gpx has changed since the last sync. The next sync reads it as it is now.";
        assert_eq!(
            drawn.unread,
            [said, "half.gpx could not be read: it ends too soon"]
        );
    }
}
