//! Writing a page of documents into a store that holds documents, a render
//! store or the grid index: every check over the whole page first, then
//! each table's rows in a few statements rather than one a row. The page is
//! written as if its documents were written one after another, in order;
//! `apply_one` writes a page of one.

use std::collections::{HashMap, HashSet};

use anyhow::{bail, Context, Result};
use datalib_etl::bulk::BulkUpsertable;
use datalib_schema::grid_rows::GridRow;
use datalib_schema::providers::Provider;
use datalib_sql::values::fetch as values;
use datalib_sql::{sql, sql_id, Sql};
use sqlx::{Row, SqliteConnection};

use datalib_schema::data_nodes::{DataNodeRow, NodeFacts, NODE_COLUMNS};
use datalib_schema::rendered_nodes::RenderedNodeRow;

use super::{
    contact_records, delete_document_rows, document_row, first_repeated, misfiled, NodeRows,
    RenderedDocument, RenderedNode, Store, WriteLock, RENDERER_VERSION,
};

/// Write `page`, replacing what the store held for each of its documents.
/// A document named twice is written twice, the later over the earlier.
/// Returns how many grid rows the page holds.
pub(super) async fn apply_page(write_lock: &WriteLock, page: &[RenderedDocument]) -> Result<usize> {
    let cleaned: Vec<_> = page.iter().map(crate::names::cleaned).collect();
    let mut rows = 0;
    let mut run: Vec<&RenderedDocument> = Vec::new();
    let mut in_run: HashSet<&str> = HashSet::new();
    for md in cleaned.iter().map(|md| &**md) {
        if !in_run.insert(md.document_uuid.as_str()) {
            rows += apply_run(write_lock, &run).await?;
            run.clear();
            in_run = HashSet::from([md.document_uuid.as_str()]);
        }
        run.push(md);
    }
    rows += apply_run(write_lock, &run).await?;
    Ok(rows)
}

/// Write `nodes`, each replacing whatever the store held under its uuid: a
/// node's earlier self, or the document that uuid was, whose rows go. A
/// render store keeps each node's `data_nodes` and `rendered_nodes` rows;
/// the index writes its grid row instead, from the provider and label that
/// row gave.
pub(super) async fn apply_nodes(write_lock: &WriteLock, nodes: &[RenderedNode]) -> Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    let mut owners: Vec<String> = Vec::with_capacity(nodes.len());
    for n in nodes {
        if n.node.source_id.is_empty() {
            bail!("node {} names no source", n.uuid());
        }
        if n.node.owner_uuid != n.node.uuid {
            bail!(
                "node {} is filed under {}, not under itself",
                n.uuid(),
                n.node.owner_uuid
            );
        }
        owners.push(n.uuid().to_string());
    }
    if let Some(twice) = first_repeated(&owners.iter().map(String::as_str).collect::<Vec<_>>()) {
        bail!("node {twice} was emitted twice in one page");
    }
    let store = write_lock.store();
    let mut guard = write_lock.acquire().await?;
    let pool_conn = guard.conn();
    delete_document_rows(pool_conn, store, &owners, NodeRows::Keep)
        .await?
        .note(write_lock);
    let conn: &mut SqliteConnection = pool_conn;
    if store == Store::Index {
        let rows = nodes
            .iter()
            .map(|n| {
                let row = super::nodes::node_row(&n.node, n.provider, n.source_label.clone())
                    .with_context(|| format!("node {} makes no grid row", n.uuid()))?;
                Ok(Written {
                    row: super::nodes::differing(row, n.diff_status),
                    node: n.node.facts(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        one_owner_of_each_row(conn, &rows).await?;
        return write_grid_rows(conn, write_lock, &rows).await;
    }
    let data_nodes: Vec<&DataNodeRow> = nodes.iter().map(|n| &n.node).collect();
    insert_data_nodes(conn, &data_nodes).await?;
    let rows: Vec<RenderedNodeRow> = nodes.iter().map(RenderedNode::row).collect();
    values(
        conn,
        sql_id!("etl.render.grid.insert_rendered_nodes"),
        "INSERT INTO rendered_nodes \
         (uuid, source_id, provider, source_label, renderer_version, render_unit_key, \
          diff_status)",
        7,
        "",
        &rows,
        |q, r| {
            q.bind(&r.uuid)
                .bind(&r.source_id)
                .bind(&r.provider)
                .bind(&r.source_label)
                .bind(&r.renderer_version)
                .bind(&r.render_unit_key)
                .bind(&r.diff_status)
        },
    )
    .await
    .context("insert rendered nodes")?;
    Ok(())
}

/// What a run of documents, each named once, writes: the checks every
/// document has to pass, made before anything is written.
struct Checked<'a> {
    /// Documents that end with no rows: absent, and their rows are deleted.
    empty: Vec<String>,
    kept: Vec<&'a RenderedDocument>,
}

fn check<'a>(run: &[&'a RenderedDocument]) -> Result<Checked<'a>> {
    let mut checked = Checked {
        empty: Vec::new(),
        kept: Vec::new(),
    };
    let mut holder: HashMap<&str, &str> = HashMap::new();
    let mut node_owner: HashMap<&str, &str> = HashMap::new();
    for md in run.iter().copied() {
        if md.rows.is_empty() {
            checked.empty.push(md.document_uuid.clone());
            continue;
        }
        document_row(&md.rows, &md.document_uuid)?;
        if let Some(why) = misfiled(md) {
            bail!("{why}");
        }
        let uuids: Vec<&str> = md.rows.iter().map(|r| r.uuid.as_str()).collect();
        if let Some(twice) = first_repeated(&uuids) {
            bail!(
                "document {}: two of its rows have the uuid {twice}",
                md.document_uuid
            );
        }
        for uuid in uuids {
            if let Some(other) = holder.insert(uuid, &md.document_uuid) {
                bail!(
                    "documents {other} and {} both hold a row with the uuid {uuid}; \
                     two documents minted one id",
                    md.document_uuid
                );
            }
        }
        for node in &md.data_nodes {
            if node.owner_uuid != md.document_uuid {
                bail!(
                    "document {} carries container {} under document {}",
                    md.document_uuid,
                    node.uuid,
                    node.owner_uuid
                );
            }
            if let Some(other) = node_owner.insert(&node.uuid, &node.owner_uuid) {
                bail!("{}", two_owners(&node.uuid, other, &node.owner_uuid));
            }
            if let Some(why) = node_differs_from_its_row(md, node) {
                bail!("{why}");
            }
        }
        if let Some(f) = md.filings.iter().find(|f| f.owner_uuid != md.document_uuid) {
            bail!(
                "document {} carries a filing of {} under document {}",
                md.document_uuid,
                f.node_uuid,
                f.owner_uuid
            );
        }
        checked.kept.push(md);
    }
    Ok(checked)
}

