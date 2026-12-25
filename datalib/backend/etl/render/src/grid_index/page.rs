//! Writing nodes into a store that holds them, a render store or the grid
//! index: a batch of them, of however many documents, in a few statements a
//! table. A row is written where it differs from the one held, and what
//! hangs off a node (its edges, filings, images) is made exactly what was
//! handed, found by the node it hangs off. What a render store keeps beside
//! these is written in `indexed_markdown_parts.rs`.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{bail, Context, Result};
use datalib_etl::bulk::BulkUpsertable;
use datalib_photo_schema::NormalizedPhoto;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::node_renders::RenderedNodeRow;
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::row_images::RowImage;
use datalib_sql::values::fetch as values;
use datalib_sql::{sql, sql_id, Sql};
use sqlx::{Row, SqliteConnection};

use crate::node_parts::{Checked, Whole};
use crate::problem::ProblemRows;
use crate::processor::Emitted;

use super::{contact_records, first_repeated, Store, WriteLock};

/// A node as a store holds it, as far as a write over it asks.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct HeldNode {
    pub uuid: String,
    pub document_uuid: Option<String>,
    pub source_id: Option<String>,
    pub provider: String,
    pub is_document: bool,
}

impl HeldNode {
    pub fn of(row: &DatalibNode) -> Self {
        HeldNode {
            uuid: row.uuid.clone(),
            document_uuid: row.document_uuid.clone(),
            source_id: row.source_id.clone(),
            provider: row.provider.clone(),
            is_document: row.is_document,
        }
    }

    /// The document it is in, or itself where it is in none.
    fn owner(&self) -> &str {
        self.document_uuid.as_deref().unwrap_or(&self.uuid)
    }
}

/// What hangs off nodes is found by these: `(document, node)`, and
/// `(document, none)` for what hangs off a document as a whole.
pub(crate) type Places = BTreeSet<(String, Option<String>)>;

pub(crate) fn places_of<'a>(nodes: impl IntoIterator<Item = &'a HeldNode>) -> Places {
    let mut out = Places::new();
    for node in nodes {
        let Some(document) = &node.document_uuid else {
            continue;
        };
        out.insert((document.clone(), Some(node.uuid.clone())));
        if node.is_document {
            out.insert((document.clone(), None));
        }
    }
    out
}

pub(crate) const DELETE_ROWS: Sql = sql!(
    "etl.render.nodes.delete_rows",
    "DELETE FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
      WHERE uuid IN (SELECT value FROM json_each(?)) RETURNING uuid"
);
/// `?1` is a list of [`Places`], here and below; `?2` the keys to keep.
const DELETE_EDGES: Sql = sql!(
    "etl.render.nodes.delete_edges",
    "DELETE FROM edges WHERE edge_uuid IN \
        (SELECT e.edge_uuid FROM json_each(?1) p \
          CROSS JOIN edges e INDEXED BY edges_by_src_anchor \
             ON e.src_document_uuid = p.value ->> 0 AND e.src_anchor_uuid IS p.value ->> 1) \
      AND edge_uuid NOT IN (SELECT value ->> 0 FROM json_each(?2))"
);
const DELETE_FILINGS: Sql = sql!(
    "etl.render.nodes.delete_filings",
    "DELETE FROM node_filings INDEXED BY sqlite_autoindex_node_filings_1 \
      WHERE (document_uuid, node_uuid) IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
        AND (document_uuid, node_uuid, under_uuid) NOT IN \
            (SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?2))"
);
const DELETE_IMAGES: Sql = sql!(
    "etl.render.nodes.delete_images",
    "DELETE FROM row_images INDEXED BY sqlite_autoindex_row_images_1 \
      WHERE (document_uuid, row_uuid) IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
        AND (document_uuid, row_uuid, blake3) NOT IN \
            (SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?2))"
);
const DELETE_PHOTOS: Sql = sql!(
    "etl.render.nodes.delete_photos",
    "DELETE FROM source_photos WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
const HELD: Sql = sql!(
    "etl.render.nodes.read_held",
    "SELECT uuid, document_uuid, source_id, provider, is_document FROM datalib_nodes \
      INDEXED BY sqlite_autoindex_datalib_nodes_1 \
      WHERE uuid IN (SELECT value FROM json_each(?))"
);

/// Every statement here that finds nodes, or what hangs off them.
#[cfg(test)]
pub(crate) const BY_NODE: &[Sql] = &[
    HELD,
    DELETE_ROWS,
    DELETE_EDGES,
    DELETE_FILINGS,
    DELETE_IMAGES,
    DELETE_PHOTOS,
];

/// A write to one store: `rows` are the rows of `parts` as the store files
/// them, `held` what it holds of the nodes named in `parts` and `gone`, and
/// `places` where what it holds of them hangs.
pub(crate) struct Write<'a> {
    pub rows: &'a [DatalibNode],
    pub parts: &'a [Checked],
    pub gone: &'a [String],
    pub held: &'a [HeldNode],
    pub places: &'a Places,
}

