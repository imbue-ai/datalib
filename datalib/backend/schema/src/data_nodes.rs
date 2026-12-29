// A node of the tree other rows sit under (a channel, a thread, a folder,
// a label), as a renderer describes it before it becomes a row. Every row
// of `datalib_nodes` is a node; this is the part of one that says where it
// sits and what finds it. A node that is a row of a document (a thread, a
// chat) is that row, built with `DatalibNodeBuilder::node`. A node in no
// document (a channel, a folder) is one of its own
// (`NodeParts::place`, `etl/render/src/node_parts.rs`).

use serde::{Deserialize, Serialize};

use crate::datalib_nodes::DatalibNode;

/// What the tree is read by, made in the grid index alone: nothing asks a
/// render store for a place. A page of a level of places is one range of
/// `nodes_that_are_places`, read in order.
pub const TREE_INDEXES: &[&str] = &[
    // `source_id` last, so a source's top is read off the index too.
    "CREATE INDEX IF NOT EXISTS nodes_that_are_places \
     ON datalib_nodes (parent_uuid, sort_key, uuid, source_id) WHERE is_place = 1",
    "CREATE INDEX IF NOT EXISTS node_filings_by_under ON node_filings (under_uuid, node_uuid)",
];

/// A row that is not inside a document: a document's own row, or a node
/// in no document. A walk down the tree goes through these alone, so it
/// never visits a document's messages one by one.
pub const NOT_INSIDE_A_DOCUMENT: &str = "(document_uuid IS NULL OR document_uuid = uuid)";

/// What a key that keeps the rows under a node (`channel:`, `subject:`,
/// `under:`) reads besides [`DESCENDANTS_DDL`]: the nodes of a name to start
/// from, and the rows inside a document under a row of it. In the grid
/// index alone.
pub const UNDER_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS nodes_outside_documents_by_name \
     ON datalib_nodes (name, search_key, uuid) \
     WHERE (document_uuid IS NULL OR document_uuid = uuid)",
    "CREATE INDEX IF NOT EXISTS nodes_by_parent \
     ON datalib_nodes (parent_uuid, touched_at_utc, is_document, uuid, source_id, kind)",
];

/// Each node beside every row not inside a document that is under it, at
/// any depth, itself included: a row is under its parent and its parent's
/// parent, and what it is filed under and what is above that. A source's
/// top rows have its data (`datalib_uri::library::source_data_uuid`) as
/// their parent in the index, so every node of a source is under it. A thread
/// under its account and filed under three labels is under each of them.
/// `under:` reads what is under a node as one range of it. In the grid index alone; its writer keeps it
/// as it writes rows (`etl/render/src/grid_index/descendants.rs`).
pub const DESCENDANTS_DDL: &str = "CREATE TABLE IF NOT EXISTS node_descendants (\
     ancestor_uuid TEXT NOT NULL, node_uuid TEXT NOT NULL, \
     PRIMARY KEY (ancestor_uuid, node_uuid)) WITHOUT ROWID";

/// What the writer reads the nodes above a node by, when the node moves
/// or goes. Never dropped for a large write, which reads it.
pub const DESCENDANTS_BY_NODE: &str = "CREATE INDEX IF NOT EXISTS node_descendants_by_node \
     ON node_descendants (node_uuid, ancestor_uuid)";

/// How many rows each node of [`DESCENDANTS_DDL`] holds, kept beside it.
/// `own` is the rows that are the node's: its own row and, for a
/// document, every row inside it; 0 for a node with no row (a source's
/// top). `items` is the `own` of every node it is an ancestor of, itself
/// included: the rows `under:` the node finds, but for a row inside a
/// document filed apart from its document, which no source writes. The
/// Library's tree shows `items` less the node's own row. `own_bytes` and
/// `bytes` are the same sums of the rows' `size_bytes`; `own_searched` and
/// `searched`, of the nodes of a document whose text search holds
/// (`search_nodes`): its messages, and itself where it has text of its
/// own; `own_unembedded` and `unembedded`, of those with a piece not
/// marked embedded.
pub const COUNTS_DDL: &str = "CREATE TABLE IF NOT EXISTS node_counts (\
     node_uuid TEXT NOT NULL PRIMARY KEY, own INTEGER NOT NULL, items INTEGER NOT NULL, \
     own_bytes INTEGER NOT NULL, bytes INTEGER NOT NULL, \
     own_searched INTEGER NOT NULL, searched INTEGER NOT NULL, \
     own_unembedded INTEGER NOT NULL, unembedded INTEGER NOT NULL) \
     WITHOUT ROWID";

/// What `at:<node>` reads a place's rows off, newest first and from the
/// index alone, as the indexes of the search's own keys are. In the grid
/// index alone.
pub const PLACE_INDEX: &str = "CREATE INDEX IF NOT EXISTS nodes_by_place \
     ON datalib_nodes (place_uuid, touched_at_utc, is_document, uuid, source_id, kind)";