/// Why `node`, which `md` holds, cannot be written: `md` has a row of the
/// same uuid that says something else of it. The grid index keeps a node
/// and its row as one row, so they must agree on every column both have.
/// `None` when it has no such row, or they agree.
pub(crate) fn node_differs_from_its_row(
    md: &RenderedDocument,
    node: &DataNodeRow,
) -> Option<String> {
    let row = md.rows.iter().find(|r| r.uuid == node.uuid)?;
    let disagreement = if node.source_id != md.source_id {
        format!(
            "its node says source_id = {:?} and its document {:?}",
            node.source_id, md.source_id
        )
    } else {
        node.differs_from(row)?.to_string()
    };
    Some(format!(
        "document {}: row {} is also a node the document holds, and {disagreement}; \
         a node and its row are one row of the grid index, so they must agree",
        md.document_uuid, node.uuid
    ))
}

async fn apply_run(write_lock: &WriteLock, run: &[&RenderedDocument]) -> Result<usize> {
    if run.is_empty() {
        return Ok(0);
    }
    let checked = check(run)?;
    let store = write_lock.store();
    // Inside `begin_transaction` every guard hands back the same
    // connection, so the page joins the batch; otherwise it auto-commits
    // statement by statement, as a single document does.
    let mut guard = write_lock.acquire().await?;
    let pool_conn = guard.conn();
    if !checked.empty.is_empty() {
        delete_document_rows(pool_conn, store, &checked.empty, NodeRows::Delete)
            .await?
            .note(write_lock);
        for document in &checked.empty {
            tracing::info!(%document, "this document has no rows left; dropped it");
        }
    }
    let kept = &checked.kept;
    if kept.is_empty() {
        return Ok(0);
    }
    let conn: &mut SqliteConnection = pool_conn;
    let documents = serde_json::to_string(
        &kept
            .iter()
            .map(|md| md.document_uuid.as_str())
            .collect::<Vec<_>>(),
    )?;

    put_grid_rows(conn, write_lock, kept, &documents).await?;
    put_edges(conn, kept, &documents).await?;
    if store == Store::Render {
        put_nodes(conn, kept, &documents).await?;
    }
    put_filings(conn, kept, &documents).await?;
    put_contacts(conn, store, kept, &documents).await?;
    put_photos(conn, kept, &documents).await?;
    put_documents(conn, store, kept, &documents).await?;
    for md in kept {
        write_lock.note_written(&md.document_uuid);
    }
    Ok(kept.iter().map(|md| md.rows.len()).sum())
}

/// One grid row as a store writes it, and in the grid index what a node is
/// beyond its row: the default for a row that is no node.
pub(super) struct Written {
    pub row: GridRow,
    pub node: NodeFacts,
}

