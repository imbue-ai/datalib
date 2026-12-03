//! Where a page and a comment thread sit: the pages and databases above
//! a page, each a container. A page is read together, a subpage on its
//! own, and is a place, as it is in Notion's sidebar, so the pages under
//! pages are a tree to browse; a database is a place. A column or a toggle is walked
//! through, as the path above a page walks it. The raw store keeps no
//! record of the workspace, so the top of what it knows is the top here.
//!
//! A page this source mirrors is a document, which owns its node, so a
//! page or a thread below it carries its own node alone and points up. A
//! database or a page it does not mirror is emitted once, on its own,
//! when a mirrored page is under it ([`containers`]): in roots mode `tree`
//! names pages all over the workspace, and only those above what is here
//! are this source's.

use std::collections::{BTreeMap, HashMap, HashSet};

use datalib_etl_notion::ingest::db::TreeRow;
use datalib_etl_notion::ingest::schema_raw::TreeKind;
use datalib_etl_render::inputs::{Inputs, Lookup};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};

use super::render::parent_of;
use datalib_etl_notion::ingest::ids;

/// The render unit the databases and unmirrored pages are emitted under.
/// Every other Notion render unit is a Notion UUID.
pub const RENDER_UNIT: &str = "tree";
pub const READ: &[&str] = &["tree"];
pub const SOURCE_LABEL: &str = "Notion";

/// The name a `tree` row goes by in a path, or `None` for a column or a
/// toggle, which is walked through and not shown.
pub(super) fn shown_title(row: &TreeRow) -> Option<&str> {
    let title = row.title.as_deref().filter(|t| !t.trim().is_empty());
    match row.kind {
        Some(TreeKind::Page) => Some(title.unwrap_or("Untitled")),
        _ => title,
    }
}

/// A page as a container: `created_time` is its own, as its uuid is
/// minted from it.
pub(super) struct PageNode<'a> {
    pub id: &'a str,
    pub created_time: Option<&'a str>,
    pub title: &'a str,
}

/// A page's own node, and where its rows sit.
pub(super) struct Placed {
    /// The page's own node: what a page's document carries.
    pub own: DataNodeRow,
    /// Where the page's own row sits.
    pub page: Lineage,
    /// Inside the page.
    pub inside: Lineage,
}

/// The page, under every page and database above it.
pub(super) fn page(
    md: &str,
    stanza: &str,
    page: &PageNode<'_>,
    tree: Lookup<'_, HashMap<String, TreeRow>>,
) -> Placed {
    let mut at = Lineage::top();
    for (_, node) in above(stanza, page.id, tree) {
        at = at.below(&node.under(&at));
    }
    let own = DataNodeRow::new(
        md,
        ids::page(stanza, page.id, page.created_time).uuid,
        stanza,
        crate::kinds::NOTION_PAGE,
    )
    .named(Some(page.title.to_string()))
    .upstream(ids::KIND_PAGE, page.id, None)
    .read_together()
    .place()
    .under(&at);
    let inside = at.below(&own);
    Placed {
        own,
        page: at,
        inside,
    }
}

/// Every database and page this source does not mirror that a mirrored
/// page is under, each once, under what is above it.
pub fn containers(stanza: &str, tree: &HashMap<String, TreeRow>) -> Vec<DataNodeRow> {
    let inputs = Inputs::default();
    let lookup = inputs.lookup("tree", tree);
    let mut out: BTreeMap<String, DataNodeRow> = BTreeMap::new();
    for (id, row) in tree {
        if row.kind != Some(TreeKind::Page) {
            continue;
        }
        let mut at = Lineage::top();
        for (kind, node) in above(stanza, id, lookup) {
            let node = node.under(&at);
            at = at.below(&node);
            if kind != TreeKind::Page {
                out.entry(node.uuid.clone()).or_insert(node);
            }
        }
    }
    out.into_values().collect()
}

/// A comment thread as a container of its page, read on its own.
pub(super) fn thread(
    md: &str,
    stanza: &str,
    discussion_id: &str,
    name: &str,
    in_page: &Placed,
) -> DataNodeRow {
    DataNodeRow::new(
        md,
        ids::discussion(stanza, discussion_id).uuid,
        stanza,
        crate::kinds::NOTION_COMMENT_THREAD,
    )
    .named(Some(name.to_string()))
    .upstream(ids::KIND_DISCUSSION, discussion_id, None)
    .read_together()
    .under(&in_page.inside)
}

/// The pages and databases above `page_id`, top first, not yet placed.
/// Each owns itself: a mirrored page is its document's, and the rest are
/// [`containers`]'s.
fn above(
    stanza: &str,
    page_id: &str,
    tree: Lookup<'_, HashMap<String, TreeRow>>,
) -> Vec<(TreeKind, DataNodeRow)> {
    let mut out: Vec<(TreeKind, DataNodeRow)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([page_id.to_string()]);
    let mut next = tree.get(page_id).and_then(parent_of);
    while let Some(id) = next {
        if !seen.insert(id.clone()) {
            break;
        }
        let Some(row) = tree.get(&id) else {
            break;
        };
        if let Some(node) = container(stanza, &id, row) {
            out.push(node);
        }
        next = parent_of(row);
    }
    out.reverse();
    out
}