/// No node twice, and no edge.
pub(crate) fn each_named_once(parts: &[Checked], gone: &[String]) -> Result<()> {
    let mut in_document: HashMap<&str, Option<&str>> = HashMap::with_capacity(parts.len());
    for part in parts {
        let (uuid, document) = (part.uuid(), part.document_uuid());
        let Some(other) = in_document.insert(uuid, document) else {
            continue;
        };
        if other == document {
            bail!("node {uuid} of document {document:?} is handed twice");
        }
        bail!(
            "documents {other:?} and {document:?} both hold a node with the uuid {uuid}; \
             two documents minted one id"
        );
    }
    if let Some(both) = gone.iter().find(|u| in_document.contains_key(u.as_str())) {
        bail!("node {both} is handed and gone at once");
    }
    let edges: Vec<&str> = parts
        .iter()
        .flat_map(|p| p.edges.iter().map(|e| e.edge_uuid.as_str()))
        .collect();
    if let Some(twice) = first_repeated(&edges) {
        bail!("edge {twice} is handed twice");
    }
    Ok(())
}

/// A node held in another document is one that moved, unless this run put
/// it there: then two documents minted one id.
fn moves_are_sound(lock: &WriteLock, write: &Write<'_>) -> Result<()> {
    let new: HashMap<&str, &DatalibNode> =
        write.rows.iter().map(|r| (r.uuid.as_str(), r)).collect();
    for held in write.held {
        let Some(row) = new.get(held.uuid.as_str()) else {
            continue;
        };
        let to = row.document_uuid.as_deref().unwrap_or(&row.uuid);
        if to == held.owner() {
            continue;
        }
        // The index reads one source's nodes in any order, and its render
        // store has already settled where each is.
        let settled = lock.store() == Store::Index && held.source_id == row.source_id;
        let written = !settled && lock.written_this_run(held.owner());
        if written || held.provider != row.provider {
            bail!(
                "node {} of {to} ({}) is held already by {} ({}), written this run: \
                 a node is in one document, or in none",
                held.uuid,
                row.provider,
                held.owner(),
                held.provider,
            );
        }
        tracing::info!(uuid = %held.uuid, from = held.owner(), to, "a node moved to another document");
    }
    Ok(())
}

