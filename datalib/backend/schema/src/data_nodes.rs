// A data node: a container other rows sit under (a channel, a thread, a
// folder, a label), as a renderer describes it before it becomes a row.
// Every store keeps a node as its `datalib_nodes` row, with the columns that
// say what a node is (`owner_uuid`, `search_key`, `read_together`,
// `is_place`). A node that is a row of a document (a thread, a chat) is
// that row, built with `DatalibNodeBuilder::node`; a node that is none (a
// channel, a folder) gets a row of its own when it is written
// (`etl/render/src/grid_index/nodes.rs`). A node has one owner: the
// document that holds it, or itself when a render emits it on its own.

use serde::{Deserialize, Serialize};

use crate::datalib_nodes::DatalibNode;

/// The rows of nodes that are no row of a document (a channel, a folder, a
/// label), by owner: what a document's rewrite or removal deletes them by,
/// and how a pass lists the nodes that own themselves. Only such rows have
/// no document. In every store that holds documents.
pub const NODE_ROWS_INDEX: &str = "CREATE INDEX IF NOT EXISTS nodes_of_no_document \
     ON datalib_nodes (owner_uuid) WHERE document_uuid IS NULL";

/// What the tree is read by, made in the grid index alone: nothing asks a
/// render store for a place. A page of a level of places is one range of
/// `nodes_that_are_places`, read in order.
pub const TREE_INDEXES: &[&str] = &[
    // `source_id` last, so a source's top is read off the index too.
    "CREATE INDEX IF NOT EXISTS nodes_that_are_places \
     ON datalib_nodes (parent_uuid, sort_key, uuid, source_id) WHERE is_place = 1",
    "CREATE INDEX IF NOT EXISTS node_filings_by_under ON node_filings (under_uuid, node_uuid)",
];

/// What a key that walks down the tree (`channel:`, `subject:`,
/// `datalib_node_id:`) reads: the nodes of a name to start from, each
/// node's children, and the rows whose parent is one of them. In the grid
/// index alone.
pub const UNDER_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS nodes_containers_by_name \
     ON datalib_nodes (name, search_key, uuid) WHERE owner_uuid IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS nodes_containers_by_parent \
     ON datalib_nodes (parent_uuid, uuid) WHERE owner_uuid IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS nodes_by_parent \
     ON datalib_nodes (parent_uuid, touched_at_utc, is_document, uuid, source_id)",
];

/// What `at:<node>` reads a place's rows off, newest first and from the
/// index alone, as the indexes of the search's own keys are. In the grid
/// index alone.
pub const PLACE_INDEX: &str = "CREATE INDEX IF NOT EXISTS nodes_by_place \
     ON datalib_nodes (place_uuid, touched_at_utc, is_document, uuid, source_id)";

/// What `at:` reads a document's rows off, and the rows of every document
/// filed under a label, in the same way. In the grid index alone.
pub const IN_DOCUMENT_INDEX: &str = "CREATE INDEX IF NOT EXISTS nodes_in_document \
     ON datalib_nodes (document_uuid, touched_at_utc, is_document, uuid, source_id)";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataNodeRow {
    /// The data node that owns this node: the document that carries it,
    /// or the node itself when it owns itself (`node_renders`).
    pub owner_uuid: String,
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
    /// Its children are read together: what a search groups by and the
    /// viewer opens.
    pub read_together: bool,
    /// A person browses or filters by it.
    pub is_place: bool,
    /// As on `datalib_nodes`: the nearest containers above this one of each
    /// role.
    pub read_uuid: Option<String>,
    pub place_uuid: Option<String>,
    /// The upstream record it is, as on `datalib_nodes`.
    pub upstream_entity_kind: Option<String>,
    pub upstream_id: Option<String>,
    pub upstream_account: Option<String>,
}

/// Where a row or container sits: its parent and the nearest container
/// above it of each role. The top of a source is all `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lineage {
    pub parent_uuid: Option<String>,
    pub read_uuid: Option<String>,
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
            read_uuid: if node.read_together {
                own()
            } else {
                self.read_uuid.clone()
            },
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
        owner_uuid: impl Into<String>,
        uuid: impl Into<String>,
        source_id: impl Into<String>,
        kind: crate::kinds::Kind,
    ) -> Self {
        DataNodeRow {
            owner_uuid: owner_uuid.into(),
            uuid: uuid.into(),
            source_id: source_id.into(),
            kind: kind.label().to_string(),
            name: None,
            search_key: kind.key().map(|k| k.as_str().to_string()),
            parent_uuid: None,
            sort_key: String::new(),
            read_together: false,
            is_place: false,
            read_uuid: None,
            place_uuid: None,
            upstream_entity_kind: None,
            upstream_id: None,
            upstream_account: None,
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

    pub fn read_together(mut self) -> Self {
        self.read_together = true;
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

    /// Filed under itself: a node a render emits on its own
    /// (`RenderCtx::emit_node`) rather than one a document carries.
    pub fn owning_itself(mut self) -> Self {
        self.owner_uuid = self.uuid.clone();
        self
    }

    /// Whether it is filed under itself: a document's own node, or one a
    /// render emits on its own, which no other document may carry.
    pub fn owns_itself(&self) -> bool {
        self.owner_uuid == self.uuid
    }

    pub fn under(mut self, at: &Lineage) -> Self {
        self.parent_uuid = at.parent_uuid.clone();
        self.read_uuid = at.read_uuid.clone();
        self.place_uuid = at.place_uuid.clone();
        self
    }

    /// The node `row` is, as its store holds it; `None` for a row that is
    /// no node.
    pub fn of_row(row: &DatalibNode) -> Option<Self> {
        Some(DataNodeRow {
            owner_uuid: row.owner_uuid.clone()?,
            uuid: row.uuid.clone(),
            source_id: row.source_id.clone().unwrap_or_default(),
            kind: row.kind.clone(),
            name: row.name.clone(),
            search_key: row.search_key.clone(),
            parent_uuid: row.parent_uuid.clone(),
            sort_key: row.sort_key.clone(),
            read_together: row.read_together,
            is_place: row.is_place,
            read_uuid: row.read_uuid.clone(),
            place_uuid: row.place_uuid.clone(),
            upstream_entity_kind: row.upstream_entity_kind.clone(),
            upstream_id: row.upstream_id.clone(),
            upstream_account: row.upstream_account.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container's children take it as parent, and as their nearest
    /// read-together or place container only when it has that role; a role
    /// it lacks passes down from above.
    #[test]
    fn lineage_passes_each_role_down_from_the_nearest_container_that_has_it() {
        let channel = DataNodeRow::new(
            "md",
            "channel",
            "s",
            crate::kinds::Kind::new("Slack Channel"),
        )
        .place();
        let in_channel = Lineage::top().below(&channel);
        let thread = DataNodeRow::new("md", "thread", "s", crate::kinds::Kind::new("Slack Thread"))
            .read_together()
            .under(&in_channel);
        assert_eq!(thread.parent_uuid.as_deref(), Some("channel"));
        assert_eq!(thread.place_uuid.as_deref(), Some("channel"));
        assert_eq!(thread.read_uuid, None);
        let in_thread = in_channel.below(&thread);
        assert_eq!(
            in_thread,
            Lineage {
                parent_uuid: Some("thread".into()),
                read_uuid: Some("thread".into()),
                place_uuid: Some("channel".into()),
            }
        );
    }
}
