//! A library's tree, a level at a time: the places directly in a node, in
//! `(sort_key, uuid)` order, a page past a cursor. A source's top level is
//! the level under its data node, where the index files it.
//! A node is its `datalib_nodes` row; every level is read
//! off `nodes_that_are_places`. What else is in a place is searched, by
//! [`crate::at_node`].

use datalib_etl_render::title::first_line_name;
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

/// One place of a level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Place {
    pub uuid: String,
    pub sort_key: String,
    pub kind: String,
    pub name: Option<String>,
    /// The start of its own text: a Notion page has some, a channel none.
    pub preview: Option<String>,
    /// The document it is, or is in; `None` for a place in none.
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

/// A level's places past a key, binding the parent's uuid as `?1`, the
/// key as `?2, ?3` and the limit as `?4`.
pub const LEVEL_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_places_under",
    "SELECT n.uuid, n.sort_key, n.kind, n.name, n.preview, n.document_uuid, \
         EXISTS (SELECT 1 FROM datalib_nodes b INDEXED BY nodes_that_are_places \
                 WHERE b.parent_uuid = n.uuid AND b.is_place = 1) AS places_below \
     FROM datalib_nodes n INDEXED BY nodes_that_are_places \
     WHERE n.parent_uuid = ?1 AND n.is_place = 1 AND (n.sort_key, n.uuid) > (?2, ?3) \
     ORDER BY n.sort_key, n.uuid LIMIT ?4"
);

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
    /// The document it is, or is in; `None` for a node in none.
    pub document_uuid: Option<String>,
    /// Who wrote it, by handle: a message's sender.
    pub author_handle: Option<String>,
    /// What its source calls it.
    pub upstream_id: Option<String>,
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
/// line of its own text (an untitled Notion discussion), cut to a
/// heading's length, else its kind.
pub fn label(name: Option<&str>, preview: Option<&str>, kind: &str) -> String {
    let named = name.map(str::trim).filter(|n| !n.is_empty());
    named
        .map(str::to_string)
        .or_else(|| first_line_name(preview?))
        .unwrap_or_else(|| kind.to_string())
}

/// The node `?1` names.
pub const NODE_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_node",
    "SELECT n.uuid, n.source_id, n.kind, n.name, n.preview, n.document_uuid, n.author_handle, n.upstream_id, \
         EXISTS (SELECT 1 FROM datalib_nodes b INDEXED BY nodes_that_are_places \
                 WHERE b.parent_uuid = n.uuid AND b.is_place = 1) AS places_below \
     FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
     WHERE n.uuid = ?1"
);

/// One node and every node above it, its own first, then its parent, up to
/// the top of its source: each by uuid, whether it is a place, and its
/// source. Each step up is one read of the table's key. The walk stops
/// below the rows the index makes from the config (provider `?2`, the
/// `datalib` one), which the Library lays out from the config itself.
pub const ANCESTORS_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_node_ancestors",
    "WITH RECURSIVE up(uuid, parent_uuid, is_place, source_id, depth) AS ( \
         SELECT uuid, parent_uuid, is_place, source_id, 0 \
         FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
         WHERE uuid = ?1 \
         UNION ALL \
         SELECT n.uuid, n.parent_uuid, n.is_place, n.source_id, up.depth + 1 \
         FROM datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 JOIN up ON n.uuid = up.parent_uuid \
         WHERE up.depth < 64 AND n.provider <> ?2) \
     SELECT uuid, is_place, source_id FROM up ORDER BY depth"
);

/// A node and the nodes above it, its own first ([`ANCESTORS_SQL`]).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Ancestor {
    pub uuid: String,
    pub is_place: bool,
    pub source_id: String,
}

/// Which of the nodes bound as a JSON array have a place directly under
/// them.
pub const HOLDING_PLACES_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_nodes_holding_places",
    "SELECT value FROM json_each(?1) \
     WHERE EXISTS (SELECT 1 FROM datalib_nodes INDEXED BY nodes_that_are_places \
                   WHERE parent_uuid = value AND is_place = 1)"
);

/// What is below each of a set of nodes, at any depth, read off
/// `node_counts` ([`Below`]). A node the table does not name is left out.
pub const BELOW_SQL: Sql = sql!(
    "unified_grid_and_search_index.read_counts_below",
    "SELECT node_uuid, items - (own > 0) AS items, bytes, searched, \
            searched - unembedded AS embedded FROM node_counts \
      WHERE node_uuid IN (SELECT value FROM json_each(?))"
);

/// What is below a node, at any depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Below {
    /// The rows, less the node's own: its `items` less the row a node
    /// with one counts in its `own`.
    pub items: i64,
    /// The bytes of its subtree's rows, its own included.
    pub bytes: i64,
    /// The nodes of its subtree whose text search holds, and how many of
    /// them are embedded: messages, and each document with text of its own.
    pub searched: i64,
    pub embedded: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chat with a blank name was titled by all 240 characters of its
    /// preview.
    #[test]
    fn a_node_named_by_its_text_has_a_name_of_a_headings_length() {
        let said = "Tea, Earl Grey, hot. ".repeat(12);
        let called = label(Some(" "), Some(&said), "WhatsApp Chat");
        assert!(called.starts_with("Tea, Earl Grey") && called.ends_with('…'));
        assert!(called.chars().count() <= 91, "{called}");

        assert_eq!(label(None, Some("Engage."), "Chat"), "Engage.");
        assert_eq!(label(None, Some(" "), "Chat"), "Chat");
        assert_eq!(label(Some(&said), None, "Chat"), said.trim());
    }
}
