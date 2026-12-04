// Every data node, one row each, under its one owner: a document's own
// node under the document, a node a render emits on its own (a folder, a
// label) under itself, and a node a document holds that is no document of
// its own (a Google Doc's comment) under that document. A node has one
// owner, so its uuid is the key: a store refuses a second owner of a node
// whoever writes it. A render store keeps its source's in `data_nodes`.
// The grid index keeps no such table: there a node is its `grid_rows` row,
// with the [`NODE_COLUMNS`] the index adds to that table, and every reader
// of the tree reads it there.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

use crate::grid_rows::GridRow;

/// The nodes each owner holds, which a document's rewrite deletes and a
/// render store reads back by. In a render store alone.
pub const BY_OWNER_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS data_nodes_by_owner ON data_nodes (owner_uuid)";

/// What the grid index's `grid_rows` holds beside a `GridRow`'s columns:
/// what a node is beyond its row. `owner_uuid` is null on a row that is no
/// node, and is what tells the two apart; the flags are 0 there.
pub const NODE_COLUMNS: &[(&str, &str)] = &[
    ("owner_uuid", "VARCHAR(96)"),
    ("search_key", "VARCHAR(32)"),
    ("read_together", "INTEGER NOT NULL DEFAULT 0"),
    ("is_place", "INTEGER NOT NULL DEFAULT 0"),
];

/// What the grid index writes in [`NODE_COLUMNS`] for one row: the default
/// for a row that is no node.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeFacts {
    pub owner_uuid: Option<String>,
    pub search_key: Option<String>,
    pub read_together: bool,
    pub is_place: bool,
}

/// The grid index's `grid_rows`: `grid_rows_ddl`, the table a render store
/// has too, with [`NODE_COLUMNS`] before its key.
pub fn with_node_columns(grid_rows_ddl: &str) -> String {
    const KEY: &str = "    PRIMARY KEY (uuid)";
    assert!(
        grid_rows_ddl.contains(KEY),
        "grid_rows' DDL has no `{KEY}` line to put the node columns before"
    );
    let columns: String = NODE_COLUMNS
        .iter()
        .map(|(name, sql)| format!("    {name} {sql},\n"))
        .collect();
    grid_rows_ddl.replacen(KEY, &format!("{columns}{KEY}"), 1)
}

/// The rows the grid index writes for nodes that are no row of a document
/// (a channel, a folder, a label), by owner: what a document's rewrite or
/// removal deletes them by, and how a pass lists the nodes that own
/// themselves. Only such rows have no document. Kept up on every write.
pub const NODE_ROWS_INDEX: &str = "CREATE INDEX IF NOT EXISTS grid_rows_node_rows \
     ON grid_rows (owner_uuid) WHERE document_uuid IS NULL";

/// What the tree is read by, made in the grid index alone: nothing asks a
/// render store for a place. A page of a level of places is one range of
/// `grid_rows_places`, read in order.
pub const TREE_INDEXES: &[&str] = &[
    // `source_id` last, so a source's top is read off the index too.
    "CREATE INDEX IF NOT EXISTS grid_rows_places \
     ON grid_rows (parent_uuid, sort_key, uuid, source_id) WHERE is_place = 1",
    "CREATE INDEX IF NOT EXISTS filings_by_under ON filings (under_uuid, node_uuid)",
];

/// What a key that walks down the tree (`channel:`, `subject:`,
/// `datalib_node_id:`) reads: the nodes of a name to start from, each
/// node's children, and the rows whose parent is one of them. In the grid
/// index alone.
pub const UNDER_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS grid_rows_nodes_by_name \
     ON grid_rows (name, search_key, uuid) WHERE owner_uuid IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS grid_rows_nodes_by_parent \
     ON grid_rows (parent_uuid, uuid) WHERE owner_uuid IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS grid_rows_by_parent \
     ON grid_rows (parent_uuid, touched_at_utc, is_document, uuid, source_id)",
];

/// What `at:<node>` reads a place's rows off, newest first and from the
/// index alone, as the indexes of the search's own keys are. In the grid
/// index alone.
pub const PLACE_INDEX: &str = "CREATE INDEX IF NOT EXISTS grid_rows_by_place \
     ON grid_rows (place_uuid, touched_at_utc, is_document, uuid, source_id)";

