//! A document's headings, each with the heading it sits under: what a
//! source files a heading's row by and cuts its sections at.

use std::ops::Range;

use datalib_id::{composite_key, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::Kind;

use crate::Block;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Where it is in what the outline was read from: its block's index,
    /// or its part's.
    pub at: usize,
    pub level: u8,
    /// What it says, on one line.
    pub name: String,
    /// Its letters and digits, lowercased: what two headings that say the
    /// same thing share.
    pub key: String,
    /// Which of the headings with its `key` it is, counting from 1.
    pub nth: usize,
    /// The heading it sits under, by its index in the outline; `None`
    /// under the document itself.
    pub parent: Option<usize>,
}

impl Heading {
    /// What its uuid is minted from in the document upstream knows by
    /// `document`: the key alone for the first heading with it, so a link
    /// to it stays put when a heading that says the same thing is added
    /// below it.
    pub fn natural_key(&self, document: &str) -> String {
        match self.nth {
            1 => composite_key(&[document, &self.key]),
            nth => composite_key(&[document, &self.key, &nth.to_string()]),
        }
    }
}

/// A document that can hold headings, in the Library tree. It is a place,
/// as each heading in it is: the tree lists only the children of places,
/// so a person opens it from the folder down to the last heading. Among
/// the others beside it, it sorts by its name.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Document {
    pub node: DataNodeRow,
    /// Where what sits directly in it goes.
    pub inside: Lineage,
}

impl Document {
    /// `node`, sitting `at`.
    pub fn new(node: DataNodeRow, at: &Lineage) -> Self {
        let by_name = node.name.as_deref().map(str::to_lowercase);
        let node = node.place().sort_key(by_name).under(at);
        let inside = at.below(&node);
        Document { node, inside }
    }
}

/// A document's headings as nodes in the Library tree, in outline order:
/// each a place under the heading it sits under, a heading under none
/// directly in the document. A document's title, written again as its
/// first heading, is no place: it would be a level that says nothing, so
/// what is under it sits directly in the document.
pub struct HeadingNodes {
    pub outline: Vec<Heading>,
    pub nodes: Vec<DataNodeRow>,
    /// Where what sits in each heading goes.
    inside: Vec<Lineage>,
}

impl HeadingNodes {
    /// `kind` is what each is to a person, a `Heading` or a deck's
    /// `Slide`, and `mint` gives each its id.
    pub fn new(
        kind: Kind,
        outline: Vec<Heading>,
        source_id: &str,
        document: &Document,
        mint: impl Fn(&Heading) -> Identity,
    ) -> Self {
        let title = document.node.name.as_deref().map(key);
        let mut nodes = Vec::with_capacity(outline.len());
        let mut inside: Vec<Lineage> = Vec::with_capacity(outline.len());
        for (i, heading) in outline.iter().enumerate() {
            let id = mint(heading);
            let parent = heading.parent.map_or(&document.inside, |p| &inside[p]);
            let node = DataNodeRow::new(&id.uuid, source_id, kind)
                .named(heading.name.clone())
                .upstream(id.entity_kind, id.natural_key, None)
                .sort_key(format!("{:010}", i + 1))
                .under(parent);
            let says_the_title = i == 0 && title.as_ref() == Some(&heading.key);
            let (node, within) = if says_the_title {
                (node, document.inside.clone())
            } else {
                let node = node.place();
                let within = parent.below(&node);
                (node, within)
            };
            inside.push(within);
            nodes.push(node);
        }
        HeadingNodes {
            outline,
            nodes,
            inside,
        }
    }

    /// Where what sits in the heading whose part holds `at` goes, or
    /// in `document` itself for what is above the first heading.
    pub fn holding<'a>(&'a self, at: usize, document: &'a Document) -> &'a Lineage {
        self.outline
            .iter()
            .rposition(|h| h.at <= at)
            .map_or(&document.inside, |i| &self.inside[i])
    }

    /// The node of the heading at `at`, where one is.
    pub fn starting_at(&self, at: usize) -> Option<&DataNodeRow> {
        let i = self.outline.iter().position(|h| h.at == at)?;
        Some(&self.nodes[i])
    }

