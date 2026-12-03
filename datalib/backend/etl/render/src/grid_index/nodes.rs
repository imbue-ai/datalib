//! A grid row for every data node that has none of its own: a channel, a
//! label, a project, most places. A node that is also a document's row (a
//! thread, a chat) already has one and is left to that document. The rest
//! are written from the node's `data_nodes` row, so every node of the tree
//! can be found, linked and listed like any row. Such a row belongs to no
//! document (`document_uuid` is null), and goes when its node does.
//!
//! A node that owns itself (a folder, a label) gets its row when the index
//! applies it, with the provider and label its render store hands over.
//! A node a document holds gets its row here, with its owner's: only the
//! nodes a pass touched are looked at ([`super::WriteLock`] keeps them).

use anyhow::{Context, Result};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::diff_status::DiffStatus;
use datalib_schema::grid_rows::GridRow;
use datalib_schema::providers::Provider;

use super::WriteLock;
use datalib_sql::{sql, Sql};

/// How the index derives a node's row. It is part of the grid index's
/// shape, as the terms' is, and an index in another shape is built again:
/// change it whenever what a node's row holds, or which nodes get a row,
/// changes.
pub(super) const NODES_SHAPE: &str = "4";

/// How many nodes one statement reads, its uuids bound as one array.
const AT_ONCE: usize = 4_000;

/// The rows written for nodes of the JSON array `?` that are gone.
pub(super) const ORPHANED: Sql = sql!(
    "etl.render.grid.delete_orphaned_node_rows",
    "\
    DELETE FROM grid_rows \
    WHERE uuid IN (SELECT value FROM json_each(?)) \
      AND document_uuid IS NULL \
      AND NOT EXISTS (SELECT 1 FROM data_nodes n INDEXED BY sqlite_autoindex_data_nodes_1 \
                      WHERE n.uuid = grid_rows.uuid) \
    RETURNING uuid"
);

/// The nodes of the JSON array `?` that a document holds and no document
/// holds a row for, with the provider and label of their owner's document
/// row. A node that owns itself is left out: its row was written with it.
pub(super) const WITHOUT_A_ROW: Sql = sql!(
    "etl.render.grid.list_nodes_without_row",
    "\
    SELECT n.*, d.provider, d.source_label \
    FROM json_each(?) CROSS JOIN data_nodes n INDEXED BY sqlite_autoindex_data_nodes_1 \
       ON n.uuid = json_each.value \
    LEFT JOIN grid_rows d INDEXED BY grid_rows_by_document \
       ON d.is_document = 1 AND d.document_uuid = n.owner_uuid \
    WHERE n.owner_uuid != n.uuid \
      AND NOT EXISTS (SELECT 1 FROM grid_rows g \
                      WHERE g.uuid = n.uuid AND g.document_uuid IS NOT NULL)"
);

/// A node no document holds a row for. The source's facts are `None` when
/// its owner has no document row in the index.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub(super) struct Unrowed {
    #[sqlx(flatten)]
    pub node: DataNodeRow,
    pub provider: Option<String>,
    pub source_label: Option<String>,
}

/// The row a held node is shown as: [`node_row`] with its owner's facts.
/// `None` without them, or for a provider tag this build does not know,
/// which its owner's own rows could not have been written with either.
fn held_node_row(unrowed: &Unrowed) -> Option<GridRow> {
    let provider = Provider::parse(unrowed.provider.as_deref()?)?;
    node_row(&unrowed.node, provider, unrowed.source_label.clone()?)
}

/// The row a node is shown as. A node has no author and no time of its
/// own, so those stay empty; its name is its title.
pub(super) fn node_row(
    node: &DataNodeRow,
    provider: Provider,
    source_label: String,
) -> Option<GridRow> {
    let row = GridRow::builder()
        .uuid(node.uuid.clone())
        .provider(provider)
        .stored_kind(node.kind.clone())
        .source_label(source_label)
        .conversation_uuid(node.uuid.clone())
        .conversation_name(node.name.clone())
        .parent_uuid(node.parent_uuid.clone())
        .sort_key(Some(node.sort_key.clone()))
        .read_uuid(node.read_uuid.clone())
        .place_uuid(node.place_uuid.clone())
        .upstream_entity_kind(node.upstream_entity_kind.clone())
        .upstream_id(node.upstream_id.clone())
        .upstream_account(node.upstream_account.clone())
        .build()
        .ok()?;
    Some(GridRow {
        source_id: Some(node.source_id.clone()),
        ..row
    })
}

/// `row` as a diff group's container shows it: with how what lies under
/// it differs.
pub(super) fn differing(row: GridRow, status: Option<DiffStatus>) -> GridRow {
    GridRow {
        diff_status: status.map(|s| s.as_str().to_string()),
        ..row
    }
}

/// What [`rewrite_touched`] did to the touched nodes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rewritten {
    pub touched: usize,
    /// Touched nodes that have a row of their own here, and such rows
    /// dropped.
    pub rows_kept: usize,
    pub rows_dropped: usize,
}

/// For the nodes the transaction touched: delete the grid rows written for
/// those no owner holds any more, and write a grid row for each that has
/// none.
pub(super) async fn rewrite_touched(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    write_lock: &WriteLock,
) -> Result<Rewritten> {
    let touched = write_lock.take_touched_nodes();
    let mut rewritten = Rewritten {
        touched: touched.len(),
        ..Default::default()
    };
    for some in touched.chunks(AT_ONCE) {
        let set = serde_json::to_string(some)?;
        let dropped: Vec<String> = ORPHANED
            .query_scalar()
            .bind(&set)
            .fetch_all(&mut **conn)
            .await
            .context("drop the node rows no document carries")?;
        rewritten.rows_dropped += dropped.len();
        write_lock.note_changed(dropped);
        let unrowed: Vec<Unrowed> = WITHOUT_A_ROW
            .query_as()
            .bind(&set)
            .fetch_all(&mut **conn)
            .await
            .context("read the nodes that have no row")?;
        let mut rows = Vec::with_capacity(unrowed.len());
        for node in &unrowed {
            let Some(row) = held_node_row(node) else {
                tracing::warn!(
                    node = %node.node.uuid,
                    provider = node.provider.as_deref().unwrap_or("none"),
                    "a node whose owner has no document row, or names a provider \
                     this build does not know; its own row is left as it was"
                );
                continue;
            };
            rows.push(row);
        }
        super::page::write_grid_rows(conn, write_lock, &rows).await?;
        rewritten.rows_kept += rows.len();
    }
    Ok(rewritten)
}
