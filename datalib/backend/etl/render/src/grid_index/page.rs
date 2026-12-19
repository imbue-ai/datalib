//! Writing a page of documents into a store that holds documents, a render
//! store or the grid index: every check over the whole page first, then
//! each table's rows in a few statements rather than one a row. The page is
//! written as if its documents were written one after another, in order;
//! `apply_one` writes a page of one.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};

use anyhow::{bail, Context, Result};
use datalib_etl::bulk::BulkUpsertable;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::row_images::RowImage;
use datalib_sql::values::fetch as values;
use datalib_sql::{sql, sql_id, Sql};
use sqlx::{Row, SqliteConnection};

use datalib_schema::node_renders::RenderedNodeRow;

use crate::problem::ProblemRows;

use super::{
    contact_records, delete_document_rows, document_row, first_repeated, misfiled, NodeRows,
    PieceFacts, RenderedDocument, RenderedNode, Store, WriteLock, RENDERER_VERSION,
};

/// Write `page`, replacing what the store held for each of its documents.
/// A document named twice is written twice, the later over the earlier.
/// Returns how many nodes the page holds.
pub(super) async fn apply_page<D: Borrow<RenderedDocument>>(
    write_lock: &WriteLock,
    page: &[D],
    facts: &PieceFacts,
) -> Result<usize> {
    let cleaned: Vec<_> = page
        .iter()
        .map(|md| crate::names::cleaned(md.borrow()))
        .collect();
    let mut rows = 0;
    for run in super::runs_named_once(&cleaned, |md| md.document_uuid.as_str()) {
        let run: Vec<&RenderedDocument> = run.iter().map(|md| &**md).collect();
        rows += apply_run(write_lock, &run, facts).await?;
    }
    Ok(rows)
}