    /// Each heading's node and its part: from it up to the next heading,
    /// of any level, or to `end`.
    pub fn parts(&self, end: usize) -> Vec<(&DataNodeRow, Range<usize>)> {
        let starts: Vec<usize> = self.outline.iter().map(|h| h.at).collect();
        self.nodes
            .iter()
            .zip(&starts)
            .enumerate()
            .map(|(i, (node, &start))| (node, start..starts.get(i + 1).copied().unwrap_or(end)))
            .collect()
    }
}

/// The headings in `blocks`, top level only, in order ([`outline_of`]).
pub fn outline(blocks: &[Block]) -> Vec<Heading> {
    outline_of(
        blocks
            .iter()
            .enumerate()
            .filter_map(|(at, block)| match block {
                Block::Heading { level, .. } => Some((at, *level, block.text())),
                _ => None,
            }),
    )
}

/// The outline of a document's headings, each given as where it is, its
/// level and what it says, in order. A heading sits under the nearest
/// heading above it with a lower level. A heading with no letter or digit
/// in it is no heading here: what it opens is part of the part above.
pub fn outline_of(headings: impl IntoIterator<Item = (usize, u8, String)>) -> Vec<Heading> {
    let mut out: Vec<Heading> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for (at, level, name) in headings {
        let key = key(&name);
        if key.is_empty() {
            continue;
        }
        let nth = seen.entry(key.clone()).or_default();
        *nth += 1;
        open.retain(|&i| out[i].level < level);
        out.push(Heading {
            at,
            level,
            name,
            nth: *nth,
            key,
            parent: open.last().copied(),
        });
        open.push(out.len() - 1);
    }
    out
}