/// What `at:` reads a document's rows off, and the rows of every document
/// filed under a label, in the same way. In the grid index alone.
pub const IN_DOCUMENT_INDEX: &str = "CREATE INDEX IF NOT EXISTS nodes_in_document \
     ON datalib_nodes (document_uuid, touched_at_utc, is_document, uuid, source_id, kind)";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataNodeRow {
    pub uuid: String,
    pub source_id: String,
    /// What it is, for a person: "Slack Channel", "Label", "Chat".
    pub kind: String,
    pub name: Option<String>,
    /// The key that finds it by its name, from its kind
    /// (`crate::kinds::NodeKey`): `channel`. Null for most.
    pub search_key: Option<String>,
    /// The container this one lives in; null at the top of its source.
    pub parent_uuid: Option<String>,
    /// As `datalib_nodes.sort_key`: how it sorts among its siblings, `""`
    /// for no order, never null.
    pub sort_key: String,
    /// A person browses or filters by it.
    pub is_place: bool,
    /// As on `datalib_nodes`: the nearest place above this one.
    pub place_uuid: Option<String>,
    /// The upstream record it is, as on `datalib_nodes`.
    pub upstream_entity_kind: Option<String>,
    pub upstream_id: Option<String>,
    pub upstream_account: Option<String>,
    /// When it came into being and last changed, as on `datalib_nodes`.
    /// Null on a container, which has no time of its own.
    pub created_at: Option<String>,
    pub modified_at: Option<String>,
}

/// Where a node sits: its parent and the nearest place above it. The top
/// of a source is all `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lineage {
    pub parent_uuid: Option<String>,
    pub place_uuid: Option<String>,
}

impl Lineage {
    pub fn top() -> Self {
        Self::default()
    }

    /// Where the children of `node` sit.
    pub fn below(&self, node: &DataNodeRow) -> Self {
        let own = || Some(node.uuid.clone());
        Lineage {
            parent_uuid: own(),
            place_uuid: if node.is_place {
                own()
            } else {
                self.place_uuid.clone()
            },
        }
    }
}

impl DataNodeRow {
    pub fn new(
        uuid: impl Into<String>,
        source_id: impl Into<String>,
        kind: crate::kinds::Kind,
    ) -> Self {
        DataNodeRow {
            uuid: uuid.into(),
            source_id: source_id.into(),
            kind: kind.label().to_string(),
            name: None,
            search_key: kind.key().map(|k| k.as_str().to_string()),
            parent_uuid: None,
            sort_key: String::new(),
            is_place: false,
            place_uuid: None,
            upstream_entity_kind: None,
            upstream_id: None,
            upstream_account: None,
            created_at: None,
            modified_at: None,
        }
    }

    pub fn named(mut self, name: impl Into<Option<String>>) -> Self {
        self.name = name.into();
        self
    }

    pub fn upstream(
        mut self,
        entity_kind: impl Into<String>,
        id: impl Into<String>,
        account: impl Into<Option<String>>,
    ) -> Self {
        self.upstream_entity_kind = Some(entity_kind.into());
        self.upstream_id = Some(id.into());
        self.upstream_account = account.into();
        self
    }

    pub fn place(mut self) -> Self {
        self.is_place = true;
        self
    }

    pub fn sort_key(mut self, key: impl Into<Option<String>>) -> Self {
        self.sort_key = key.into().unwrap_or_default();
        self
    }

    pub fn under(mut self, at: &Lineage) -> Self {
        self.parent_uuid = at.parent_uuid.clone();
        self.place_uuid = at.place_uuid.clone();
        self
    }

    /// The node `row` is, as its store holds it.
    pub fn of_row(row: &DatalibNode) -> Self {
        DataNodeRow {
            uuid: row.uuid.clone(),
            source_id: row.source_id.clone().unwrap_or_default(),
            kind: row.kind.clone(),
            name: row.name.clone(),
            search_key: row.search_key.clone(),
            parent_uuid: row.parent_uuid.clone(),
            sort_key: row.sort_key.clone(),
            is_place: row.is_place,
            place_uuid: row.place_uuid.clone(),
            upstream_entity_kind: row.upstream_entity_kind.clone(),
            upstream_id: row.upstream_id.clone(),
            upstream_account: row.upstream_account.clone(),
            created_at: row.created_at.clone(),
            modified_at: row.modified_at.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node's children take it as parent, and as their nearest place
    /// only when it is one; otherwise the place passes down from above.
    #[test]
    fn lineage_passes_the_nearest_place_down() {
        let channel =
            DataNodeRow::new("channel", "s", crate::kinds::Kind::new("Slack Channel")).place();
        let in_channel = Lineage::top().below(&channel);
        let thread = DataNodeRow::new("thread", "s", crate::kinds::Kind::new("Slack Thread"))
            .under(&in_channel);
        assert_eq!(thread.parent_uuid.as_deref(), Some("channel"));
        assert_eq!(thread.place_uuid.as_deref(), Some("channel"));
        assert_eq!(
            in_channel.below(&thread),
            Lineage {
                parent_uuid: Some("thread".into()),
                place_uuid: Some("channel".into()),
            }
        );
    }
}