/// Write `nodes`, each replacing whatever the store held under its uuid: a
/// node's earlier self, or the document that uuid was, whose rows go. Each
/// is written as its row, with the provider and label it was emitted with;
/// a render store also keeps its `node_renders` row.
pub(super) async fn apply_nodes<N: Borrow<RenderedNode>>(
    write_lock: &WriteLock,
    nodes: &[N],
) -> Result<()> {
    let nodes: Vec<&RenderedNode> = nodes.iter().map(Borrow::borrow).collect();
    if nodes.is_empty() {
        return Ok(());
    }
    let mut owners: Vec<String> = Vec::with_capacity(nodes.len());
    for n in &nodes {
        if n.node.source_id.is_empty() {
            bail!("node {} names no source", n.uuid());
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
    let rows = nodes
        .iter()
        .map(|n| {
            let row = super::nodes::node_row(&n.node, n.provider, n.source_label.clone())
                .with_context(|| format!("node {} makes no row", n.uuid()))?;
            let row = super::nodes::under_its_source(row, store);
            Ok(super::nodes::differing(row, n.diff_status))
        })
        .collect::<Result<Vec<_>>>()?;
    write_datalib_nodes(conn, write_lock, &rows).await?;
    if store == Store::Index {
        return Ok(());
    }
    let rows: Vec<RenderedNodeRow> = nodes.iter().map(|n| n.row()).collect();
    insert_node_renders(conn, &rows).await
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
        if let Some(f) = md
            .filings
            .iter()
            .find(|f| f.document_uuid != md.document_uuid)
        {
            bail!(
                "document {} carries a filing of {} under document {}",
                md.document_uuid,
                f.node_uuid,
                f.document_uuid
            );
        }
        checked.kept.push(md);
    }
    Ok(checked)
}

async fn apply_run(
    write_lock: &WriteLock,
    run: &[&RenderedDocument],
    facts: &PieceFacts,
) -> Result<usize> {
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

    put_datalib_nodes(conn, write_lock, kept, &documents, facts).await?;
    put_edges(conn, kept, &documents).await?;
    put_filings(conn, kept, &documents).await?;
    write_lock.note_documents(kept.iter().map(|md| md.document_uuid.clone()));
    put_contacts(conn, store, kept, &documents).await?;
    put_photos(conn, kept, &documents).await?;
    put_images(conn, kept, &documents).await?;
    put_documents(conn, store, kept, &documents, facts).await?;
    for md in kept {
        write_lock.note_written(&md.document_uuid);
    }
    Ok(kept.iter().map(|md| md.rows.len()).sum())
}

/// What a store writes for each document: its rows, filed under its
/// source, each of the size `facts` gives it.
pub(crate) fn rows_written(
    md: &RenderedDocument,
    store: Store,
    facts: &PieceFacts,
) -> Vec<DatalibNode> {
    md.rows
        .iter()
        .map(|row| {
            super::nodes::under_its_source(
                DatalibNode {
                    source_id: Some(md.source_id.clone()),
                    size_bytes: facts.size_of(&md.document_uuid, row),
                    ..row.clone()
                },
                store,
            )
        })
        .collect()
}

/// A render store's documents keep the problems filed in them: those are
/// replaced after the rows, against what was held.
const DELETE_DROPPED_ROWS: Sql = sql!(
    "etl.render.store.delete_rows_documents_dropped",
    "DELETE FROM datalib_nodes INDEXED BY nodes_by_document \
      WHERE document_uuid IN (SELECT DISTINCT value ->> 0 FROM json_each(?1)) \
        AND (document_uuid, uuid) NOT IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
        AND uuid NOT IN (SELECT uuid FROM problem_nodes) \
     RETURNING uuid"
);

/// The same in the index, which keeps the problems it filed in a document
/// (`super::problem_filing`): the render that writes it knows none of them.
const DELETE_DROPPED_ROWS_BUT_PROBLEMS_FILED_HERE: Sql = sql!(
    "etl.render.grid.delete_rows_documents_dropped_but_problems_filed_here",
    "DELETE FROM datalib_nodes INDEXED BY nodes_by_document \
      WHERE document_uuid IN (SELECT DISTINCT value ->> 0 FROM json_each(?1)) \
        AND (document_uuid, uuid) NOT IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
        AND uuid NOT IN (SELECT uuid FROM problems_filed_here) \
     RETURNING uuid"
);

/// Each document's rows: only the rows it no longer has are deleted, the
/// rest are written where they differ, and one that did not change is not
/// written at all. A uuid another document holds is decided by who wrote
/// that document: one an earlier run wrote means the row moved (a chat
/// whose document id is minted from a name that changed), and this document takes it over; one this
/// run wrote means two documents minted one id, which fails.
async fn put_datalib_nodes(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    kept: &[&RenderedDocument],
    documents: &str,
    facts: &PieceFacts,
) -> Result<()> {
    let mut rows: Vec<DatalibNode> = Vec::new();
    for md in kept {
        rows.extend(rows_written(md, write_lock.store(), facts));
    }
    let held: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|r| Some((r.document_uuid.as_deref()?, r.uuid.as_str())))
        .collect();
    let gone: Vec<String> = match write_lock.store() {
        Store::Render => DELETE_DROPPED_ROWS,
        Store::Index => DELETE_DROPPED_ROWS_BUT_PROBLEMS_FILED_HERE,
    }
    .query_scalar()
    .bind(serde_json::to_string(&held)?)
    .fetch_all(&mut *conn)
    .await
    .context("delete the rows these documents no longer have")?;
    write_lock.note_gone(gone);
    // A uuid that was a node in no document and is now a document: the
    // document's row takes the node's place.
    let were_nodes: Vec<String> = super::DELETE_NODE_ROWS
        .query_scalar()
        .bind(documents)
        .fetch_all(&mut *conn)
        .await
        .context("delete the rows of nodes these documents take the place of")?;
    write_lock.note_gone(were_nodes);
    write_datalib_nodes(conn, write_lock, &rows).await
}

