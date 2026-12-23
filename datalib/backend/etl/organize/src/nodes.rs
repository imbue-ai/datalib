//! The two tables every source writes: its nodes, and what each is filed
//! under besides its parent.

use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;

use crate::table::{int, text, Row, Table};

pub static NODES: Table = Table {
    name: "nodes",
    key: "uuid",
    columns: &[
        text("kind"),
        text("name"),
        text("parent_uuid").indexed(),
        int("is_document"),
        int("is_place"),
        text("created_at"),
        text("author_handle"),
        text("entity_kind"),
        text("upstream_id"),
        text("raw_table"),
        text("raw_key"),
    ],
};

pub static FILINGS: Table = Table {
    name: "filings",
    key: "filing",
    columns: &[text("node_uuid").indexed(), text("under_uuid").indexed()],
};

/// A node: what it is and where it sits. It says nothing of what is above
/// it but its parent's uuid, so a parent that moves or is renamed changes
/// no row but its own.
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub uuid: String,
    pub kind: String,
    pub name: Option<String>,
    pub parent_uuid: Option<String>,
    pub is_document: bool,
    pub is_place: bool,
    pub created_at: Option<String>,
    pub author_handle: Option<String>,
    pub entity_kind: String,
    pub upstream_id: String,
    /// The raw row it is drawn from; none for one Datalib composes.
    pub raw: Option<(&'static str, String)>,
}

impl Node {
    pub fn new(id: &datalib_id::Identity, kind: Kind) -> Self {
        Node {
            uuid: id.uuid.clone(),
            kind: kind.label().to_string(),
            entity_kind: id.entity_kind.to_string(),
            upstream_id: id.natural_key.clone(),
            ..Node::default()
        }
    }

    /// The node a render crate describes the same thing by.
    pub fn of(node: &DataNodeRow) -> Self {
        Node {
            uuid: node.uuid.clone(),
            kind: node.kind.clone(),
            name: node.name.clone(),
            parent_uuid: node.parent_uuid.clone(),
            is_place: node.is_place,
            created_at: node.created_at.clone(),
            entity_kind: node.upstream_entity_kind.clone().unwrap_or_default(),
            upstream_id: node.upstream_id.clone().unwrap_or_default(),
            ..Node::default()
        }
    }

    pub fn row(self) -> Row {
        let flag = |on: bool| Some(i32::from(on).to_string());
        let (raw_table, raw_key) = self.raw.unzip();
        NODES
            .row(self.uuid)
            .set("kind", self.kind)
            .set("name", self.name)
            .set("parent_uuid", self.parent_uuid)
            .set("is_document", flag(self.is_document))
            .set("is_place", flag(self.is_place))
            .set("created_at", self.created_at)
            .set("author_handle", self.author_handle)
            .set("entity_kind", self.entity_kind)
            .set("upstream_id", self.upstream_id)
            .set("raw_table", raw_table.map(str::to_string))
            .set("raw_key", raw_key)
    }
}

/// `node_uuid` is also under `under_uuid`, as an email thread is under
/// each of its labels.
#[derive(Debug, Clone)]
pub struct Filing {
    pub node_uuid: String,
    pub under_uuid: String,
}

impl Filing {
    pub fn row(self) -> Row {
        FILINGS
            .row(format!("{}|{}", self.node_uuid, self.under_uuid))
            .set("node_uuid", self.node_uuid)
            .set("under_uuid", self.under_uuid)
    }
}
