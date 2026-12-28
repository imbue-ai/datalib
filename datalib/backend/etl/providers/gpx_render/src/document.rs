//! One recording as nodes: the file, which is the document, and in it each
//! waypoint, route and track, and in a track its segments.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use anyhow::Result;
use datalib_etl_doc_common::in_place::Found;
use datalib_etl_gpx::gpx::{self, Fix, Gpx, Line, Waypoint};
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{em, facts, name, para, place, strong, text, Block, Inline};
use datalib_etl_render::folders;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_time::IsoOffsetTimestamp;
use datalib_uri::file_link;

use crate::track::{Cells, Grain};
use crate::{ids, kinds};

pub const SOURCE_LABEL: &str = "GPX";

const FILE_CHANGED: &str = "This file has changed since the last sync read it, so what it holds \
     is not shown. The next sync reads it as it is now.";

/// One file of a recording; no `gpx` where its file holds other bytes now.
pub struct Copy {
    pub found: Found,
    pub gpx: Option<Gpx>,
}

/// The files that begin at one place and time: one recording, and its edits.
pub struct Recording<'a> {
    pub source_id: &'a str,
    pub key: &'a str,
    /// By their paths; there is one.
    pub copies: Vec<Copy>,
}

impl Recording<'_> {
    fn first(&self) -> &Copy {
        &self.copies[0]
    }

    fn paths(&self) -> impl Iterator<Item = &str> {
        let paths = self.copies.iter().flat_map(|c| &c.found.paths);
        paths.map(String::as_str)
    }

    /// Those of its files that can be read, the one with the most points
    /// first: another may be an earlier export of it, or a part.
    fn fullest_first(&self) -> Vec<(&Copy, &Gpx)> {
        let mut copies = Vec::new();
        for copy in &self.copies {
            copies.extend(copy.gpx.as_ref().map(|gpx| (copy, gpx)));
        }
        let points = |gpx: &Gpx| gpx.track_points().chain(gpx.route_points()).count();
        copies.sort_by_key(|(_, gpx)| Reverse(points(gpx)));
        copies
    }

    fn read(&self) -> Option<&Gpx> {
        self.fullest_first().first().map(|(_, gpx)| *gpx)
    }

    fn deleted_at(&self) -> Option<String> {
        self.first().found.deleted_at.clone()
    }

    /// What the file calls the recording, else its file's name.
    fn title(&self) -> String {
        let named = self.read().and_then(|gpx| gpx.name.clone());
        named.unwrap_or_else(|| file_name(&self.first().found.paths[0]).to_string())
    }

    fn folder(&self, path: &str) -> Lineage {
        folders::of_file(path, &|p| ids::folder(self.source_id, p))
    }

    pub fn nodes(&self, grain: Grain) -> Result<Vec<NodeParts>> {
        let own = ids::file(self.source_id, self.key);
        let uuid = own.uuid.clone();
        let title = self.title();
        let at = self.folder(&self.first().found.paths[0]);
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GPX_FILE)
            .named(title.clone())
            .upstream(own.entity_kind, own.natural_key, None)
            .under(&at);
        let holds = self.holds();
        let ends = self.read().and_then(Gpx::ends);
        let mut document = self.part(&node, &uuid, self.first(), |row| {
            let row = match ends {
                Some(_) => dated(row, ends),
                // Its file can't be read just now, and its key still says.
                None => row.created_at(gpx::time_in(self.key).and_then(in_utc)),
            };
            row.words(self.words(&title))
                .is_document(true)
                .item_count((holds.waypoints.len() + holds.lines.len()) as i64)
        })?;
        document.section =
            Some(Section::says(Some(&uuid), self.says(&title, ends)).at(OrderKey::position(0)));
        document.problems.extend(self.problems(&uuid));
        document.filings = self.filings(&uuid, &at);
        document.document = Some(DocumentFacts {
            front: self.front(&title),
            ..DocumentFacts::default()
        });
        let mut nodes = vec![document];
        for waypoint in &holds.waypoints {
            nodes.push(self.waypoint(waypoint, nodes.len(), &node)?);
        }
        let alone = holds.lines.len() == 1;
        let mut nth = BTreeMap::new();
        for line in &holds.lines {
            let nth: &mut usize = nth.entry(line.is).or_default();
            *nth += 1;
            let called = match (&line.line.name, alone) {
                (Some(name), _) => name.clone(),
                (None, true) => title.clone(),
                (None, false) => format!("{title}, {} {nth}", line.is),
            };
            self.line(line, &called, grain, &node, &mut nodes)?;
        }
        Ok(nodes)
    }

    /// What any of its files has, once each.
    fn holds(&self) -> Holds<'_> {
        let mut holds = Holds::default();
        let mut waypoints = BTreeMap::new();
        let mut lines = BTreeMap::new();
        let mut segments = BTreeMap::new();
        for (copy, gpx) in self.fullest_first() {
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

    /// A track or a route, and the segments of a track.
    fn line(
        &self,
        drawn: &Drawn<'_>,
        called: &str,
        grain: Grain,
        document: &DataNodeRow,
        nodes: &mut Vec<NodeParts>,
    ) -> Result<()> {
        let kind = match drawn.is {
            ids::ROUTE => kinds::GPX_ROUTE,
            _ => kinds::GPX_TRACK,
        };
        let line = drawn.line;
        let ends = gpx::ends(line.points());
        let under = (document.uuid.as_str(), document);
        let node = self.inside(drawn.is, kind, &drawn.own, called, nodes.len(), under);
        let mut part = self.part(&node, &document.uuid, drawn.copy, |row| {
            dated(row, ends).words(called.to_string())
        })?;
        let mut cells = Cells::default();
        for copy in &drawn.copies {
            cells.add(copy.points(), grain);
        }
        part.track = cells.into_rows();
        let mut title = vec![strong(called)];
        title.extend(line.kind.as_ref().map(|kind| text(format!(" · {kind}"))));
        let mut says = vec![Block::Para(title)];
        says.extend(ends.map(|ends| went(ends, line.points().count())));
        let more = [&line.comment, &line.description].into_iter().flatten();
        says.extend(more.map(|said| Block::Plain(said.clone())));
        self.say(&mut part, nodes.len(), says);
        nodes.push(part);

        for (i, segment) in drawn.segments.iter().enumerate() {
            let name = format!("Segment {}", i + 1);
            let under = (node.uuid.as_str(), document);
            let own = &segment.own;
            let row = self.inside(
                ids::SEGMENT,
                kinds::GPX_SEGMENT,
                own,
                &name,
                nodes.len(),
                under,
            );
            let ends = gpx::ends(segment.points);
            let mut part = self.part(&row, &document.uuid, segment.copy, |row| {
                dated(row, ends).words(format!("{called}, segment {}", i + 1))
            })?;
            // Alone, it says nothing its track does not.
            if drawn.segments.len() > 1 {
                let mut says = vec![Block::Para(vec![text(name)])];
                says.extend(ends.map(|ends| went(ends, segment.points.len())));
                self.say(&mut part, nodes.len(), says);
            }
            nodes.push(part);
        }
        Ok(())
    }

    /// The node of something in the file, `at` in its order, under the node
    /// and in the document `under` says.
    fn inside(
        &self,
        is: &'static str,
        kind: Kind,
        (key, nth): &(String, usize),
        called: &str,
        at: usize,
        (parent, document): (&str, &DataNodeRow),
    ) -> DataNodeRow {
        let own = ids::within(self.source_id, self.key, is, key, *nth);
        DataNodeRow::new(&own.uuid, self.source_id, kind)
            .named(called.to_string())
            .upstream(own.entity_kind, own.natural_key, None)
            .sort_key(format!("{at:010}"))
            .under(&Lineage {
                parent_uuid: Some(parent.to_string()),
                place_uuid: document.place_uuid.clone(),
            })
    }

    fn say(&self, part: &mut NodeParts, at: usize, says: Vec<Block>) {
        let class = msg_class(Provider::Gpx, &[PAGE_PART]);
        let section = Section::in_box(part.uuid(), class, says);
        part.section = Some(section.at(OrderKey::position(at)));
    }

    fn waypoint(&self, w: &Placed<'_>, at: usize, document: &DataNodeRow) -> Result<NodeParts> {
        let (point, nth) = &w.own;
        let own = ids::within(self.source_id, self.key, ids::WAYPOINT, point, *nth);
        let uuid = own.uuid.clone();
        let Fix { lat, lon, at: when } = &w.waypoint.fix;
        let said = &w.waypoint;
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GPX_WAYPOINT)
            .named(said.name.clone())
            .upstream(own.entity_kind, own.natural_key, None)
            .sort_key(format!("{at:010}"))
            .under(&Lineage {
                parent_uuid: Some(document.uuid.clone()),
                place_uuid: document.place_uuid.clone(),
            });
        let mut part = self.part(&node, &document.uuid, w.copy, |row| {
            row.created_at(when.as_ref().map(to_the_second))
                .words(label(said).unwrap_or_default())
                .geo((*lat, *lon))
        })?;
        let mut line = vec![place_of(said.name.as_deref(), &said.fix)];
        if let Some(when) = when {
            line.extend([text(" "), Inline::Time(when.to_rfc3339())]);
        }
        if let Some(elevation) = &said.elevation {
            line.push(text(format!(" · {elevation} m up")));
        }
        let mut says = vec![Block::Para(line)];
        let more = [&said.comment, &said.description].into_iter().flatten();
        says.extend(more.map(|said| Block::Plain(said.clone())));
        self.say(&mut part, at, says);
        Ok(part)
    }

    /// `node`, of this document, with what `more` says of it.
    fn part(
        &self,
        node: &DataNodeRow,
        document: &str,
        copy: &Copy,
        more: impl FnOnce(DatalibNodeBuilder) -> DatalibNodeBuilder,
    ) -> Result<NodeParts> {
        let row = DatalibNode::builder()
            .node(node)
            .provider(Provider::Gpx)
            .source_label(SOURCE_LABEL)
            .source_url(copy.found.file().and_then(|file| file_link(&file)))
            .deleted_upstream_at_utc(self.deleted_at())
            .document_uuid(document.to_string());
        NodeParts::built(more(row), self.source_id, document)
    }

    /// Its title, and its file's name where that says something else.
    fn words(&self, title: &str) -> String {
        let file = file_name(&self.first().found.paths[0]);
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        match title.contains(stem) {
            true => title.to_string(),
            false => format!("{title} ({stem})"),
        }
    }

    fn says(&self, title: &str, ends: Option<(&Fix, &Fix)>) -> Vec<Block> {
        let mut says = vec![Block::Heading(1, vec![name(title)])];
        says.extend(self.first().found.notice());
        let Some(gpx) = self.read() else {
            says.push(Block::Para(vec![em(FILE_CHANGED)]));
            return says;
        };
        let Some((first, last)) = ends else {
            says.push(para("This file has no points in it."));
            return says;
        };
        let mut rows = vec![
            ("Began", place_and_time(first)),
            ("Ended", place_and_time(last)),
        ];
        let counts = [
            ("Track points", gpx.track_points().count()),
            ("Route points", gpx.route_points().count()),
        ];
        let counts = counts.into_iter().filter(|(_, points)| *points > 0);
        rows.extend(counts.map(|(label, points)| (label, vec![text(points.to_string())])));
        says.push(facts(rows));
        says
    }

    fn problems(&self, uuid: &str) -> Vec<ProblemRow> {
        let mut out = Vec::new();
        let mut warn = |reason, said: String| {
            out.push(ProblemRow::new(
                self.source_id,
                Stage::Render,
                Scope::Markdown(uuid),
                Some(uuid),
                Severity::Warning,
                Problem::record(reason, &said),
            ))
        };
        for Copy { found, gpx } in &self.copies {
            let path = &found.paths[0];
            let Some(gpx) = gpx else {
                warn(Reason::RenderFailed, format!("{path}: {FILE_CHANGED}"));
                continue;
            };
            if gpx.unplaced > 0 {
                let said = format!(
                    "{path}: {} points have no latitude and longitude on the globe, and are \
                     left out",
                    gpx.unplaced
                );
                warn(Reason::CoercionFailed, said);
            }
            if gpx.misdated > 0 {
                let said = format!(
                    "{path}: {} points have a time that does not read as one, and are found \
                     by place alone",
                    gpx.misdated
                );
                warn(Reason::CoercionFailed, said);
            }
        }
        out
    }

    /// It sits in the folder of its first path, and is filed under that of
    /// every other, so that each folder lists what is in it.
    fn filings(&self, uuid: &str, at: &Lineage) -> Vec<FilingRow> {
        folders::filings(uuid, at, self.paths().skip(1), &|p| {
            ids::folder(self.source_id, p)
        })
    }

    fn front(&self, title: &str) -> Front {
        let ends = self.read().and_then(Gpx::ends);
        let stamp = |fix: &Fix| fix.at.as_ref().map(|at| at.to_rfc3339());
        let copies = self.paths().count();
        let front = Front::new()
            .plain("provider", Provider::Gpx)
            .text("recording", self.key)
            .name("name", title)
            .text("source_path", self.first().found.paths[0].as_str());
        let front = match copies {
            1 => front,
            copies => front.plain("copies", copies),
        };
        front
            .text_if(
                "recorded_with",
                self.read().and_then(|gpx| gpx.creator.as_deref()),
            )
            .text_if(
                "started_at",
                ends.and_then(|(first, _)| stamp(first)).as_deref(),
            )
            .text_if(
                "ended_at",
                ends.and_then(|(_, last)| stamp(last)).as_deref(),
            )
            .text_if("deleted_upstream_at", self.deleted_at().as_deref())
    }
}