pub(crate) async fn write_nodes(
    conn: &mut SqliteConnection,
    lock: &WriteLock,
    write: Write<'_>,
) -> Result<()> {
    moves_are_sound(lock, &write)?;
    let Write {
        rows,
        parts,
        gone,
        held,
        places,
    } = write;
    let edges: Vec<_> = parts.iter().flat_map(|p| &p.edges).collect();
    let edge_keys: Vec<[&str; 1]> = edges.iter().map(|e| [e.edge_uuid.as_str()]).collect();
    let filings: Vec<_> = parts.iter().flat_map(|p| &p.filings).collect();
    let filing_keys: Vec<[&str; 3]> = filings
        .iter()
        .map(|f| [&*f.document_uuid, &*f.node_uuid, &*f.under_uuid])
        .collect();
    let images: Vec<ImageOf<'_>> = parts
        .iter()
        .flat_map(|p| {
            let document = p.document_uuid().unwrap_or_default();
            let source = p.row.source_id.as_deref().unwrap_or_default();
            p.images.iter().map(move |i| (document, source, i))
        })
        .collect();
    let image_keys: Vec<[&str; 3]> = images
        .iter()
        .map(|(document, _, i)| [*document, &*i.row_uuid, &*i.blake3])
        .collect();

    if !gone.is_empty() {
        let gone: Vec<String> = DELETE_ROWS
            .query_scalar()
            .bind(serde_json::to_string(gone)?)
            .fetch_all(&mut *conn)
            .await
            .context("delete the rows of nodes gone")?;
        lock.note_gone(gone);
    }
    let had = serde_json::to_string(places)?;
    for (sql, has) in [
        (DELETE_EDGES, serde_json::to_string(&edge_keys)?),
        (DELETE_FILINGS, serde_json::to_string(&filing_keys)?),
        (DELETE_IMAGES, serde_json::to_string(&image_keys)?),
    ] {
        sql.query()
            .bind(&had)
            .bind(&has)
            .execute(&mut *conn)
            .await
            .with_context(|| format!("delete what these nodes no longer have: {sql}"))?;
    }
    write_datalib_nodes(conn, lock, rows).await?;
    upsert_edges(conn, &edges).await?;
    upsert_filings(conn, &filings).await?;
    upsert_images(conn, &images).await?;
    let touched: BTreeSet<&str> = held
        .iter()
        .filter_map(|h| h.document_uuid.as_deref())
        .chain(parts.iter().filter_map(|p| p.document_uuid()))
        .collect();
    lock.note_documents(touched.into_iter().map(str::to_string));

    let facts = || {
        parts
            .iter()
            .filter_map(|p| Some((p.uuid(), p.document.as_ref()?)))
    };
    let documents: BTreeSet<&str> = held
        .iter()
        .filter(|h| h.is_document)
        .map(|h| h.uuid.as_str())
        .chain(facts().map(|(uuid, _)| uuid))
        .collect();
    if documents.is_empty() {
        return Ok(());
    }
    let documents = serde_json::to_string(&documents)?;
    let cards: Vec<_> = facts()
        .filter_map(|(uuid, f)| Some((uuid, f.contact.as_deref()?)))
        .collect();
    replace_contacts(conn, lock.store(), &documents, &cards).await?;
    DELETE_PHOTOS
        .query()
        .bind(&documents)
        .execute(&mut *conn)
        .await
        .context("delete the photos these documents had")?;
    let photos: Vec<_> = facts()
        .flat_map(|(uuid, f)| f.photos.iter().map(move |p| (uuid, p)))
        .collect();
    insert_photos(conn, &photos).await
}

/// Write `parts` in the index, over what it holds of those nodes, and take
/// away `gone`. How many of `gone` were documents, or nodes in none.
pub(super) async fn put_in_index(
    conn: &mut SqliteConnection,
    lock: &WriteLock,
    parts: &[Checked],
    gone: &[String],
) -> Result<usize> {
    if parts.is_empty() && gone.is_empty() {
        return Ok(0);
    }
    each_named_once(parts, gone)?;
    let uuids: Vec<&str> = parts
        .iter()
        .map(|p| p.uuid())
        .chain(gone.iter().map(String::as_str))
        .collect();
    let held: Vec<HeldNode> = HELD
        .query_as()
        .bind(serde_json::to_string(&uuids)?)
        .fetch_all(&mut *conn)
        .await
        .context("read the nodes held")?;
    let rows: Vec<DatalibNode> = parts
        .iter()
        .map(|p| super::nodes::under_its_source(p.row.clone()))
        .collect();
    let write = Write {
        rows: &rows,
        parts,
        gone,
        places: &places_of(&held),
        held: &held,
    };
    write_nodes(conn, lock, write).await?;
    lock.note_written(parts.iter().map(|p| p.owner()));
    let gone: HashSet<&str> = gone.iter().map(String::as_str).collect();
    let owners = held.iter().filter(|h| h.owner() == h.uuid);
    Ok(owners.filter(|h| gone.contains(h.uuid.as_str())).count())
}

