//! Writing a [`DocumentUpdate`]: what the store holds of the nodes it names
//! is read and replaced, and nothing of the document's other nodes is read
//! or written, so an update costs what changed rather than what the
//! document holds. The document's key moves by what was replaced
//! ([`DocumentKey`]), so the store ends as writing the whole document
//! would have left it.

use std::collections::HashSet;

use anyhow::{bail, ensure, Context, Result};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::folds::FoldRow;
use datalib_schema::problems::ScopeKind;
use datalib_schema::sections::SectionRow;
use datalib_sql::{sql, Sql};

use crate::document_key::DocumentKey;
use crate::grid_index::page::{
    rows_written, upsert_edges, upsert_filings, upsert_images, write_datalib_nodes,
};
use crate::grid_index::{
    first_repeated, misfiled, DocumentUpdate, PieceFacts, RenderedDocument, Store, RENDERER_VERSION,
};

use super::{upsert_folds, upsert_sections, IndexedMarkdownStore, REMOVED_KEPT};

const HELD_DOCUMENT: Sql = sql!(
    "etl.render.store.read_document_render",
    "SELECT renderer_version, text_hash_blake3, heading FROM node_renders WHERE uuid = ?"
);
const ROWS_OF_NODES: Sql = sql!(
    "etl.render.store.read_rows_of_nodes",
    "SELECT * FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
      WHERE uuid IN (SELECT value FROM json_each(?2)) AND document_uuid = ?1"
);
const SECTIONS_OF_NODES: Sql = sql!(
    "etl.render.store.read_sections_of_nodes",
    "SELECT * FROM sections INDEXED BY sections_by_node \
      WHERE document_uuid = ?1 AND uuid IN (SELECT value FROM json_each(?2))"
);
const SECTIONS_AT: Sql = sql!(
    "etl.render.store.read_sections_at",
    "SELECT order_key, uuid FROM sections INDEXED BY sqlite_autoindex_sections_1 \
      WHERE document_uuid = ?1 AND order_key IN (SELECT value FROM json_each(?2))"
);
const FOLDS_AT: Sql = sql!(
    "etl.render.store.read_folds_at",
    "SELECT * FROM folds INDEXED BY sqlite_autoindex_folds_1 \
      WHERE document_uuid = ?1 AND order_key IN (SELECT value FROM json_each(?2))"
);
const DELETE_GONE_ROWS: Sql = sql!(
    "etl.render.store.delete_rows_of_nodes_gone",
    "DELETE FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
      WHERE uuid IN (SELECT value FROM json_each(?2)) AND document_uuid = ?1 \
     RETURNING uuid"
);
/// `?2` the nodes, `?3` the keys their pieces are now at.
const DELETE_SECTIONS_OF_NODES: Sql = sql!(
    "etl.render.store.delete_sections_of_nodes_gone",
    "DELETE FROM sections INDEXED BY sections_by_node \
      WHERE document_uuid = ?1 AND uuid IN (SELECT value FROM json_each(?2)) \
        AND order_key NOT IN (SELECT value FROM json_each(?3))"
);
/// `?2` the keys the nodes' pieces were at, `?3` the keys of their folds now.
const DELETE_FOLDS_AT: Sql = sql!(
    "etl.render.store.delete_folds_of_nodes_gone",
    "DELETE FROM folds INDEXED BY sqlite_autoindex_folds_1 \
      WHERE document_uuid = ?1 AND order_key IN (SELECT value FROM json_each(?2)) \
        AND order_key NOT IN (SELECT value FROM json_each(?3))"
);
const DELETE_EDGES_FROM: Sql = sql!(
    "etl.render.store.delete_edges_of_nodes_gone",
    "DELETE FROM edges INDEXED BY edges_by_src_anchor \
      WHERE src_document_uuid = ?1 AND src_anchor_uuid IN (SELECT value FROM json_each(?2)) \
        AND edge_uuid NOT IN (SELECT value FROM json_each(?3))"
);
const DELETE_FILINGS_OF: Sql = sql!(
    "etl.render.store.delete_filings_of_nodes_gone",
    "DELETE FROM node_filings INDEXED BY sqlite_autoindex_node_filings_1 \
      WHERE document_uuid = ?1 AND node_uuid IN (SELECT value FROM json_each(?2)) \
        AND (node_uuid, under_uuid) NOT IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?3))"
);
const DELETE_IMAGES_OF: Sql = sql!(
    "etl.render.store.delete_row_images_of_nodes_gone",
    "DELETE FROM row_images INDEXED BY sqlite_autoindex_row_images_1 \
      WHERE document_uuid = ?1 AND row_uuid IN (SELECT value FROM json_each(?2)) \
        AND (row_uuid, blake3) NOT IN (SELECT value ->> 0, value ->> 1 FROM json_each(?3))"
);
const UPDATE_DOCUMENT_RENDER: Sql = sql!(
    "etl.render.store.update_document_render",
    "UPDATE node_renders SET renderer_version = ?2, render_unit_key = ?3, \
            text_hash_blake3 = ?4, front = ?5, heading = ?6 \
      WHERE uuid = ?1"
);
/// The problems this step filed under the nodes `?3` of the document `?1`.
const PROBLEMS_UNDER: Sql = sql!(
    "etl.render.store.list_problems_under_nodes",
    "SELECT p.uuid FROM problem_nodes p INDEXED BY problem_nodes_by_scope \
       JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 ON n.uuid = p.uuid \
      WHERE p.scope_key = ?1 AND p.step_id = ?2 \
        AND n.parent_uuid IN (SELECT value FROM json_each(?3))"
);