/// Writes `rows`, each where it differs from what the store holds, and
/// decides a uuid another document holds by who wrote that document (see
/// [`put_datalib_nodes`]). The uuids in `rows` are distinct.
pub(crate) async fn write_datalib_nodes(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    rows: &[DatalibNode],
) -> Result<()> {
    let written: HashSet<String> = values(
        conn,
        sql_id!("etl.render.grid.upsert_datalib_nodes"),
        &UPSERT_HEAD,
        DatalibNode::TYPED_COLUMNS.len() + 1,
        &UPSERT_TAIL,
        rows,
        |q, r| r.bind_into(q),
    )
    .await
    .context("write nodes")?
    .iter()
    .map(|r| r.try_get::<String, _>(0))
    .collect::<Result<_, _>>()?;
    let unwritten: Vec<&DatalibNode> = rows.iter().filter(|r| !written.contains(&r.uuid)).collect();
    write_lock.note_changed(written);
    if unwritten.is_empty() {
        return Ok(());
    }

    // Nothing written: the row is here unchanged, or another document
    // holds its uuid. Only the second is read back.
    let asked: Vec<(&str, Option<&str>)> = unwritten
        .iter()
        .map(|r| (r.uuid.as_str(), r.document_uuid.as_deref()))
        .collect();
    let owners: HashMap<String, (String, String)> = sql!(
        "etl.render.grid.find_datalib_nodes_held_elsewhere",
        "SELECT n.uuid, n.provider, IFNULL(n.document_uuid, '') \
           FROM json_each(?) j \
           JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
             ON n.uuid = j.value ->> 0 \
          WHERE n.document_uuid IS NOT j.value ->> 1"
    )
    .query_as::<(String, String, String)>()
    .bind(serde_json::to_string(&asked)?)
    .fetch_all(&mut *conn)
    .await
    .context("find who holds the rows not written")?
    .into_iter()
    .map(|(uuid, provider, md)| (uuid, (provider, md)))
    .collect();
    let mut moved: Vec<&DatalibNode> = Vec::new();
    for row in unwritten {
        let incoming = row.document_uuid.as_deref().unwrap_or("");
        let Some((provider, md)) = owners.get(&row.uuid) else {
            continue;
        };
        if md.is_empty() || incoming.is_empty() {
            let document = if md.is_empty() { incoming } else { md.as_str() };
            bail!(
                "datalib_node {} is document {document}'s row and a node emitted on its \
                 own; a node is a row of one document, or of none",
                row.uuid,
            );
        }
        if *provider != row.provider || write_lock.written_this_run(md) {
            bail!(
                "insert datalib_node {}: an existing {provider} row already holds that \
                 uuid (markdown {md}, written this run); the incoming row is a {} \
                 from markdown {}",
                row.uuid,
                row.provider,
                row.document_uuid.as_deref().unwrap_or("<none>"),
            );
        }
        tracing::info!(uuid = %row.uuid, from = %md, to = incoming, "datalib_node moved to another document");
        moved.push(row);
    }
    if moved.is_empty() {
        return Ok(());
    }
    let moved_uuids: Vec<String> = moved.iter().map(|r| r.uuid.clone()).collect();
    write_lock.note_documents(
        moved
            .iter()
            .filter_map(|r| owners.get(&r.uuid).map(|(_, md)| md.clone())),
    );
    sql!(
        "etl.render.grid.delete_moved_datalib_nodes",
        "DELETE FROM datalib_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(&moved_uuids)?)
    .execute(&mut *conn)
    .await
    .context("release the moved nodes")?;
    values(
        conn,
        sql_id!("etl.render.grid.insert_moved_datalib_nodes"),
        &UPSERT_HEAD,
        DatalibNode::TYPED_COLUMNS.len() + 1,
        "",
        &moved,
        |q, r| r.bind_into(q),
    )
    .await
    .context("insert the moved nodes")?;
    write_lock.note_gone(moved_uuids);
    Ok(())
}

/// The insert [`values`] writes `columns` of `table` with, as `(head,
/// tail)`. A row whose `key` the table already holds is rewritten only
/// where it differs, so a row kept as it was costs no write; a table whose
/// columns are all its key keeps the row it holds.
pub(crate) fn upsert_where_differs(
    table: &str,
    key: &[&str],
    columns: &[&str],
) -> (String, String) {
    let head = format!("INSERT INTO {table} ({})", columns.join(", "));
    let rest: Vec<&str> = columns
        .iter()
        .copied()
        .filter(|c| !key.contains(c))
        .collect();
    let on = key.join(", ");
    if rest.is_empty() {
        return (head, format!("ON CONFLICT ({on}) DO NOTHING"));
    }
    let set: Vec<String> = rest.iter().map(|c| format!("{c} = excluded.{c}")).collect();
    let held: Vec<String> = rest.iter().map(|c| format!("{table}.{c}")).collect();
    let incoming: Vec<String> = rest.iter().map(|c| format!("excluded.{c}")).collect();
    let tail = format!(
        "ON CONFLICT ({on}) DO UPDATE SET {} WHERE ({}) IS NOT ({})",
        set.join(", "),
        held.join(", "),
        incoming.join(", "),
    );
    (head, tail)
}

fn column_names() -> Vec<&'static str> {
    let mut columns = vec![DatalibNode::ID_COLUMN];
    columns.extend(DatalibNode::TYPED_COLUMNS);
    columns
}

