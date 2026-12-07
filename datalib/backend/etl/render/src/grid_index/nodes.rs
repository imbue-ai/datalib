//! The row of a data node that is no row of a document: a channel, a
//! label, a project, most places. A node that is a row of the document
//! that holds it (a thread, a chat) is that row, built with
//! `DatalibNodeBuilder::node`. The rest get a row written from the node, in a
//! render store and in the grid index alike, so every node of the tree can
//! be found, linked and listed like any row. Such a row belongs to no
//! document (`document_uuid` is null), and goes when its owner stops
//! holding it.
//!
//! A node that owns itself (a folder, a label) gets its row with the
//! provider and label it was emitted with. A node a document holds gets
//! its row with the provider and label of the document's own row.

use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::diff_status::DiffStatus;
use datalib_schema::providers::Provider;

/// How the index derives a node's row. It is part of the grid index's
/// shape, as the terms' is, and an index in another shape is built again:
/// change it whenever what a node's row holds, or which nodes get a row,
/// changes.
pub(super) const NODES_SHAPE: &str = "6";

/// The row a node is shown as. A node has no author, no time and no text
/// of its own, so those stay empty; its name is its title.
pub(super) fn node_row(
    node: &DataNodeRow,
    provider: Provider,
    source_label: String,
) -> Option<DatalibNode> {
    let row = DatalibNode::builder()
        .node(node)
        .provider(provider)
        .source_label(source_label)
        .build()
        .ok()?;
    Some(DatalibNode {
        source_id: Some(node.source_id.clone()),
        ..row
    })
}

/// `row` as a diff group's container shows it: with how what lies under
/// it differs.
pub(super) fn differing(row: DatalibNode, status: Option<DiffStatus>) -> DatalibNode {
    DatalibNode {
        diff_status: status.map(|s| s.as_str().to_string()),
        ..row
    }
}