/// What `at:` reads a document's rows off, and the rows of every document
/// filed under a label, in the same way. In the grid index alone.
pub const IN_DOCUMENT_INDEX: &str = "CREATE INDEX IF NOT EXISTS grid_rows_in_document \
     ON grid_rows (document_uuid, touched_at_utc, is_document, uuid, source_id)";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "data_nodes", primary_key = "uuid")]
pub struct DataNodeRow {
    /// The data node that owns this row: the document that carries it, or
    /// the node itself when it owns itself (`rendered_nodes`).
    #[col(sql = "VARCHAR(96)")]
    pub owner_uuid: String,
    #[col(sql = "VARCHAR(96)")]
    pub uuid: String,
    #[col(sql = "VARCHAR(128)")]
    pub source_id: String,
    /// What it is, for a person: "Slack Channel", "Label", "Chat".
    #[col(sql = "VARCHAR(64)")]
    pub kind: String,
    #[col(sql = "TEXT")]
    pub name: Option<String>,
    /// The key that finds it by its name, from its kind
    /// (`crate::kinds::NodeKey`): `channel`. Null for most.
    #[col(sql = "VARCHAR(32)")]
    pub search_key: Option<String>,
    /// The container this one lives in; null at the top of its source.
    #[col(sql = "VARCHAR(96)")]
    pub parent_uuid: Option<String>,
    /// As `grid_rows.sort_key`: how it sorts among its siblings, `""`
    /// for no order, never null.
    #[col(sql = "VARCHAR(40)")]
    pub sort_key: String,
    /// Its children are read together: what a search groups by and the
    /// viewer opens.
    #[col(sql = "INTEGER")]
    pub read_together: bool,
    /// A person browses or filters by it.
    #[col(sql = "INTEGER")]
    pub is_place: bool,
    /// As on `grid_rows`: the nearest containers above this one of each
    /// role.
    #[col(sql = "VARCHAR(96)")]
    pub read_uuid: Option<String>,
    #[col(sql = "VARCHAR(96)")]
    pub place_uuid: Option<String>,
    /// The upstream record it is, as on `grid_rows`.
    #[col(sql = "VARCHAR(128)")]
    pub upstream_entity_kind: Option<String>,
    #[col(sql = "VARCHAR(128)")]
    pub upstream_id: Option<String>,
    #[col(sql = "VARCHAR(256)")]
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

    /// What the grid index writes for it beside its row.
    pub fn facts(&self) -> NodeFacts {
        NodeFacts {
            owner_uuid: Some(self.owner_uuid.clone()),
            search_key: self.search_key.clone(),
            read_together: self.read_together,
            is_place: self.is_place,
        }
    }

    /// The first column that this node and `row`, the row of its uuid in
    /// its document, give different values: its name, the node's value and
    /// the row's. The grid index keeps one row for both, so a store refuses
    /// a document where they differ. `None` when they agree.
    pub fn differs_from(&self, row: &GridRow) -> Option<Disagreement> {
        let pairs: [(&'static str, Option<&str>, Option<&str>); 9] = [
            ("kind", Some(&self.kind), Some(&row.kind)),
            ("name", self.name.as_deref(), row.name.as_deref()),
            (
                "parent_uuid",
                self.parent_uuid.as_deref(),
                row.parent_uuid.as_deref(),
            ),
            ("sort_key", Some(&self.sort_key), Some(&row.sort_key)),
            (
                "read_uuid",
                self.read_uuid.as_deref(),
                row.read_uuid.as_deref(),
            ),
            (
                "place_uuid",
                self.place_uuid.as_deref(),
                row.place_uuid.as_deref(),
            ),
            (
                "upstream_entity_kind",
                self.upstream_entity_kind.as_deref(),
                row.upstream_entity_kind.as_deref(),
            ),
            (
                "upstream_id",
                self.upstream_id.as_deref(),
                row.upstream_id.as_deref(),
            ),
            (
                "upstream_account",
                self.upstream_account.as_deref(),
                row.upstream_account.as_deref(),
            ),
        ];
        pairs
            .into_iter()
            .find(|(_, node, row)| node != row)
            .map(|(column, node, row)| Disagreement {
                column,
                node: node.map(str::to_string),
                row: row.map(str::to_string),
            })
    }
}

/// A column a node and its row give different values ([`DataNodeRow::differs_from`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disagreement {
    pub column: &'static str,
    pub node: Option<String>,
    pub row: Option<String>,
}

impl std::fmt::Display for Disagreement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "its node says {} = {:?} and its row {:?}",
            self.column, self.node, self.row
        )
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
