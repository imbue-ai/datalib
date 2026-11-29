// What is said of each data node, filed under its owner: a document's own
// node under the document, a node a render emits on its own (a folder, a
// label) under itself, and, for a source that does not emit its
// containers yet, a copy of each container above a document under that
// document. The index step combines them into one row per node, `nodes`,
// which is what a reader reads.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// A node's accounts by its uuid, the newest found with one seek however
/// many documents name it. In the grid index alone, which combines them
/// into `nodes`.
pub const BY_UUID_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS data_nodes_by_uuid ON data_nodes (uuid, owner_uuid)";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "data_nodes", primary_key = "owner_uuid, uuid")]
pub struct DataNodeRow {
    /// The data node that owns this row: the document that carries it, or
    /// the node itself when it owns itself (`rendered_nodes`).
    #[col(sql = "VARCHAR(96)")]
    pub owner_uuid: String,
    #[col(sql = "VARCHAR(96)")]
    pub uuid: String,
    #[col(sql = "VARCHAR(128)")]
    pub source_id: String,
    /// What it is, for a person: "Slack channel", "Label", "Chat".
    #[col(sql = "VARCHAR(64)")]
    pub kind: String,
    #[col(sql = "TEXT")]
    pub name: Option<String>,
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
            crate::kinds::Kind::new("Slack channel"),
        )
        .place();
        let in_channel = Lineage::top().below(&channel);
        let thread = DataNodeRow::new("md", "thread", "s", crate::kinds::Kind::new("Slack thread"))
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