/// What an update writes, worked out from it alone before anything is read.
struct Planned<'a> {
    md: &'a RenderedDocument,
    /// The nodes handed and the nodes gone: what the store's copy of is
    /// replaced.
    touched: Vec<&'a str>,
    sections: Vec<SectionRow>,
    folds: Vec<FoldRow>,
    rows: Vec<DatalibNode>,
}

fn plan<'a>(md: &'a RenderedDocument, gone: &'a [String]) -> Result<Planned<'a>> {
    let document = md.document_uuid.as_str();
    if let Some(why) = misfiled(md) {
        bail!("{why}");
    }
    let handed: Vec<&str> = md.rows.iter().map(|r| r.uuid.as_str()).collect();
    let mut touched: Vec<&str> = handed
        .iter()
        .copied()
        .chain(gone.iter().map(String::as_str))
        .collect();
    if let Some(twice) = first_repeated(&touched) {
        bail!("{twice} is handed or gone twice");
    }
    ensure!(
        !gone.iter().any(|g| g == document),
        "the document itself is gone; a document that is gone is emitted with no rows"
    );
    ensure!(
        md.contact.is_none() && md.photos.is_empty(),
        "an update carries a contact or photos, which are its whole document's"
    );
    ensure!(
        md.sections.iter().all(|s| s.order_key.is_some()),
        "a piece of an update names no order key; its position in the update is not its position in the document"
    );
    let strays = crate::section::not_node_bodies(document, &md.sections, &handed);
    ensure!(
        strays.is_empty(),
        "pieces that are not one handed node's body: {}",
        strays.join("; ")
    );
    let handed_set: HashSet<&str> = handed.iter().copied().collect();
    if let Some(e) = md.edges.iter().find(|e| {
        e.src_document_uuid != document
            || !e
                .src_anchor_uuid
                .as_deref()
                .is_some_and(|a| handed_set.contains(a))
    }) {
        bail!(
            "edge {} is from {}#{:?}, no node the update hands",
            e.edge_uuid,
            e.src_document_uuid,
            e.src_anchor_uuid
        );
    }
    if let Some(f) = md
        .filings
        .iter()
        .find(|f| f.document_uuid != document || !handed_set.contains(f.node_uuid.as_str()))
    {
        bail!("a filing of {} is no handed node's", f.node_uuid);
    }
    if let Some(i) = md
        .images
        .iter()
        .find(|i| !handed_set.contains(i.row_uuid.as_str()))
    {
        bail!("an image of {} is no handed node's", i.row_uuid);
    }
    if let Some(p) = md.problems.iter().find(|p| {
        p.scope_kind != ScopeKind::Markdown
            || p.scope_key != document
            || !p
                .item_uuid
                .as_deref()
                .is_some_and(|i| i != document && handed_set.contains(i))
    }) {
        bail!(
            "problem {} is about {:?} of {}, no node the update hands",
            p.problem_uuid,
            p.item_uuid,
            p.scope_key
        );
    }
    let keys = crate::section::order_keys(document, &md.sections)?;
    let sections = crate::section::stored(document, &md.sections, &keys);
    let folds = crate::section::folds(document, &md.sections, &keys);
    let mut facts = PieceFacts::default();
    facts.add(document, &sections, &folds);
    let rows = rows_written(md, Store::Render, &facts);
    touched.sort_unstable();
    Ok(Planned {
        md,
        touched,
        sections,
        folds,
        rows,
    })
}