/// What the grid index writes for each document: its rows, a row that is
/// one of its nodes with that node's facts, and a row of its own for each
/// node it holds that is none of its rows. A render store writes its rows
/// alone, and keeps its nodes in `data_nodes`.
fn rows_written(store: Store, md: &RenderedDocument) -> Result<Vec<Written>> {
    let nodes: HashMap<&str, &DataNodeRow> = match store {
        Store::Index => md.data_nodes.iter().map(|n| (n.uuid.as_str(), n)).collect(),
        Store::Render => HashMap::new(),
    };
    let mut out: Vec<Written> = md
        .rows
        .iter()
        .map(|row| Written {
            row: GridRow {
                source_id: Some(md.source_id.clone()),
                ..row.clone()
            },
            node: nodes
                .get(row.uuid.as_str())
                .map(|n| n.facts())
                .unwrap_or_default(),
        })
        .collect();
    if store == Store::Render {
        return Ok(out);
    }
    let own = document_row(&md.rows, &md.document_uuid)?;
    let provider = Provider::parse(&own.provider).with_context(|| {
        format!(
            "document {} names a provider this build does not know: {}",
            md.document_uuid, own.provider
        )
    })?;
    let in_rows: HashSet<&str> = md.rows.iter().map(|r| r.uuid.as_str()).collect();
    for node in md
        .data_nodes
        .iter()
        .filter(|n| !in_rows.contains(n.uuid.as_str()))
    {
        let row = super::nodes::node_row(node, provider, own.source_label.clone())
            .with_context(|| format!("node {} makes no grid row", node.uuid))?;
        out.push(Written {
            row,
            node: node.facts(),
        });
    }
    Ok(out)
}

/// The rows the grid index wrote for nodes the documents of the JSON
/// array `?1` held and no longer hold, of the `[owner, node]` pairs `?2`
/// they hold now.
const DELETE_DROPPED_NODE_ROWS: Sql = sql!(
    "etl.render.grid.delete_node_rows_documents_dropped",
    "DELETE FROM grid_rows INDEXED BY grid_rows_node_rows \
      WHERE document_uuid IS NULL \
        AND owner_uuid IN (SELECT value FROM json_each(?1)) \
        AND (owner_uuid, uuid) NOT IN (SELECT value ->> 0, value ->> 1 FROM json_each(?2)) \
     RETURNING uuid"
);

/// Of the `[node, owner]` pairs `?`, each node the index holds under
/// another owner, with that owner.
pub(super) const FIND_OTHER_OWNERS: Sql = sql!(
    "etl.render.grid.find_other_owners_of_node_rows",
    "SELECT g.uuid, g.owner_uuid, json_each.value ->> 1 FROM json_each(?) \
     CROSS JOIN grid_rows g INDEXED BY sqlite_autoindex_grid_rows_1 \
        ON g.uuid = json_each.value ->> 0 \
     WHERE g.owner_uuid IS NOT NULL AND g.owner_uuid != json_each.value ->> 1"
);

/// Every statement the grid index runs to write or drop a node's row,
/// which a test holds to reading by uuid or by owner.
#[cfg(test)]
pub(super) const NODE_ROW_STATEMENTS: &[Sql] = &[
    DELETE_DROPPED_NODE_ROWS,
    FIND_OTHER_OWNERS,
    super::DELETE_NODE_ROWS,
];

/// Each document's rows: only the rows it no longer has are deleted, the
/// rest are written where they differ, and one that did not change is not
/// written at all. A uuid another document holds is decided by who wrote
/// that document: one an earlier run wrote means the row moved (a message
/// re-bucketed into another period, a chat whose document id is minted
/// from a name that changed), and this document takes it over; one this
/// run wrote means two documents minted one id, which fails.
async fn put_grid_rows(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    let store = write_lock.store();
    let mut rows: Vec<Written> = Vec::new();
    for md in kept {
        rows.extend(rows_written(store, md)?);
    }
    let held: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|w| Some((w.row.document_uuid.as_deref()?, w.row.uuid.as_str())))
        .collect();
    let gone: Vec<String> = sql!(
        "etl.render.grid.delete_rows_documents_dropped",
        "DELETE FROM grid_rows INDEXED BY grid_rows_by_document \
          WHERE document_uuid IN (SELECT DISTINCT value ->> 0 FROM json_each(?1)) \
            AND (document_uuid, uuid) NOT IN \
                (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
         RETURNING uuid"
    )
    .query_scalar()
    .bind(serde_json::to_string(&held)?)
    .fetch_all(&mut *conn)
    .await
    .context("delete the rows these documents no longer have")?;
    write_lock.note_gone(gone);
    if store == Store::Index {
        let node_rows: Vec<(&str, &str)> = rows
            .iter()
            .filter(|w| w.row.document_uuid.is_none())
            .filter_map(|w| Some((w.node.owner_uuid.as_deref()?, w.row.uuid.as_str())))
            .collect();
        let gone: Vec<String> = DELETE_DROPPED_NODE_ROWS
            .query_scalar()
            .bind(documents)
            .bind(serde_json::to_string(&node_rows)?)
            .fetch_all(&mut *conn)
            .await
            .context("delete the rows of the nodes these documents no longer hold")?;
        write_lock.note_gone(gone);
        one_owner_of_each_row(conn, &rows).await?;
    }
    write_grid_rows(conn, write_lock, &rows).await
}