fn place_of(name: Option<&str>, fix: &Fix) -> Inline {
    let (lat, lon) = fix.to_a_metre();
    place(name, lat, lon)
}

fn place_and_time(fix: &Fix) -> Vec<Inline> {
    let mut said = vec![place_of(None, fix)];
    if let Some(at) = &fix.at {
        said.extend([text(" "), Inline::Time(at.to_rfc3339())]);
    }
    said
}

/// From where and when to where and when, over how many points.
fn went((first, last): (&Fix, &Fix), points: usize) -> Block {
    let mut said = place_and_time(first);
    said.push(text(" to "));
    said.extend(place_and_time(last));
    let s = if points == 1 { "" } else { "s" };
    said.push(text(format!(" · {points} point{s}")));
    Block::Para(said)
}

fn dated(row: DatalibNodeBuilder, ends: Option<(&Fix, &Fix)>) -> DatalibNodeBuilder {
    let stamp = |fix: &Fix| fix.at.as_ref().map(|at| at.to_rfc3339());
    row.created_at(ends.and_then(|(first, _)| first.at.as_ref().map(to_the_second)))
        .modified_at(ends.and_then(|(_, last)| stamp(last)))
}

/// As a node's `created_at` has it: the time its uuid begins with.
fn to_the_second(at: &IsoOffsetTimestamp) -> String {
    at.to_rfc3339_secs()
}