impl IndexedMarkdownStore {
    pub(super) async fn write_update(&self, update: &DocumentUpdate) -> Result<()> {
        let md = crate::names::cleaned(&update.document);
        let planned = plan(&md, &update.gone)?;
        let Planned {
            md,
            touched,
            sections,
            folds,
            rows,
        } = planned;
        let document = md.document_uuid.as_str();
        let version = format!("{RENDERER_VERSION}.{}", md.render_version);
        let touched_json = serde_json::to_string(&touched)?;
        let section_keys: Vec<&str> = sections.iter().map(|s| s.order_key.as_str()).collect();
        let fold_keys: Vec<&str> = folds.iter().map(|f| f.order_key.as_str()).collect();

        let mut guard = self.write_lock.acquire().await?;
        let conn = guard.conn();
        let held: Option<(Option<String>, Option<String>, Option<String>)> = HELD_DOCUMENT
            .query_as()
            .bind(document)
            .fetch_optional(&mut **conn)
            .await
            .context("read the document's render")?;
        let Some((held_version, held_key, held_heading)) = held else {
            bail!("the store does not hold the document; one it does not hold is handed whole");
        };
        ensure!(
            held_version.as_deref() == Some(version.as_str()),
            "the store holds it as rendered by {held_version:?}, and this is {version}; \
             a document rendered by another version is handed whole"
        );
        let mut key = held_key
            .as_deref()
            .and_then(DocumentKey::parse)
            .with_context(|| format!("the store holds no key for it: {held_key:?}"))?;

        let old_rows: Vec<DatalibNode> = ROWS_OF_NODES
            .query_as()
            .bind(document)
            .bind(&touched_json)
            .fetch_all(&mut **conn)
            .await
            .context("read the rows the update replaces")?;
        let old_sections: Vec<SectionRow> = SECTIONS_OF_NODES
            .query_as()
            .bind(document)
            .bind(&touched_json)
            .fetch_all(&mut **conn)
            .await
            .context("read the pieces the update replaces")?;
        let old_keys: Vec<&str> = old_sections.iter().map(|s| s.order_key.as_str()).collect();
        let old_keys_json = serde_json::to_string(&old_keys)?;
        let old_folds: Vec<FoldRow> = FOLDS_AT
            .query_as()
            .bind(document)
            .bind(&old_keys_json)
            .fetch_all(&mut **conn)
            .await
            .context("read the folds the update replaces")?;
        let section_keys_json = serde_json::to_string(&section_keys)?;
        let at: Vec<(String, Option<String>)> = SECTIONS_AT
            .query_as()
            .bind(document)
            .bind(&section_keys_json)
            .fetch_all(&mut **conn)
            .await
            .context("read the pieces held where the update's go")?;
        let touched_set: HashSet<&str> = touched.iter().copied().collect();
        if let Some((order_key, uuid)) = at
            .iter()
            .find(|(_, uuid)| !uuid.as_deref().is_some_and(|u| touched_set.contains(u)))
        {
            bail!(
                "a piece is handed at {order_key}, where the store holds the piece of {uuid:?}, \
                 which the update neither hands nor drops"
            );
        }

        for row in old_rows.iter().chain(&rows) {
            key.row(row);
        }
        for row in old_sections.iter().chain(&sections) {
            key.section(row);
        }
        for row in old_folds.iter().chain(&folds) {
            key.fold(row);
        }
        key.heading(held_heading.as_deref());
        key.heading(md.heading.as_deref());

        let gone: Vec<String> = DELETE_GONE_ROWS
            .query_scalar()
            .bind(document)
            .bind(serde_json::to_string(&update.gone)?)
            .fetch_all(&mut **conn)
            .await
            .context("delete the rows of the nodes gone")?;
        self.write_lock.note_gone(gone);
        for (delete, at, kept) in [
            (DELETE_SECTIONS_OF_NODES, &touched_json, &section_keys_json),
            (
                DELETE_FOLDS_AT,
                &old_keys_json,
                &serde_json::to_string(&fold_keys)?,
            ),
        ] {
            delete
                .query()
                .bind(document)
                .bind(at)
                .bind(kept)
                .execute(&mut **conn)
                .await
                .context("delete the pieces the nodes no longer have")?;
        }
        let edges: Vec<_> = md.edges.iter().collect();
        let filings: Vec<_> = md.filings.iter().collect();
        let images: Vec<_> = md.images.iter().map(|i| (md, i)).collect();
        for (delete, kept, what) in [
            (
                DELETE_EDGES_FROM,
                serde_json::to_string(&edges.iter().map(|e| &e.edge_uuid).collect::<Vec<_>>())?,
                "edges",
            ),
            (
                DELETE_FILINGS_OF,
                serde_json::to_string(
                    &filings
                        .iter()
                        .map(|f| (&f.node_uuid, &f.under_uuid))
                        .collect::<Vec<_>>(),
                )?,
                "filings",
            ),
            (
                DELETE_IMAGES_OF,
                serde_json::to_string(
                    &images
                        .iter()
                        .map(|(_, i)| (&i.row_uuid, &i.blake3))
                        .collect::<Vec<_>>(),
                )?,
                "images",
            ),
        ] {
            delete
                .query()
                .bind(document)
                .bind(&touched_json)
                .bind(kept)
                .execute(&mut **conn)
                .await
                .with_context(|| format!("delete the {what} the nodes no longer have"))?;
        }
        REMOVED_KEPT
            .query()
            .bind(serde_json::to_string(&[document])?)
            .execute(&mut **conn)
            .await
            .context("forget that the document was kept")?;

        write_datalib_nodes(conn, &self.write_lock, &rows).await?;
        upsert_folds(conn, &folds).await?;
        upsert_sections(conn, &sections).await?;
        upsert_edges(conn, &edges).await?;
        upsert_filings(conn, &filings).await?;
        upsert_images(conn, &images).await?;
        UPDATE_DOCUMENT_RENDER
            .query()
            .bind(document)
            .bind(&version)
            .bind(&md.render_unit_key)
            .bind(key.hex())
            .bind((!md.front.is_empty()).then(|| md.front.to_json()))
            .bind(&md.heading)
            .execute(&mut **conn)
            .await
            .context("write the document's render")?;
        self.write_lock.note_documents([document.to_string()]);
        self.write_lock.note_written(document);

        let under: Vec<&str> = touched.iter().copied().filter(|u| *u != document).collect();
        let before: Vec<String> = PROBLEMS_UNDER
            .query_scalar()
            .bind(document)
            .bind(&self.finder()?.step_id)
            .bind(serde_json::to_string(&under)?)
            .fetch_all(&mut **conn)
            .await
            .context("list the problems filed under the nodes")?;
        self.put_problems(conn, before, &md.problems).await
    }
}

#[cfg(test)]
#[path = "indexed_markdown_update_tests.rs"]
mod tests;