/// Refuses `rows` when one is a node the index already holds under another
/// owner: a node has one owner. Their owners' earlier rows are already
/// gone, so a row still held under another owner is that owner's.
async fn one_owner_of_each_row(conn: &mut SqliteConnection, rows: &[Written]) -> Result<()> {
    let owned: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|w| Some((w.row.uuid.as_str(), w.node.owner_uuid.as_deref()?)))
        .collect();
    if owned.is_empty() {
        return Ok(());
    }
    let held: Vec<(String, String, String)> = FIND_OTHER_OWNERS
        .query_as()
        .bind(serde_json::to_string(&owned)?)
        .fetch_all(&mut *conn)
        .await
        .context("find the owners of the nodes being written")?;
    if let Some((uuid, held_by, incoming)) = held.first() {
        bail!("{}", two_owners(uuid, held_by, incoming));
    }
    Ok(())
}

/// Writes `rows`, each where it differs from what the store holds, and
/// decides a uuid another document holds by who wrote that document (see
/// [`put_grid_rows`]). The uuids in `rows` are distinct.
pub(super) async fn write_grid_rows(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    rows: &[Written],
) -> Result<()> {
    let store = write_lock.store();
    let statement = GridRowsStatement::of(store);
    let written: HashSet<String> = values(
        conn,
        sql_id!("etl.render.grid.upsert_grid_rows"),
        statement.head(),
        statement.columns(),
        statement.tail(),
        rows,
        |q, w| statement.bind(q, w),
    )
    .await
    .context("write grid rows")?
    .iter()
    .map(|r| r.try_get::<String, _>(0))
    .collect::<Result<_, _>>()?;
    let unwritten: Vec<&Written> = rows
        .iter()
        .filter(|w| !written.contains(&w.row.uuid))
        .collect();
    write_lock.note_changed(written);
    if unwritten.is_empty() {
        return Ok(());
    }

    // Nothing written: the row is here unchanged, or another document
    // holds its uuid.
    let owners: HashMap<String, (String, String)> = sql!(
        "etl.render.grid.find_grid_row_owners",
        "SELECT uuid, provider, IFNULL(document_uuid, '') FROM grid_rows \
          WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as::<(String, String, String)>()
    .bind(serde_json::to_string(
        &unwritten
            .iter()
            .map(|w| w.row.uuid.as_str())
            .collect::<Vec<_>>(),
    )?)
    .fetch_all(&mut *conn)
    .await
    .context("find who holds the rows not written")?
    .into_iter()
    .map(|(uuid, provider, md)| (uuid, (provider, md)))
    .collect();
    let mut moved: Vec<&Written> = Vec::new();
    for w in unwritten {
        let row = &w.row;
        let incoming = row.document_uuid.as_deref().unwrap_or("");
        let Some((provider, md)) = owners.get(&row.uuid) else {
            bail!("grid_row {} was neither written nor held", row.uuid);
        };
        if md == incoming {
            continue;
        }
        if md.is_empty() || incoming.is_empty() {
            let document = if md.is_empty() { incoming } else { md.as_str() };
            bail!(
                "grid_row {} is document {document}'s row and a node another document \
                 holds; a node is the row of the document that holds it, or of no \
                 document",
                row.uuid,
            );
        }
        if *provider != row.provider || write_lock.written_this_run(md) {
            bail!(
                "insert grid_row {}: an existing {provider} row already holds that \
                 uuid (markdown {md}, written this run); the incoming row is a {} \
                 from markdown {}",
                row.uuid,
                row.provider,
                row.document_uuid.as_deref().unwrap_or("<none>"),
            );
        }
        tracing::info!(uuid = %row.uuid, from = %md, to = incoming, "grid_row moved to another document");
        moved.push(w);
    }
    if moved.is_empty() {
        return Ok(());
    }
    let moved_uuids: Vec<String> = moved.iter().map(|w| w.row.uuid.clone()).collect();
    sql!(
        "etl.render.grid.delete_moved_grid_rows",
        "DELETE FROM grid_rows WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(&moved_uuids)?)
    .execute(&mut *conn)
    .await
    .context("release the moved grid rows")?;
    values(
        conn,
        sql_id!("etl.render.grid.insert_moved_grid_rows"),
        statement.head(),
        statement.columns(),
        "",
        &moved,
        |q, w| statement.bind(q, w),
    )
    .await
    .context("insert the moved grid rows")?;
    write_lock.note_gone(moved_uuids);
    Ok(())
}

/// The columns a store's `grid_rows` is written with: a `GridRow`'s, and in
/// the grid index [`NODE_COLUMNS`] after them.
#[derive(Clone, Copy)]
struct GridRowsStatement {
    store: Store,
}

impl GridRowsStatement {
    fn of(store: Store) -> Self {
        GridRowsStatement { store }
    }

    fn column_names(self) -> Vec<&'static str> {
        let mut columns = vec![GridRow::ID_COLUMN];
        columns.extend(GridRow::TYPED_COLUMNS);
        if self.store == Store::Index {
            columns.extend(NODE_COLUMNS.iter().map(|(name, _)| *name));
        }
        columns
    }

    fn columns(self) -> usize {
        self.column_names().len()
    }

    fn head(self) -> &'static str {
        static RENDER: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| GridRowsStatement::of(Store::Render).make_head());
        static INDEX: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| GridRowsStatement::of(Store::Index).make_head());
        match self.store {
            Store::Render => &RENDER,
            Store::Index => &INDEX,
        }
    }

    fn make_head(self) -> String {
        format!(
            "INSERT INTO {} ({})",
            GridRow::TABLE,
            self.column_names().join(", ")
        )
    }

    /// On a uuid its own document already holds, rewrite the row only where
    /// it differs: an unchanged row then costs no index write and, in the
    /// grid index, no new search terms. What it returns is what changed.
    fn tail(self) -> &'static str {
        static RENDER: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| GridRowsStatement::of(Store::Render).make_tail());
        static INDEX: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| GridRowsStatement::of(Store::Index).make_tail());
        match self.store {
            Store::Render => &RENDER,
            Store::Index => &INDEX,
        }
    }

    fn make_tail(self) -> String {
        let names = self.column_names();
        let columns = &names[1..];
        let list = |prefix: &str| -> String {
            columns
                .iter()
                .map(|c| format!("{prefix}{c}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let set: Vec<String> = columns
            .iter()
            .map(|c| format!("{c} = excluded.{c}"))
            .collect();
        format!(
            "ON CONFLICT ({id}) DO UPDATE SET {} \
             WHERE {table}.document_uuid IS excluded.document_uuid AND ({}) IS NOT ({}) \
             RETURNING {id}",
            set.join(", "),
            list(&format!("{}.", GridRow::TABLE)),
            list("excluded."),
            id = GridRow::ID_COLUMN,
            table = GridRow::TABLE,
        )
    }

    fn bind<'q>(
        self,
        q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
        w: &'q Written,
    ) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
        let q = w.row.bind_into(q);
        match self.store {
            Store::Render => q,
            Store::Index => q
                .bind(&w.node.owner_uuid)
                .bind(&w.node.search_key)
                .bind(w.node.read_together)
                .bind(w.node.is_place),
        }
    }
}