/// The nodes in the documents `?`, and those of them that are in none, but
/// for the problems the index filed there: no render store knows of those.
pub(super) const HELD_IN: Sql = sql!(
    "etl.render.grid.list_nodes_in",
    "SELECT uuid FROM datalib_nodes INDEXED BY nodes_by_document \
      WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
        AND uuid NOT IN (SELECT uuid FROM problems_filed_here) \
     UNION ALL \
     SELECT uuid FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
      WHERE uuid IN (SELECT value FROM json_each(?1)) AND document_uuid IS NULL"
);

/// The nodes the index holds that are, or are in, `owners`, documents and
/// nodes in none.
pub(super) async fn held_in(conn: &mut SqliteConnection, owners: &[String]) -> Result<Vec<String>> {
    HELD_IN
        .query_scalar()
        .bind(serde_json::to_string(owners)?)
        .fetch_all(conn)
        .await
        .context("list what the index holds of these documents")
}

/// Write `page` in the index, each of it in place of all the index held
/// under its uuid and in it. One named twice ends as its last.
pub(super) async fn replace_in_index(lock: &WriteLock, page: Vec<Emitted>) -> Result<()> {
    let page = page
        .into_iter()
        .map(Whole::try_from)
        .collect::<Result<Vec<_>>>()?;
    for run in super::runs_named_once(&page, |w| w.uuid.as_str()) {
        let owners: Vec<String> = run.iter().map(|w| w.uuid.clone()).collect();
        let mut guard = lock.acquire().await?;
        let mut gone = held_in(guard.conn(), &owners).await?;
        let parts: Vec<Checked> = run.iter().flat_map(|w| w.parts.iter().cloned()).collect();
        let handed: HashSet<&str> = parts.iter().map(|p| p.uuid()).collect();
        gone.retain(|uuid| !handed.contains(uuid.as_str()));
        put_in_index(guard.conn(), lock, &parts, &gone).await?;
    }
    Ok(())
}

pub(super) async fn remove_from_index(lock: &WriteLock, owners: &[String]) -> Result<()> {
    let mut guard = lock.acquire().await?;
    let gone = held_in(guard.conn(), owners).await?;
    put_in_index(guard.conn(), lock, &[], &gone).await?;
    Ok(())
}

/// Writes `rows`, each where it differs from what the store holds. The
/// uuids in `rows` are distinct.
pub(crate) async fn write_datalib_nodes(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    rows: &[DatalibNode],
) -> Result<()> {
    let written = values(
        conn,
        sql_id!("etl.render.grid.upsert_datalib_nodes"),
        &UPSERT.0,
        DatalibNode::TYPED_COLUMNS.len() + 1,
        &UPSERT.1,
        rows,
        |q, r| r.bind_into(q),
    )
    .await
    .context("write nodes")?;
    let written = written.iter().map(|r| r.try_get::<String, _>(0));
    write_lock.note_changed(written.collect::<Result<Vec<_>, _>>()?);
    Ok(())
}

