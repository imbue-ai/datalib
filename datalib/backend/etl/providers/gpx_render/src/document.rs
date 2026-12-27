//! One recording as nodes: the document, whose own body says when and
//! where it began and ended, and each waypoint.

use std::collections::BTreeMap;

use anyhow::Result;
use datalib_etl_doc_common::in_place::Found;
use datalib_etl_gpx::gpx::{Fix, Gpx, Waypoint};
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{em, facts, name, para, place, text, Block, Inline};
use datalib_etl_render::folders;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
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

/// The files with one first and last point: one recording, and its edits.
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

    /// The first of its files that can be read.
    fn read(&self) -> Option<&Gpx> {
        self.copies.iter().find_map(|c| c.gpx.as_ref())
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
        let own = ids::track(self.source_id, self.key);
        let uuid = own.uuid.clone();
        let title = self.title();
        let at = self.folder(&self.first().found.paths[0]);
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GPX_TRACK)
            .named(title.clone())
            .upstream(own.entity_kind, own.natural_key, None)
            .under(&at);
        let waypoints = self.waypoints();
        let ends = self.read().and_then(Gpx::ends);
        let stamp = |fix: Option<&Fix>| Some(fix?.at.as_ref()?.to_rfc3339());
        let mut document = self.part(&node, &uuid, self.first(), |row| {
            row.created_at(stamp(ends.map(|(first, _)| first)))
                .modified_at(stamp(ends.map(|(_, last)| last)))
                .words(self.words(&title))
                .is_document(true)
                .item_count(waypoints.len() as i64)
        })?;
        document.section =
            Some(Section::says(Some(&uuid), self.says(&title, ends)).at(OrderKey::position(0)));
        document.problems.extend(self.problems(&uuid));
        document.filings = self.filings(&uuid, &at);
        document.document = Some(DocumentFacts {
            front: self.front(&title),
            track: self.track(grain),
            ..DocumentFacts::default()
        });
        let waypoints = waypoints.iter().enumerate();
        let waypoints = waypoints.map(|(i, w)| self.waypoint(w, i + 1, &node));
        std::iter::once(Ok(document)).chain(waypoints).collect()
    }

    /// Every waypoint any of its files has, once each.
    fn waypoints(&self) -> Vec<Placed<'_>> {
        let mut placed: BTreeMap<(String, usize), Placed> = BTreeMap::new();
        let mut order = Vec::new();
        for copy in &self.copies {
            let mut here: BTreeMap<String, usize> = BTreeMap::new();
            for waypoint in copy.gpx.iter().flat_map(|gpx| &gpx.waypoints) {
                let point = waypoint.fix.normalized();
                let nth = here.entry(point.clone()).or_default();
                let key = (point.clone(), *nth);
                *nth += 1;
                if placed.contains_key(&key) {
                    continue;
                }
                order.push(key.clone());
                let (point, nth) = key.clone();
                let own = Placed {
                    waypoint,
                    copy,
                    point,
                    nth,
                };
                placed.insert(key, own);
            }
        }
        let placed = order.iter().filter_map(|key| placed.remove(key));
        placed.collect()
    }

    fn waypoint(&self, w: &Placed<'_>, at: usize, document: &DataNodeRow) -> Result<NodeParts> {
        let own = ids::waypoint(self.source_id, self.key, &w.point, w.nth);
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
            row.created_at(when.as_ref().map(|at| at.to_rfc3339()))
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
        let class = msg_class(Provider::Gpx, &[PAGE_PART]);
        part.section = Some(Section::in_box(&uuid, class, says).at(OrderKey::position(at)));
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
        let end = |fix: &Fix| {
            let mut said = vec![place_of(None, fix)];
            if let Some(at) = &fix.at {
                said.extend([text(" "), Inline::Time(at.to_rfc3339())]);
            }
            said
        };
        let mut rows = vec![("Began", end(first)), ("Ended", end(last))];
        let counts = [("Track points", &gpx.track), ("Route points", &gpx.route)];
        for (label, points) in counts {
            if !points.is_empty() {
                rows.push((label, vec![text(points.len().to_string())]));
            }
        }
        says.push(facts(rows));
        says
    }

    fn track(&self, grain: Grain) -> Vec<datalib_schema::track_cells::TrackCell> {
        let mut cells = Cells::default();
        for gpx in self.copies.iter().filter_map(|c| c.gpx.as_ref()) {
            cells.add(gpx.track.iter().chain(&gpx.route), grain);
        }
        cells.into_rows()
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

/// A waypoint, what names it, and a file that has it.
struct Placed<'a> {
    waypoint: &'a Waypoint,
    copy: &'a Copy,
    point: String,
    nth: usize,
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