/// Each document owns the edges whose `src_document_uuid` it is, so a
/// re-render replaces its outgoing set. Incoming edges belong to the other
/// document and stay.
async fn put_edges(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    sql!(
        "etl.render.grid.delete_edges_of_page",
        "DELETE FROM edges WHERE src_document_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(documents)
    .execute(&mut *conn)
    .await
    .context("delete prior edges")?;
    let edges: Vec<_> = kept.iter().flat_map(|md| &md.edges).collect();
    values(
        conn,
        sql_id!("etl.render.grid.insert_edges"),
        "INSERT INTO edges (edge_uuid, src_document_uuid, src_anchor_uuid, dst_document_uuid, \
         dst_anchor_uuid, label, kind)",
        7,
        "",
        &edges,
        |q, e| {
            q.bind(&e.edge_uuid)
                .bind(&e.src_document_uuid)
                .bind(&e.src_anchor_uuid)
                .bind(&e.dst_document_uuid)
                .bind(&e.dst_anchor_uuid)
                .bind(&e.label)
                .bind(e.kind)
        },
    )
    .await
    .context("insert edges")?;
    Ok(())
}

/// A render store's containers each document's rows live in, under the
/// document.
async fn put_nodes(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    sql!(
        "etl.render.store.delete_nodes_of_page",
        "DELETE FROM data_nodes INDEXED BY data_nodes_by_owner \
         WHERE owner_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(documents)
    .execute(&mut *conn)
    .await
    .context("delete prior containers")?;
    let nodes: Vec<_> = kept.iter().flat_map(|md| &md.data_nodes).collect();
    insert_data_nodes(conn, &nodes).await
}

async fn insert_data_nodes(conn: &mut SqliteConnection, nodes: &[&DataNodeRow]) -> Result<()> {
    one_owner_each(conn, nodes).await?;
    values(
        conn,
        sql_id!("etl.render.store.insert_data_nodes"),
        "INSERT INTO data_nodes \
         (owner_uuid, uuid, source_id, kind, name, search_key, parent_uuid, sort_key, \
          read_together, is_place, read_uuid, place_uuid, upstream_entity_kind, upstream_id, \
          upstream_account)",
        15,
        "",
        nodes,
        |q, n| {
            q.bind(&n.owner_uuid)
                .bind(&n.uuid)
                .bind(&n.source_id)
                .bind(&n.kind)
                .bind(&n.name)
                .bind(&n.search_key)
                .bind(&n.parent_uuid)
                .bind(&n.sort_key)
                .bind(n.read_together)
                .bind(n.is_place)
                .bind(&n.read_uuid)
                .bind(&n.place_uuid)
                .bind(&n.upstream_entity_kind)
                .bind(&n.upstream_id)
                .bind(&n.upstream_account)
        },
    )
    .await
    .context("insert data nodes")?;
    Ok(())
}

/// Refuses `nodes` unless each is told of once: a node has one owner,
/// and an owner tells of it once. Their owners' earlier rows are already
/// gone, so a row of one of them still in the store is another owner's.
/// The key would refuse it too; this names both owners.
async fn one_owner_each(conn: &mut SqliteConnection, nodes: &[&DataNodeRow]) -> Result<()> {
    let mut owner_of: HashMap<&str, &str> = HashMap::with_capacity(nodes.len());
    for n in nodes {
        if let Some(other) = owner_of.insert(&n.uuid, &n.owner_uuid) {
            bail!("{}", two_owners(&n.uuid, other, &n.owner_uuid));
        }
    }
    if nodes.is_empty() {
        return Ok(());
    }
    let uuids = serde_json::to_string(&owner_of.keys().collect::<Vec<_>>())?;
    let held: Vec<(String, String)> = sql!(
        "etl.render.store.find_owners_of_nodes",
        "SELECT d.uuid, d.owner_uuid FROM json_each(?) \
         CROSS JOIN data_nodes d INDEXED BY sqlite_autoindex_data_nodes_1 \
            ON d.uuid = json_each.value"
    )
    .query_as()
    .bind(&uuids)
    .fetch_all(&mut *conn)
    .await
    .context("find the owners of the nodes being written")?;
    if let Some((uuid, held_by)) = held.first() {
        bail!("{}", two_owners(uuid, held_by, owner_of[uuid.as_str()]));
    }
    Ok(())
}

/// The error a node told of twice is refused with.
pub(super) fn two_owners(node: &str, first: &str, second: &str) -> String {
    if first == second {
        format!("{first} tells of node {node} twice; an owner tells of each of its nodes once")
    } else {
        format!(
            "node {node} is told of by both {first} and {second}; a node has one owner: \
             the document it is in, or itself"
        )
    }
}

async fn put_filings(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    sql!(
        "etl.render.grid.delete_filings_of_page",
        "DELETE FROM filings WHERE owner_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(documents)
    .execute(&mut *conn)
    .await
    .context("delete prior filings")?;
    let filings: Vec<_> = kept.iter().flat_map(|md| &md.filings).collect();
    values(
        conn,
        sql_id!("etl.render.grid.insert_filings"),
        "INSERT OR IGNORE INTO filings (owner_uuid, node_uuid, under_uuid)",
        3,
        "",
        &filings,
        |q, f| q.bind(&f.owner_uuid).bind(&f.node_uuid).bind(&f.under_uuid),
    )
    .await
    .context("insert filings")?;
    Ok(())
}

/// The people each document carries. A render store keeps each one's
/// whole record under the document, two accounts of one person in one
/// document being one row, the later winning; the grid index keeps a
/// record once (`contact_records`).
async fn put_contacts(
    conn: &mut SqliteConnection,
    store: Store,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    let carried: Vec<(&str, &datalib_contact_schema::NormalizedContact)> = kept
        .iter()
        .flat_map(|md| md.contacts.iter().map(|c| (md.document_uuid.as_str(), c)))
        .collect();
    replace_contacts(conn, store, documents, &carried).await
}

/// The people the documents in the JSON array `documents` carry, replaced
/// by `carried`, `(document_uuid, contact)`.
pub(super) async fn replace_contacts(
    conn: &mut SqliteConnection,
    store: Store,
    documents: &str,
    carried: &[(&str, &datalib_contact_schema::NormalizedContact)],
) -> Result<()> {
    for sql in store.delete_contacts() {
        sql.query()
            .bind(documents)
            .execute(&mut *conn)
            .await
            .context("delete prior source contacts")?;
    }
    if carried.is_empty() {
        return Ok(());
    }
    match store {
        Store::Index => contact_records::insert_page(conn, carried).await,
        Store::Render => put_source_contacts(conn, carried).await,
    }
}

async fn put_source_contacts(
    conn: &mut SqliteConnection,
    carried: &[(&str, &datalib_contact_schema::NormalizedContact)],
) -> Result<()> {
    let records = carried
        .iter()
        .map(|(md, c)| {
            let json = serde_json::to_string(c).context("serialize a source contact")?;
            Ok((*md, *c, json))
        })
        .collect::<Result<Vec<_>>>()?;
    values(
        conn,
        sql_id!("etl.render.grid.upsert_source_contacts"),
        "INSERT OR REPLACE INTO source_contacts \
         (document_uuid, contact_key, source_id, name, contact_json)",
        5,
        "",
        &records,
        |q, (md, c, json)| {
            q.bind(*md)
                .bind(&c.key)
                .bind(&c.source_id)
                .bind(c.name())
                .bind(json)
        },
    )
    .await
    .context("insert source contacts")?;
    let handles: Vec<(&str, &str, &str)> = carried
        .iter()
        .flat_map(|(md, c)| {
            c.handles
                .iter()
                .filter_map(|h| h.handle.as_ref())
                .map(move |h| (*md, c.key.as_str(), h.as_str()))
        })
        .collect();
    values(
        conn,
        sql_id!("etl.render.grid.insert_source_contact_handles"),
        "INSERT OR IGNORE INTO source_contact_handles (document_uuid, contact_key, handle)",
        3,
        "",
        &handles,
        |q, (md, key, handle)| q.bind(*md).bind(*key).bind(*handle),
    )
    .await
    .context("insert source contact handles")?;
    Ok(())
}

async fn put_photos(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    sql!(
        "etl.render.grid.delete_photos_of_page",
        "DELETE FROM source_photos WHERE document_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(documents)
    .execute(&mut *conn)
    .await
    .context("delete prior source photos")?;
    let photos = kept
        .iter()
        .flat_map(|md| md.photos.iter().map(|p| (md.document_uuid.as_str(), p)))
        .map(|(md, p)| {
            let json = serde_json::to_string(p).context("serialize a source photo")?;
            Ok((md, p, json))
        })
        .collect::<Result<Vec<_>>>()?;
    values(
        conn,
        sql_id!("etl.render.grid.upsert_source_photos"),
        "INSERT OR REPLACE INTO source_photos (document_uuid, photo_uuid, source_id, photo_json)",
        4,
        "",
        &photos,
        |q, (md, p, json)| q.bind(*md).bind(&p.uuid).bind(&p.source_id).bind(json),
    )
    .await
    .context("insert source photos")?;
    Ok(())
}

/// Each document's `documents` row. What the grid shows of a document is
/// on its document row, which [`check`] made sure it has.
async fn put_documents(
    conn: &mut SqliteConnection,
    store: Store,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    sql!(
        "etl.render.grid.delete_documents_of_page",
        "DELETE FROM documents WHERE document_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(documents)
    .execute(&mut *conn)
    .await
    .context("delete prior documents rows")?;
    for sql in store.delete_node_owners() {
        sql.query()
            .bind(documents)
            .execute(&mut *conn)
            .await
            .context("delete the nodes these documents now are")?;
    }
    let rows = kept
        .iter()
        .map(|md| {
            let text_hash_blake3 = if md.sections.is_empty() {
                md.text_hash_blake3.clone()
            } else {
                Some(crate::section::text_hash_blake3(&md.sections))
            };
            DocumentsRow {
                md,
                version: format!("{RENDERER_VERSION}.{}", md.render_version),
                text_hash_blake3,
                front: (!md.front.is_empty()).then(|| md.front.to_json()),
            }
        })
        .collect::<Vec<_>>();
    values(
        conn,
        sql_id!("etl.render.grid.insert_documents_rows"),
        "INSERT INTO documents \
         (document_uuid, source_id, upstream_cursor, renderer_version, render_unit_key, \
          text_hash_blake3, front)",
        7,
        "",
        &rows,
        |q, r| {
            q.bind(&r.md.document_uuid)
                .bind(&r.md.source_id)
                .bind(r.md.upstream_cursor.as_deref())
                .bind(&r.version)
                .bind(&r.md.render_unit_key)
                .bind(&r.text_hash_blake3)
                .bind(&r.front)
        },
    )
    .await
    .context("insert documents rows")?;
    Ok(())
}

struct DocumentsRow<'a> {
    md: &'a RenderedDocument,
    version: String,
    text_hash_blake3: Option<String>,
    front: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
    use datalib_schema::data_nodes::DataNodeRow;
    use datalib_schema::edges::EdgeRow;
    use datalib_schema::filings::FilingRow;
    use datalib_schema::grid_rows::GridRow;

    use crate::grid_index::source_cursor_tests::doc;
    use crate::grid_index::{
        apply_one, apply_page, close_index, open_index, seal, RenderedDocument, WriteLock,
    };

    fn with_messages(source: &str, uuid: &str, messages: &[&str]) -> RenderedDocument {
        let mut md = doc(source, uuid, &format!("the text of {uuid}"));
        for m in messages {
            let mut row: GridRow = md.rows[0].clone();
            row.uuid = (*m).to_string();
            row.is_document = false;
            row.author = Some(format!("author of {m}"));
            md.rows.push(row);
        }
        md
    }

    fn person(key: &str, name: &str) -> NormalizedContact {
        let mut c = NormalizedContact::new("src", key, ContactKind::Person);
        c.names = vec![name.to_string()];
        c.handles = vec![
            ContactHandle::email(None, format!("{key}@enterprise.org")),
            ContactHandle::phone(None, "(907) 555-0142"),
        ];
        c
    }

    fn node(md: &str, uuid: &str) -> DataNodeRow {
        DataNodeRow {
            owner_uuid: md.into(),
            uuid: uuid.into(),
            source_id: "src".into(),
            kind: "Channel".into(),
            name: Some(format!("#{uuid}")),
            search_key: None,
            parent_uuid: None,
            sort_key: String::new(),
            read_together: true,
            is_place: true,
            read_uuid: None,
            place_uuid: None,
            upstream_entity_kind: None,
            upstream_id: None,
            upstream_account: None,
        }
    }

    /// What an earlier run left: older versions of two of the page's
    /// documents, one holding a row a page document takes over, and one
    /// the page drops.
    fn earlier() -> Vec<RenderedDocument> {
        let mut a = with_messages("src", "md-a", &["a-1", "a-stale"]);
        a.contacts = vec![person("riker", "Riker")];
        vec![
            a,
            with_messages("src", "md-old", &["moving"]),
            with_messages("src", "md-gone", &["gone-1"]),
        ]
    }

    /// The page: a re-render of `md-a` that drops a row and changes one,
    /// a new `md-b` carrying the same person and a container, `md-c`
    /// taking a row over from `md-old`, and `md-gone` with no rows left.
    fn page() -> Vec<RenderedDocument> {
        let mut a = with_messages("src", "md-a", &["a-1", "a-2"]);
        a.rows[1].author = Some("a changed author".into());
        a.contacts = vec![person("riker", "Will Riker")];
        a.edges = vec![EdgeRow {
            edge_uuid: "e-1".into(),
            src_document_uuid: "md-a".into(),
            src_anchor_uuid: Some("a-1".into()),
            dst_document_uuid: "md-b".into(),
            dst_anchor_uuid: None,
            label: Some("replies to".into()),
            kind: 1,
        }];
        let mut b = with_messages("src", "md-b", &["b-1"]);
        b.contacts = vec![person("riker", "Will Riker"), person("troi", "Deanna Troi")];
        b.data_nodes = vec![node("md-b", "n-bridge")];
        b.filings = vec![FilingRow::new("md-b", "b-1", "n-bridge")];
        let c = with_messages("src", "md-c", &["moving"]);
        let mut gone = doc("src", "md-gone", "");
        gone.rows.clear();
        vec![a, b, c, gone]
    }

    async fn written(db: &Path, by_page: bool) -> (serde_json::Value, BTreeSet<String>) {
        let pool = open_index(db).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        for md in earlier() {
            apply_one(&lock, &md).await.unwrap();
        }
        seal(&lock).await.unwrap();
        // A new run: what the earlier one wrote is not "written this run".
        let lock = WriteLock::for_index(pool.clone());
        let page = page();
        if by_page {
            apply_page(&lock, &page).await.unwrap();
        } else {
            for md in &page {
                apply_one(&lock, md).await.unwrap();
            }
        }
        let changed: BTreeSet<String> = lock.take_changed().into_iter().collect();
        seal(&lock).await.unwrap();
        close_index(pool).await.unwrap();
        let dump = datalib_store_dump::dump(db, |table| match table {
            // A random id, and when each was written.
            "store_generation" | "_datalib_meta" => datalib_store_dump::Keep::Nothing,
            _ => datalib_store_dump::Keep::Rows,
        })
        .await;
        (dump, changed)
    }

    /// A page writes what its documents written one at a time do, over an
    /// index holding older versions of some of them: the same rows in
    /// every table and the same rows changed, which the terms and search
    /// follow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_writes_what_its_documents_one_at_a_time_do() {
        let dir = tempfile::tempdir().unwrap();
        let (paged, paged_changed) = written(&dir.path().join("paged.sqlite"), true).await;
        let (single, single_changed) = written(&dir.path().join("single.sqlite"), false).await;
        assert_eq!(paged, single);
        assert_eq!(paged_changed, single_changed);
        let rows: Vec<&str> = paged["grid_rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["uuid"].as_str().unwrap())
            .collect();
        assert_eq!(
            rows,
            ["a-1", "a-2", "md-a", "md-b", "b-1", "md-c", "md-old", "moving", "n-bridge"]
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "a-stale and md-gone's rows went; moving is md-c's"
        );
        let moving = paged["grid_rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["uuid"] == "moving")
            .unwrap();
        assert_eq!(moving["document_uuid"], "md-c");
        assert!(paged_changed.contains("a-2") && paged_changed.contains("a-stale"));
        assert!(
            !paged_changed.contains("md-old"),
            "a document the page does not name is not written"
        );
        assert_eq!(paged["contact_records"].as_array().unwrap().len(), 2);
    }

    /// Two documents of one page that hold one row uuid fail, naming both
    /// and writing nothing of the page.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_documents_of_a_page_minting_one_id_fail() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let page = [
            with_messages("src", "md-x", &["shared"]),
            with_messages("src", "md-y", &["shared"]),
        ];
        let e = apply_page(&lock, &page).await.unwrap_err();
        let said = format!("{e:#}");
        assert!(
            said.contains("md-x") && said.contains("md-y") && said.contains("shared"),
            "{said}"
        );
        let n: i64 = datalib_sql::test_sql!("SELECT count(*) FROM grid_rows")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
        close_index(pool).await.unwrap();
    }

    /// A document named twice in one page is written twice, the later
    /// over the earlier, as one after another.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_document_named_twice_is_written_twice() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_index(&dir.path().join("db.sqlite")).await.unwrap();
        let lock = WriteLock::for_index(pool.clone());
        let page = [
            with_messages("src", "md-x", &["x-1"]),
            with_messages("src", "md-x", &["x-2"]),
        ];
        apply_page(&lock, &page).await.unwrap();
        let held: Vec<String> = datalib_sql::test_sql!("SELECT uuid FROM grid_rows ORDER BY uuid")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(held, ["md-x", "x-2"]);
        close_index(pool).await.unwrap();
    }
}