/// The insert every store writes `datalib_nodes` with, every column named.
static UPSERT_HEAD: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "INSERT INTO {} ({})",
        DatalibNode::TABLE,
        column_names().join(", ")
    )
});

/// On a uuid its own document already holds, rewrite the row only where it
/// differs: an unchanged row then costs no index write and, in the grid
/// index, no new search terms. What it returns is what changed.
static UPSERT_TAIL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let names = column_names();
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
        list(&format!("{}.", DatalibNode::TABLE)),
        list("excluded."),
        id = DatalibNode::ID_COLUMN,
        table = DatalibNode::TABLE,
    )
});

/// Each document owns the edges whose `src_document_uuid` it is, so a
/// re-render replaces its outgoing set: the edges it no longer has go, and
/// the rest are written where they differ. Incoming edges belong to the
/// other document and stay.
async fn put_edges(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    let edges: Vec<_> = kept.iter().flat_map(|md| &md.edges).collect();
    let keys: Vec<&str> = edges.iter().map(|e| e.edge_uuid.as_str()).collect();
    if let Some(twice) = first_repeated(&keys) {
        bail!("edge {twice} was emitted twice in one page");
    }
    sql!(
        "etl.render.grid.delete_edges_gone",
        "DELETE FROM edges INDEXED BY edges_by_src_document \
         WHERE src_document_uuid IN (SELECT value FROM json_each(?1)) \
           AND edge_uuid NOT IN (SELECT value FROM json_each(?2))"
    )
    .query()
    .bind(documents)
    .bind(serde_json::to_string(&keys)?)
    .execute(&mut *conn)
    .await
    .context("delete the edges these documents no longer have")?;
    upsert_edges(conn, &edges).await
}

/// Writes `edges`, each where it differs from what the store holds.
pub(crate) async fn upsert_edges(conn: &mut SqliteConnection, edges: &[&EdgeRow]) -> Result<()> {
    let (head, tail) = upsert_where_differs(
        "edges",
        &["edge_uuid"],
        &[
            "edge_uuid",
            "src_document_uuid",
            "src_anchor_uuid",
            "dst_document_uuid",
            "dst_anchor_uuid",
            "label",
            "kind",
        ],
    );
    values(
        conn,
        sql_id!("etl.render.grid.upsert_edges"),
        &head,
        7,
        &tail,
        edges,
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
    .context("write edges")?;
    Ok(())
}

async fn put_filings(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    let filings: Vec<_> = kept.iter().flat_map(|md| &md.filings).collect();
    let keys: Vec<(&str, &str, &str)> = filings
        .iter()
        .map(|f| {
            (
                f.document_uuid.as_str(),
                f.node_uuid.as_str(),
                f.under_uuid.as_str(),
            )
        })
        .collect();
    sql!(
        "etl.render.grid.delete_filings_gone",
        "DELETE FROM node_filings \
         WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
           AND (document_uuid, node_uuid, under_uuid) NOT IN \
               (SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?2))"
    )
    .query()
    .bind(documents)
    .bind(serde_json::to_string(&keys)?)
    .execute(&mut *conn)
    .await
    .context("delete the filings these documents no longer have")?;
    upsert_filings(conn, &filings).await
}

/// Writes `filings` the store does not hold.
pub(crate) async fn upsert_filings(
    conn: &mut SqliteConnection,
    filings: &[&FilingRow],
) -> Result<()> {
    let columns = ["document_uuid", "node_uuid", "under_uuid"];
    let (head, tail) = upsert_where_differs("node_filings", &columns, &columns);
    values(
        conn,
        sql_id!("etl.render.grid.insert_filings"),
        &head,
        3,
        &tail,
        filings,
        |q, f| {
            q.bind(&f.document_uuid)
                .bind(&f.node_uuid)
                .bind(&f.under_uuid)
        },
    )
    .await
    .context("insert filings")?;
    Ok(())
}