/// A heading's letters and digits, lowercased.
pub fn key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Inline;
    use datalib_etl_render::kinds::HEADING;

    fn h(level: u8, s: &str) -> Block {
        Block::Heading {
            level,
            content: vec![Inline::plain(s)],
            id: None,
        }
    }

    fn para(s: &str) -> Block {
        Block::Para(vec![Inline::plain(s)])
    }

    fn parents(blocks: &[Block]) -> Vec<(String, Option<String>)> {
        let o = outline(blocks);
        o.iter()
            .map(|h| (h.name.clone(), h.parent.map(|p| o[p].name.clone())))
            .collect()
    }

    #[test]
    fn a_heading_sits_under_the_nearest_heading_above_it_with_a_lower_level() {
        let blocks = [
            para("Before any heading"),
            h(1, "Mission"),
            h(2, "Day 1"),
            para("Arrival"),
            h(4, "A detail"),
            h(3, "Under the detail's level"),
            h(2, "Day 2"),
            h(1, "Crew"),
            h(3, "Loose"),
        ];
        let name = |s: &str| Some(s.to_string());
        assert_eq!(
            parents(&blocks),
            vec![
                ("Mission".to_string(), None),
                ("Day 1".to_string(), name("Mission")),
                ("A detail".to_string(), name("Day 1")),
                ("Under the detail's level".to_string(), name("Day 1")),
                ("Day 2".to_string(), name("Mission")),
                ("Crew".to_string(), None),
                ("Loose".to_string(), name("Crew")),
            ]
        );
        assert_eq!(outline(&blocks)[0].at, 1);
    }

    #[test]
    fn an_empty_heading_is_not_one() {
        let blocks = [h(1, "Log"), h(2, "  "), h(2, "Entry")];
        let o = outline(&blocks);
        assert_eq!(o.len(), 2);
        assert_eq!((o[1].at, o[1].parent), (2, Some(0)));
    }

    #[test]
    fn headings_that_say_the_same_thing_are_counted_apart() {
        let blocks = [h(2, "Notes"), h(2, "notes!"), h(2, "Other")];
        let o = outline(&blocks);
        assert_eq!(
            o.iter()
                .map(|h| (h.key.as_str(), h.nth))
                .collect::<Vec<_>>(),
            vec![("notes", 1), ("notes", 2), ("other", 1)]
        );
        assert_eq!(o[0].natural_key("doc"), composite_key(&["doc", "notes"]));
        assert_eq!(
            o[1].natural_key("doc"),
            composite_key(&["doc", "notes", "2"])
        );
    }

    fn document(name: &str) -> Document {
        let node = DataNodeRow::new("doc", "src", datalib_etl_render::kinds::FOLDER)
            .named(Some(name.to_string()));
        Document::new(node, &Lineage::top())
    }

    fn mint(h: &Heading) -> Identity {
        Identity {
            uuid: h.key.clone(),
            natural_key: h.natural_key("d"),
            entity_kind: "heading",
            at: None,
        }
    }

    /// A page called "Mission" that opens "# Mission" listed itself, then
    /// the heading, and only then what is in it.
    #[test]
    fn a_first_heading_that_says_the_title_is_no_level_of_the_tree() {
        let blocks = [h(1, "Mission"), para("Orders"), h(2, "Day 1"), h(1, "Crew")];
        let nodes_in = |name: &str| {
            let doc = document(name);
            let nodes = HeadingNodes::new(HEADING, outline(&blocks), "src", &doc, mint);
            assert_eq!(
                nodes.holding(1, &doc).parent_uuid.as_deref(),
                nodes.nodes[1].parent_uuid.as_deref(),
                "what is in the first heading is beside Day 1"
            );
            nodes
                .nodes
                .iter()
                .map(|n| (n.uuid.clone(), n.is_place, n.parent_uuid.clone().unwrap()))
                .collect::<Vec<_>>()
        };
        let row = |uuid: &str, place: bool, under: &str| (uuid.into(), place, under.into());
        assert_eq!(
            nodes_in("Mission!"),
            vec![
                row("mission", false, "doc"),
                row("day1", true, "doc"),
                row("crew", true, "doc"),
            ]
        );
        assert_eq!(
            nodes_in("Farpoint"),
            vec![
                row("mission", true, "doc"),
                row("day1", true, "mission"),
                row("crew", true, "doc"),
            ]
        );
    }

    #[test]
    fn documents_sort_by_name_whatever_its_case() {
        let keys = ["Away team", "bridge", "Crew"].map(|n| document(n).node.sort_key);
        assert!(keys.is_sorted(), "{keys:?}");
    }

    #[test]
    fn a_headings_node_sits_under_its_parents_and_its_part_runs_to_the_next_heading() {
        let blocks = [
            para("Intro"),
            h(1, "Mission"),
            para("Orders"),
            h(2, "Day 1"),
            para("Arrival"),
            h(1, "Crew"),
        ];
        let in_doc = document("Farpoint");
        let nodes = HeadingNodes::new(HEADING, outline(&blocks), "src", &in_doc, mint);
        let parent = |i: usize| nodes.nodes[i].parent_uuid.as_deref();
        assert_eq!(
            (parent(0), parent(1), parent(2)),
            (Some("doc"), Some("mission"), Some("doc"))
        );
        assert!(in_doc.node.is_place, "the tree opens the document");
        for node in &nodes.nodes {
            assert!(node.is_place, "and each heading in it: {node:?}");
            assert_eq!(node.place_uuid, node.parent_uuid);
        }
        let parts: Vec<_> = nodes
            .parts(blocks.len())
            .into_iter()
            .map(|(n, r)| (n.uuid.as_str(), r))
            .collect();
        assert_eq!(
            parts,
            vec![("mission", 1..3), ("day1", 3..5), ("crew", 5..6)]
        );
        let holder = |at| nodes.holding(at, &in_doc).parent_uuid.clone();
        assert_eq!(
            (holder(0), holder(2), holder(4)),
            (
                Some("doc".to_string()),
                Some("mission".to_string()),
                Some("day1".to_string())
            )
        );
        assert_eq!(nodes.starting_at(3).map(|n| n.uuid.as_str()), Some("day1"));
        assert_eq!(nodes.starting_at(4), None);
    }
}