fn in_utc(ms: i64) -> Option<String> {
    IsoOffsetTimestamp::from_unix_millis(ms)
        .as_ref()
        .map(to_the_second)
}

/// What a file holds, in the order a page lists it.
#[derive(Default)]
struct Holds<'a> {
    waypoints: Vec<Placed<'a>>,
    /// Routes, then tracks.
    lines: Vec<Drawn<'a>>,
}

/// What names a thing among those of its file: its points, and which it is
/// of those with the same.
type Own = (String, usize);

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

/// A waypoint, and a file that has it.
struct Placed<'a> {
    waypoint: &'a Waypoint,
    copy: &'a Copy,
    own: Own,
}

/// A track or a route, and the fullest file that has it.
struct Drawn<'a> {
    is: &'static str,
    line: &'a Line,
    copy: &'a Copy,
    own: Own,
    /// It as each file has it, which may have points the others lack.
    copies: Vec<&'a Line>,
    segments: Vec<Segment<'a>>,
}

struct Segment<'a> {
    points: &'a [Fix],
    copy: &'a Copy,
    own: Own,
}

fn key_of<'a>(points: impl IntoIterator<Item = &'a Fix>) -> String {
    gpx::key(points).unwrap_or_else(|| "no points".to_string())
}

/// What a person called it, which is what search finds it by. Many apps
/// write its speed and height as the description, so that is only shown,
/// unless there is nothing else.
fn label(w: &Waypoint) -> Option<String> {
    let label = w.name.as_ref().or(w.comment.as_ref());
    label.or(w.description.as_ref()).cloned()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