/// A page or a database as a container, with its kind; a column or a
/// toggle is none.
fn container(stanza: &str, id: &str, row: &TreeRow) -> Option<(TreeKind, DataNodeRow)> {
    let name = shown_title(row).map(String::from);
    let kind = row.kind?;
    let node = match kind {
        TreeKind::Page | TreeKind::UnmirroredPage => DataNodeRow::new(
            "",
            ids::page(stanza, id, row.created_time.as_deref()).uuid,
            stanza,
            crate::kinds::NOTION_PAGE,
        )
        .upstream(ids::KIND_PAGE, id, None)
        .read_together()
        .place(),
        TreeKind::Database => DataNodeRow::new(
            "",
            ids::database(stanza, id).uuid,
            stanza,
            crate::kinds::NOTION_DATABASE,
        )
        .upstream(ids::KIND_DATABASE, id, None)
        .place(),
        TreeKind::Block => return None,
    };
    Some((kind, node.named(name).owning_itself()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: TreeKind, title: &str, parent: (&str, &str)) -> TreeRow {
        TreeRow {
            kind: Some(kind),
            title: Some(title.into()),
            parent_type: Some(parent.0.into()),
            parent_id: Some(parent.1.into()),
            created_time: Some("2364-01-01T00:00:00.000Z".into()),
        }
    }

    /// A page under a database under a page, with a column between: each
    /// page is read on its own and is a place, so is the database, the
    /// column is not there, and a thread sits inside its page. The page
    /// carries its own node alone; the database is listed on its own, and
    /// the mirrored page above it is its own document's.
    #[test]
    fn a_page_sits_under_its_pages_and_databases_and_a_thread_inside_it() {
        let tree: HashMap<String, TreeRow> = [
            (
                "top",
                row(TreeKind::Page, "Bridge", ("workspace", "workspace")),
            ),
            ("col", row(TreeKind::Block, "", ("page_id", "top"))),
            ("db", row(TreeKind::Database, "Logs", ("block_id", "col"))),
            (
                "p",
                row(TreeKind::Page, "Stardate 41153", ("database_id", "db")),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let inputs = Inputs::default();
        let at = page(
            "md",
            "notion",
            &PageNode {
                id: "p",
                created_time: None,
                title: "Stardate 41153",
            },
            inputs.lookup("tree", &tree),
        );
        let listed = containers("notion", &tree);
        let [db] = &listed[..] else {
            panic!("the database alone is listed: {listed:?}")
        };
        let top = ids::page("notion", "top", tree["top"].created_time.as_deref()).uuid;
        assert_eq!(
            (
                db.kind.as_str(),
                db.name.as_deref(),
                db.read_together,
                db.is_place
            ),
            ("Notion database", Some("Logs"), false, true)
        );
        assert!(db.owns_itself());
        assert_eq!(db.parent_uuid.as_deref(), Some(top.as_str()));
        assert_eq!(db.read_uuid.as_deref(), Some(top.as_str()));
        let own = &at.own;
        assert_eq!(
            (
                own.kind.as_str(),
                own.name.as_deref(),
                own.read_together,
                own.is_place
            ),
            ("Notion Page", Some("Stardate 41153"), true, true)
        );
        assert_eq!(own.owner_uuid, "md");
        assert_eq!(own.parent_uuid.as_deref(), Some(db.uuid.as_str()));
        assert_eq!(own.place_uuid.as_deref(), Some(db.uuid.as_str()));
        assert_eq!(own.uuid, ids::page("notion", "p", None).uuid);
        assert_eq!(at.page.parent_uuid.as_deref(), Some(db.uuid.as_str()));
        assert_eq!(at.inside.read_uuid.as_deref(), Some(own.uuid.as_str()));

        let disc = thread("md", "notion", "d1", "Make it so.", &at);
        assert_eq!(disc.parent_uuid.as_deref(), Some(own.uuid.as_str()));
        assert_eq!(disc.place_uuid.as_deref(), Some(own.uuid.as_str()));
        assert!(disc.read_together);
    }

    /// A page this source does not mirror is listed when a mirrored page
    /// is under it, as is a database; one with nothing mirrored under it,
    /// which roots mode names all over the workspace, is not.
    #[test]
    fn only_what_a_mirrored_page_is_under_is_listed() {
        let tree: HashMap<String, TreeRow> = [
            (
                "wiki",
                row(TreeKind::UnmirroredPage, "Wiki", ("workspace", "workspace")),
            ),
            ("p", row(TreeKind::Page, "Duty roster", ("page_id", "wiki"))),
            (
                "elsewhere",
                row(
                    TreeKind::UnmirroredPage,
                    "Elsewhere",
                    ("workspace", "workspace"),
                ),
            ),
            (
                "empty_db",
                row(TreeKind::Database, "Empty", ("page_id", "elsewhere")),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let listed = containers("notion", &tree);
        let names: Vec<_> = listed.iter().map(|n| n.name.as_deref()).collect();
        assert_eq!(names, [Some("Wiki")]);
    }
}
