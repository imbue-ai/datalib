//! Where a page sits: the pages and databases above it. A page is a
//! document and a place, as it is in Notion's sidebar; a database is a
//! place. A column or a toggle is walked through. The raw store keeps no
//! record of the workspace, so the top of what it knows is the top here.

use std::collections::HashSet;

use datalib_etl_notion::ingest::ids;
use datalib_etl_notion::ingest::schema_raw::TreeKind;
use datalib_etl_organize::{Known, Row};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};

use crate::organize::TREE;

/// A row of the raw `tree`.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    /// `None` for one this build does not know.
    pub kind: Option<TreeKind>,
    pub title: Option<String>,
    pub created_time: Option<String>,
    parent: Option<String>,
}

impl Entry {
    pub fn of(row: &Row) -> Self {
        let text = |column: &str| row.get(column).map(String::from);
        let under_one = !matches!(row.get("parent_type"), None | Some("workspace"));
        Entry {
            id: row.key().to_string(),
            kind: row.get("kind").and_then(TreeKind::parse),
            title: text("title").filter(|t| !t.trim().is_empty()),
            created_time: text("created_time"),
            parent: text("parent_id").filter(|_| under_one),
        }
    }

    /// What it goes by in a path; `None` for a column or a toggle with no
    /// title, which is not shown in one.
    pub fn shown(&self) -> Option<&str> {
        let untitled = (self.kind == Some(TreeKind::Page)).then_some("Untitled");
        self.title.as_deref().or(untitled)
    }

    /// The page or the database as a node, not yet placed; a block is none.
    pub fn node(&self, source_id: &str) -> Option<DataNodeRow> {
        let (id, kind) = match self.kind? {
            TreeKind::Page | TreeKind::UnmirroredPage => (
                ids::page(source_id, &self.id, self.created_time.as_deref()),
                crate::kinds::NOTION_PAGE,
            ),
            TreeKind::Database => (
                ids::database(source_id, &self.id),
                crate::kinds::NOTION_DATABASE,
            ),
            TreeKind::Block => return None,
        };
        let node = DataNodeRow::new(id.uuid, source_id, kind)
            .named(self.shown().map(String::from))
            .upstream(id.entity_kind, &self.id, None);
        Some(node.place())
    }

    /// Where a link to the page or the database goes.
    pub fn link(&self, source_id: &str) -> Option<String> {
        let node = self.node(source_id)?;
        Some(datalib_uri::Name::node(&node.uuid).write())
    }
}

/// Everything above `id`, top first, as far up as the store knows.
pub fn above(id: &str, known: &Known) -> Vec<Entry> {
    let entry = |id: &str| known.get(&TREE, id).map(Entry::of);
    let mut seen = HashSet::from([id.to_string()]);
    let mut out: Vec<Entry> = Vec::new();
    let mut next = entry(id).and_then(|e| e.parent);
    while let Some(id) = next.filter(|id| seen.insert(id.clone())) {
        let Some(found) = entry(&id) else { break };
        next = found.parent.clone();
        out.push(found);
    }
    out.reverse();
    out
}

/// Where what is directly under the last of `above` sits.
pub fn below(source_id: &str, above: &[Entry]) -> Lineage {
    let nodes = above.iter().filter_map(|e| e.node(source_id));
    nodes.fold(Lineage::top(), |at, node| at.below(&node))
}