/// The card each document is, in `contact_records`: a render store's row
/// is keyed by its document, the grid index's has a `record_id` its
/// handles and numbers name.
async fn put_contacts(
    conn: &mut SqliteConnection,
    store: Store,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    let cards: Vec<(&str, &datalib_contact_schema::NormalizedContact)> = kept
        .iter()
        .filter_map(|md| Some((md.document_uuid.as_str(), md.contact.as_deref()?)))
        .collect();
    replace_contacts(conn, store, documents, &cards).await
}

/// The cards of the documents in the JSON array `documents`, replaced by
/// `cards`, `(document_uuid, contact)`.
pub(super) async fn replace_contacts(
    conn: &mut SqliteConnection,
    store: Store,
    documents: &str,
    cards: &[(&str, &datalib_contact_schema::NormalizedContact)],
) -> Result<()> {
    for sql in store.delete_contacts() {
        sql.query()
            .bind(documents)
            .execute(&mut *conn)
            .await
            .context("delete the documents' prior contact records")?;
    }
    if cards.is_empty() {
        return Ok(());
    }
    match store {
        Store::Index => contact_records::insert_page(conn, cards).await,
        Store::Render => put_render_contact_records(conn, cards).await,
    }
}

async fn put_render_contact_records(
    conn: &mut SqliteConnection,
    cards: &[(&str, &datalib_contact_schema::NormalizedContact)],
) -> Result<()> {
    let records = cards
        .iter()
        .map(|(md, c)| {
            let json = serde_json::to_string(c).context("serialize a contact record")?;
            Ok((*md, *c, json))
        })
        .collect::<Result<Vec<_>>>()?;
    values(
        conn,
        sql_id!("etl.render.store.insert_contact_records"),
        "INSERT INTO contact_records \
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
    .context("insert the contact records")?;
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

async fn put_images(
    conn: &mut SqliteConnection,
    kept: &[&RenderedDocument],
    documents: &str,
) -> Result<()> {
    let images: Vec<(&RenderedDocument, &RowImage)> = kept
        .iter()
        .flat_map(|md| md.images.iter().map(move |i| (*md, i)))
        .collect();
    let keys: Vec<(&str, &str, &str)> = images
        .iter()
        .map(|(md, i)| {
            (
                md.document_uuid.as_str(),
                i.row_uuid.as_str(),
                i.blake3.as_str(),
            )
        })
        .collect();
    sql!(
        "etl.render.grid.delete_row_images_gone",
        "DELETE FROM row_images \
         WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
           AND (document_uuid, row_uuid, blake3) NOT IN \
               (SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?2))"
    )
    .query()
    .bind(documents)
    .bind(serde_json::to_string(&keys)?)
    .execute(&mut *conn)
    .await
    .context("delete the row images these documents no longer have")?;
    upsert_images(conn, &images).await
}

/// Writes `images`, each `(document, image)`, where it differs from what
/// the store holds.
pub(crate) async fn upsert_images(
    conn: &mut SqliteConnection,
    images: &[(&RenderedDocument, &RowImage)],
) -> Result<()> {
    let (head, tail) = upsert_where_differs(
        "row_images",
        &["document_uuid", "row_uuid", "blake3"],
        &[
            "document_uuid",
            "row_uuid",
            "blake3",
            "source_id",
            "blob_step",
            "message_edge",
            "message_ref",
        ],
    );
    values(
        conn,
        sql_id!("etl.render.grid.upsert_row_images"),
        &head,
        7,
        &tail,
        images,
        |q, (md, i)| {
            q.bind(&md.document_uuid)
                .bind(&i.row_uuid)
                .bind(&i.blake3)
                .bind(&md.source_id)
                .bind(&i.blob_step)
                .bind(i.part_of.as_ref().map(|p| p.edge.as_str()))
                .bind(i.part_of.as_ref().map(|p| p.message.as_str()))
        },
    )
    .await
    .context("write row images")?;
    Ok(())
}

/// Each document's `node_renders` row, in a render store; the index keeps
/// a document as its rows alone. What the grid shows of a document is on
/// its document row, which [`check`] made sure it has.
async fn put_documents(
    conn: &mut SqliteConnection,
    store: Store,
    kept: &[&RenderedDocument],
    documents: &str,
    facts: &PieceFacts,
) -> Result<()> {
    if store == Store::Index {
        return Ok(());
    }
    for sql in store.delete_node_owners() {
        sql.query()
            .bind(documents)
            .execute(&mut *conn)
            .await
            .context("delete what the render knew of these documents")?;
    }
    let rows = kept
        .iter()
        .map(|md| RenderedNodeRow {
            uuid: md.document_uuid.clone(),
            renderer_version: Some(format!("{RENDERER_VERSION}.{}", md.render_version)),
            render_unit_key: md.render_unit_key.clone(),
            text_hash_blake3: facts
                .key_of(md, &rows_written(md, store, facts))
                .or_else(|| md.text_hash_blake3.clone()),
            front: (!md.front.is_empty()).then(|| md.front.to_json()),
            heading: md.heading.clone(),
        })
        .collect::<Vec<_>>();
    insert_node_renders(conn, &rows).await
}

pub(crate) const PROBLEM_NODES_OF_SCOPES: Sql = sql!(
    "etl.render.store.list_problem_nodes_of_scopes",
    "SELECT uuid FROM problem_nodes INDEXED BY problem_nodes_by_scope \
      WHERE scope_key IN (SELECT value FROM json_each(?)) AND step_id = ?"
);

pub(crate) const DELETE_PROBLEM_NODES: &[Sql] = &[
    sql!(
        "etl.render.store.delete_rows_of_problems",
        "DELETE FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
          WHERE uuid IN (SELECT value FROM json_each(?))"
    ),
    sql!(
        "etl.render.store.delete_node_renders_of_problems",
        "DELETE FROM node_renders WHERE uuid IN (SELECT value FROM json_each(?))"
    ),
    sql!(
        "etl.render.store.delete_problem_nodes",
        "DELETE FROM problem_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
    ),
];

/// Delete the problems `gone` from a render store and write `wanted`: each
/// one's row in `datalib_nodes`, its row in `problem_nodes`, and where it is
/// in no document the `node_renders` row every such node has.
pub(crate) async fn replace_problem_nodes(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    mut gone: Vec<String>,
    wanted: &[ProblemRows],
) -> Result<()> {
    // One filed under a document went with its rows; one the document
    // has now took their place, in no document until then.
    gone.extend(wanted.iter().map(|p| p.own.uuid.clone()));
    if gone.is_empty() {
        return Ok(());
    }
    let gone = serde_json::to_string(&gone)?;
    for delete in DELETE_PROBLEM_NODES {
        delete
            .query()
            .bind(&gone)
            .execute(&mut *conn)
            .await
            .context("delete the problems filed before")?;
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let nodes: Vec<DatalibNode> = wanted.iter().map(|p| p.node.clone()).collect();
    write_datalib_nodes(conn, write_lock, &nodes).await?;
    let alone: Vec<RenderedNodeRow> = wanted
        .iter()
        .filter(|p| p.node.document_uuid.is_none())
        .map(|p| RenderedNodeRow {
            uuid: p.own.uuid.clone(),
            renderer_version: None,
            render_unit_key: None,
            text_hash_blake3: None,
            front: None,
            heading: None,
        })
        .collect();
    insert_node_renders(conn, &alone).await?;
    let own: Vec<ProblemNodeRow> = wanted.iter().map(|p| p.own.clone()).collect();
    insert_problem_nodes(conn, &own).await
}

/// What of a source's `problem_nodes` a pass over it replaces in the index.
#[derive(Debug)]
pub(super) enum ProblemsRead {
    /// All of them.
    Whole,
    /// Those of these uuids: what moved since the source was last read.
    Of(Vec<String>),
}

/// Put `rows`, which the source's render store holds, in place of what the
/// index holds of them, leaving the ones it filed itself. `true` when there was anything to change.
pub(super) async fn copy_problem_nodes(
    conn: &mut SqliteConnection,
    source: &str,
    read: &ProblemsRead,
    rows: &[ProblemNodeRow],
) -> Result<bool> {
    if matches!(read, ProblemsRead::Of(uuids) if uuids.is_empty()) {
        return Ok(false);
    }
    let deleted = match read {
        ProblemsRead::Of(uuids) => sql!(
            "etl.render.grid.delete_changed_problem_nodes",
            "DELETE FROM problem_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(uuids)?),
        ProblemsRead::Whole => sql!(
            "etl.render.grid.delete_problem_nodes_of_source",
            "DELETE FROM problem_nodes INDEXED BY problem_nodes_by_source WHERE source_id = ? \
                AND uuid NOT IN (SELECT uuid FROM problems_filed_here)"
        )
        .query()
        .bind(source),
    }
    .execute(&mut *conn)
    .await
    .context("delete a source's problems from the index")?
    .rows_affected();
    insert_problem_nodes(conn, rows).await?;
    Ok(deleted > 0 || !rows.is_empty())
}

pub(super) async fn insert_problem_nodes(
    conn: &mut SqliteConnection,
    rows: &[ProblemNodeRow],
) -> Result<()> {
    let (head, columns) = datalib_etl::bulk::insert_head::<ProblemNodeRow>();
    values(
        conn,
        sql_id!("etl.render.grid.insert_problem_nodes"),
        &head,
        columns,
        "",
        rows,
        |q, r| r.bind_into(q),
    )
    .await
    .context("insert what only problems have")?;
    Ok(())
}

async fn insert_node_renders(conn: &mut SqliteConnection, rows: &[RenderedNodeRow]) -> Result<()> {
    values(
        conn,
        sql_id!("etl.render.grid.insert_node_renders"),
        "INSERT INTO node_renders \
         (uuid, renderer_version, render_unit_key, text_hash_blake3, front, heading)",
        6,
        "",
        rows,
        |q, r| {
            q.bind(&r.uuid)
                .bind(&r.renderer_version)
                .bind(&r.render_unit_key)
                .bind(&r.text_hash_blake3)
                .bind(&r.front)
                .bind(&r.heading)
        },
    )
    .await
    .context("insert node_renders rows")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::edges::EdgeRow;
    use datalib_schema::node_filings::FilingRow;

    use crate::grid_index::source_cursor_tests::doc;
    use crate::grid_index::{
        apply_one, apply_page, close_index, open_index, seal, RenderedDocument, WriteLock,
    };

    fn with_messages(source: &str, uuid: &str, messages: &[&str]) -> RenderedDocument {
        let mut md = doc(source, uuid, &format!("the text of {uuid}"));
        for m in messages {
            let mut row: DatalibNode = md.rows[0].clone();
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

    /// What an earlier run left: older versions of two of the page's
    /// documents, one holding a row a page document takes over, and one
    /// the page drops.
    fn earlier() -> Vec<RenderedDocument> {
        let mut a = with_messages("src", "md-a", &["a-1", "a-stale"]);
        a.contact = Some(Box::new(person("riker", "Riker")));
        vec![
            a,
            with_messages("src", "md-old", &["moving"]),
            with_messages("src", "md-gone", &["gone-1"]),
        ]
    }

    /// The page: a re-render of `md-a` that drops a row and changes one,
    /// a new `md-b` that is a card and is filed under a label, `md-c`
    /// taking a row over from `md-old`, and `md-gone` with no rows left.
    fn page() -> Vec<RenderedDocument> {
        let mut a = with_messages("src", "md-a", &["a-1", "a-2"]);
        a.rows[1].author = Some("a changed author".into());
        a.contact = Some(Box::new(person("riker", "Will Riker")));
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
        b.contact = Some(Box::new(person("troi", "Deanna Troi")));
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
        let rows: Vec<&str> = paged["datalib_nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["uuid"].as_str().unwrap())
            .collect();
        assert_eq!(
            rows,
            ["a-1", "a-2", "md-a", "md-b", "b-1", "md-c", "md-old", "moving"]
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "a-stale and md-gone's rows went; moving is md-c's"
        );
        let moving = paged["datalib_nodes"]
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
        let n: i64 = datalib_sql::test_sql!("SELECT count(*) FROM datalib_nodes")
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
        let held: Vec<String> =
            datalib_sql::test_sql!("SELECT uuid FROM datalib_nodes ORDER BY uuid")
                .query_scalar()
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(held, ["md-x", "x-2"]);
        close_index(pool).await.unwrap();
    }
}