/// The insert [`values`] writes `columns` of `table` with, as `(head,
/// tail)`. A row whose `key` the table already holds is rewritten only
/// where it differs, so a row kept as it was costs no write; a table whose
/// columns are all its key keeps the row it holds.
pub fn upsert_where_differs(table: &str, key: &[&str], columns: &[&str]) -> (String, String) {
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

/// What every store writes `datalib_nodes` with. What it returns is what
/// changed: in the grid index an unchanged row costs no new search terms.
static UPSERT: std::sync::LazyLock<(String, String)> = std::sync::LazyLock::new(|| {
    let id = DatalibNode::ID_COLUMN;
    let columns: Vec<&str> = [id]
        .into_iter()
        .chain(DatalibNode::TYPED_COLUMNS.iter().copied())
        .collect();
    let (head, tail) = upsert_where_differs(DatalibNode::TABLE, &[id], &columns);
    (head, format!("{tail} RETURNING {id}"))
});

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

const DELETE_CARDS: Sql = sql!(
    "etl.render.store.delete_contacts_of_documents",
    "DELETE FROM contact_records WHERE document_uuid IN (SELECT value FROM json_each(?))"
);

/// The cards of the documents in the JSON array `documents`, replaced by
/// `cards`, `(document_uuid, contact)`.
pub(crate) async fn replace_contacts(
    conn: &mut SqliteConnection,
    store: Store,
    documents: &str,
    cards: &[(&str, &datalib_contact_schema::NormalizedContact)],
) -> Result<()> {
    let delete = match store {
        Store::Index => contact_records::DELETE_OF_DOCUMENTS,
        Store::Render => &[DELETE_CARDS],
    };
    for sql in delete {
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

/// `photos`, each with the document it is of.
pub(crate) async fn insert_photos(
    conn: &mut SqliteConnection,
    photos: &[(&str, &NormalizedPhoto)],
) -> Result<()> {
    let photos = photos
        .iter()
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
        |q, (md, p, json)| q.bind(**md).bind(&p.uuid).bind(&p.source_id).bind(json),
    )
    .await
    .context("insert source photos")?;
    Ok(())
}

/// An image, with its document and that document's source.
pub(crate) type ImageOf<'a> = (&'a str, &'a str, &'a RowImage);

pub(crate) async fn upsert_images(
    conn: &mut SqliteConnection,
    images: &[ImageOf<'_>],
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
        |q, (document, source_id, i)| {
            q.bind(*document)
                .bind(&i.row_uuid)
                .bind(&i.blake3)
                .bind(*source_id)
                .bind(&i.blob_step)
                .bind(i.part_of.as_ref().map(|p| p.edge.as_str()))
                .bind(i.part_of.as_ref().map(|p| p.message.as_str()))
        },
    )
    .await
    .context("write row images")?;
    Ok(())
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
            read_through: None,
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

/// `rows`, each where it is not what the store holds.
pub(crate) async fn upsert_node_renders(
    conn: &mut SqliteConnection,
    rows: &[RenderedNodeRow],
) -> Result<()> {
    let columns = [
        "uuid",
        "renderer_version",
        "render_unit_key",
        "text_hash_blake3",
        "front",
        "heading",
        "read_through",
    ];
    let (head, tail) = upsert_where_differs("node_renders", &["uuid"], &columns);
    write_node_renders(conn, &head, &tail, rows).await
}

async fn insert_node_renders(conn: &mut SqliteConnection, rows: &[RenderedNodeRow]) -> Result<()> {
    let head = "INSERT INTO node_renders \
         (uuid, renderer_version, render_unit_key, text_hash_blake3, front, heading, read_through)";
    write_node_renders(conn, head, "", rows).await
}

async fn write_node_renders(
    conn: &mut SqliteConnection,
    head: &str,
    tail: &str,
    rows: &[RenderedNodeRow],
) -> Result<()> {
    values(
        conn,
        sql_id!("etl.render.grid.insert_node_renders"),
        head,
        7,
        tail,
        rows,
        |q, r| {
            q.bind(&r.uuid)
                .bind(&r.renderer_version)
                .bind(&r.render_unit_key)
                .bind(&r.text_hash_blake3)
                .bind(&r.front)
                .bind(&r.heading)
                .bind(&r.read_through)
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
