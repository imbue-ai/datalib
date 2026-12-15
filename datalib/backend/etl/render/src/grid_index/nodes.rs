//! The row of a data node that is no row of a document: a channel, a
//! label, a project, most places. A node that is a row of the document
//! that holds it (a thread, a chat) is that row, built with
//! `DatalibNodeBuilder::node`. The rest get a row written from the node, in a
//! render store and in the grid index alike, so every node of the tree can
//! be found, linked and listed like any row. Such a row belongs to no
//! document (`document_uuid` is null) and has the provider and label the
//! node was emitted with.

use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::diff_status::DiffStatus;
use datalib_schema::providers::Provider;

/// How the index derives a node's row. It is part of the grid index's
/// shape, as the terms' is, and an index in another shape is built again:
/// change it whenever what a node's row holds, or which nodes get a row,
/// changes.
pub(super) const NODES_SHAPE: &str = "9";

/// The row a node is shown as. A node has no author and no text of its
/// own, so those stay empty; its name is its title.
pub(super) fn node_row(
    node: &DataNodeRow,
    provider: Provider,
    source_label: String,
) -> Option<DatalibNode> {
    let mut row = DatalibNode::builder()
        .node(node)
        .created_at(node.created_at.clone())
        .modified_at(node.modified_at.clone())
        .provider(provider)
        .source_label(source_label)
        .build()
        .ok()?;
    crate::names::clean_row(&mut row);
    Some(DatalibNode {
        source_id: Some(node.source_id.clone()),
        ..row
    })
}

/// `row` as `store` files it. A renderer knows nothing above its source,
/// so a row at its source's top has no parent, and one with no place above
/// it in its source none; the grid index puts both under the source's data
/// node, a place, so a walk down from that node reaches every row of the
/// source.
pub(super) fn under_its_source(row: DatalibNode, store: super::Store) -> DatalibNode {
    let (super::Store::Index, Some(source)) = (store, &row.source_id) else {
        return row;
    };
    let data = || Some(datalib_uri::library::source_data_uuid(source));
    DatalibNode {
        parent_uuid: row.parent_uuid.clone().or_else(data),
        place_uuid: row.place_uuid.clone().or_else(data),
        ..row
    }
}

/// `row` as a diff group's container shows it: with how what lies under
/// it differs.
pub(super) fn differing(row: DatalibNode, status: Option<DiffStatus>) -> DatalibNode {
    DatalibNode {
        diff_status: status.map(|s| s.as_str().to_string()),
        ..row
    }
}
