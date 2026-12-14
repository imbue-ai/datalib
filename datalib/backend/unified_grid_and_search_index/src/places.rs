//! A library's tree, a level at a time: the places directly in a place, or
//! at a source's top, in `(sort_key, uuid)` order, a page past a cursor.
//! A node is its `datalib_nodes` row; every level is read
//! off `nodes_that_are_places`. What else is in a place is searched, by
//! [`crate::at_node`].

use datalib_sql::{sql, Sql};
use serde::Serialize;

use crate::search::SubjectPerson;

/// Where a place sorts in its level. Also a cursor: the last place of a
/// page, never a count, so one that arrives later moves no page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Key {
    pub sort_key: String,
    pub uuid: String,
}

/// Whose places a request lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parent {
    /// A place, by uuid.
    Node(String),
    /// A configured source, by id: the places it holds at its top.
    SourceTop(String),
}

impl Parent {
    /// What [`level_sql`] binds as `?1`.
    pub fn bound(&self) -> &str {
        match self {
            Parent::Node(uuid) => uuid,
            Parent::SourceTop(id) => id,
        }
    }
}

/// One place of a level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Place {
    pub uuid: String,
    pub sort_key: String,
    pub kind: String,
    pub name: Option<String>,
    /// The start of its own text: a Notion page has some, a channel none.
    pub preview: Option<String>,
    /// The document it is; `None` for a place that is none.
    pub document_uuid: Option<String>,
    /// Whether places lie below it.
    pub places_below: bool,
    /// Who it is named after, when it is a conversation named by its
    /// people, the most active first.
    #[sqlx(skip)]
    pub named_after: Vec<SubjectPerson>,
}

impl Place {
    pub fn key(&self) -> Key {
        Key {
            sort_key: self.sort_key.clone(),
            uuid: self.uuid.clone(),
        }
    }
}

/// A page of a level and the commit it was read at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacesPage {
    pub places: Vec<Place>,
    /// Past the last place, when more follow it.
    pub after: Option<Key>,
    pub at: Option<String>,
}

/// The first `limit` of what [`level_sql`] read with a limit one more, so
/// that a list that long says there is more.
pub fn page(mut read: Vec<Place>, limit: usize, at: String) -> PlacesPage {
    let more = read.len() > limit;
    read.truncate(limit);
    PlacesPage {
        after: read.last().filter(|_| more).map(Place::key),
        places: read,
        at: Some(at),
    }
}

/// A level's places past a key, binding the parent as `?1`, the key as
/// `?2, ?3` and the limit as `?4`.
pub fn level_sql(parent: &Parent) -> String {
    let level = match parent {
        Parent::Node(_) => "n.parent_uuid = ?1",
        Parent::SourceTop(_) => "n.parent_uuid IS NULL AND n.source_id = ?1",
    };
    format!(
        "SELECT n.uuid, n.sort_key, n.kind, n.name, n.preview, n.document_uuid, \
             EXISTS (SELECT 1 FROM datalib_nodes b INDEXED BY nodes_that_are_places \
                     WHERE b.parent_uuid = n.uuid AND b.is_place = 1) AS places_below \
         FROM datalib_nodes n INDEXED BY nodes_that_are_places \
         WHERE {level} AND n.is_place = 1 AND (n.sort_key, n.uuid) > (?2, ?3) \
         ORDER BY n.sort_key, n.uuid LIMIT ?4"
    )
}

/// One node of the tree, by uuid: what a `datalib:node/…` link opens.
/// Any node, a place or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Node {
    pub uuid: String,
    pub source_id: String,
    pub kind: String,
    pub name: Option<String>,
    /// The start of its own text, as on [`Place`].
    pub preview: Option<String>,
    /// The document it is; `None` for a node that is none.
    pub document_uuid: Option<String>,
    /// Who wrote it, by handle: a message's sender.
    pub author_handle: Option<String>,
    /// Whether places lie below it.
    pub places_below: bool,
    /// Who it is named after, as on [`Place`].
    #[sqlx(skip)]
    pub named_after: Vec<SubjectPerson>,
}

impl Node {
    /// What it is called, as [`label`] says.
    pub fn label(&self) -> String {
        label(self.name.as_deref(), self.preview.as_deref(), &self.kind)
    }
}

impl Place {
    /// What it is called, as [`label`] says.
    pub fn label(&self) -> String {
        label(self.name.as_deref(), self.preview.as_deref(), &self.kind)
    }
}

/// What a node is called wherever it is shown: its name, else the first
/// line of its own text (an untitled Notion discussion), else its kind.
pub fn label(name: Option<&str>, preview: Option<&str>, kind: &str) -> String {
    let named = name.map(str::trim).filter(|n| !n.is_empty());
    let text = preview
        .map(str::trim)
        .and_then(|t| t.lines().next())
        .filter(|t| !t.is_empty());
    named.or(text).unwrap_or(kind).to_string()
}

/// The node `?1` names.
pub const NODE_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_node",
    "SELECT n.uuid, n.source_id, n.kind, n.name, n.preview, n.document_uuid, n.author_handle, \
         EXISTS (SELECT 1 FROM datalib_nodes b INDEXED BY nodes_that_are_places \
                 WHERE b.parent_uuid = n.uuid AND b.is_place = 1) AS places_below \
     FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
     WHERE n.uuid = ?1"
);

/// One node and every node above it, its own first, then its parent, up to
/// the top of its source: each by uuid, whether it is a place, and its
/// source. Each step up is one read of the table's key.
pub const ANCESTORS_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_node_ancestors",
    "WITH RECURSIVE up(uuid, parent_uuid, is_place, source_id, depth) AS ( \
         SELECT uuid, parent_uuid, is_place, source_id, 0 \
         FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
         WHERE uuid = ?1 \
         UNION ALL \
         SELECT n.uuid, n.parent_uuid, n.is_place, n.source_id, up.depth + 1 \
         FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 JOIN up ON n.uuid = up.parent_uuid \
         WHERE up.depth < 64) \
     SELECT uuid, is_place, source_id FROM up ORDER BY depth"
);

/// A node and the nodes above it, its own first ([`ANCESTORS_SQL`]).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Ancestor {
    pub uuid: String,
    pub is_place: bool,
    pub source_id: String,
}

/// How many rows are below each of a set of nodes, at any depth, read off
/// `node_counts`: its `items` less the node's own row, which a node with a
/// row counts in its `own`. A node the table does not name is left out.
pub const ITEMS_BELOW_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_items_below",
    "SELECT node_uuid, items - (own > 0) FROM node_counts \
      WHERE node_uuid IN (SELECT value FROM json_each(?))"
);

/// The sources that hold places at their top.
pub const SOURCES_WITH_PLACES_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_sources_with_places",
    "SELECT DISTINCT source_id \
     FROM datalib_nodes INDEXED BY nodes_that_are_places WHERE parent_uuid IS NULL AND is_place = 1 \
     ORDER BY source_id"
);
