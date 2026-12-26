//! Writing nodes in a render store ([`NodeParts`]): a batch of them, of
//! however many documents, in a few statements a table. What the store
//! holds of the nodes the batch names is read and replaced, and nothing of
//! any other node is. A document's key moves by what was replaced
//! ([`DocumentKey`]), so the store ends the same whatever order nodes came
//! in. What the grid index keeps too is written as it is there
//! ([`write_nodes`]); what each says, the folds and `node_renders` are this
//! store's own.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_schema::contact_records::ContactRecordRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::folds::FoldRow;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::node_renders::RenderedNodeRow;
use datalib_schema::row_images::RowImageRow;
use datalib_schema::sections::SectionRow;
use datalib_schema::source_photos::SourcePhotoRow;
use datalib_sql::{sql, Sql};
use rayon::prelude::*;
use sqlx::SqliteConnection;

use super::{blocking, upsert_folds, upsert_sections, IndexedMarkdownStore, REMOVED_KEPT};
use crate::document_key::DocumentKey;
use crate::front_matter::Front;
use crate::grid_index::page::{
    each_named_once, places_of, upsert_node_renders, write_nodes, HeldNode, Write,
};
use crate::grid_index::{runs_named_once, RenderedDocument, RENDERER_VERSION};
use crate::kinds::PROBLEM;
use crate::node_parts::{Checked, DocumentFacts, Maker, NodeParts, Whole};
use crate::processor::Emitted;

const ROWS_HELD: Sql = sql!(
    "etl.render.parts.read_rows_held",
    "SELECT * FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
      WHERE uuid IN (SELECT value FROM json_each(?))"
);
/// `?1` is a list of `[document, node]`, here and below.
const SECTIONS_HELD: Sql = sql!(
    "etl.render.parts.read_sections_held",
    "SELECT * FROM sections INDEXED BY sections_by_node \
      WHERE (document_uuid, uuid) IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1))"
);
/// `?1` is a list of `[document, order key]`.
const FOLDS_HELD: Sql = sql!(
    "etl.render.parts.read_folds_held",
    "SELECT * FROM folds INDEXED BY sqlite_autoindex_folds_1 \
      WHERE (document_uuid, order_key) IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1))"
);
const RENDERS_HELD: Sql = sql!(
    "etl.render.parts.read_renders_held",
    "SELECT * FROM node_renders WHERE uuid IN (SELECT value FROM json_each(?))"
);
/// `?1` and `?2` are lists of `[document, order key]`.
const DELETE_SECTIONS: Sql = sql!(
    "etl.render.parts.delete_sections",
    "DELETE FROM sections INDEXED BY sqlite_autoindex_sections_1 \
      WHERE (document_uuid, order_key) IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
        AND (document_uuid, order_key) NOT IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?2))"
);
const DELETE_FOLDS: Sql = sql!(
    "etl.render.parts.delete_folds",
    "DELETE FROM folds INDEXED BY sqlite_autoindex_folds_1 \
      WHERE (document_uuid, order_key) IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?1)) \
        AND (document_uuid, order_key) NOT IN \
            (SELECT value ->> 0, value ->> 1 FROM json_each(?2))"
);
const DELETE_RENDERS: Sql = sql!(
    "etl.render.parts.delete_renders",
    "DELETE FROM node_renders WHERE uuid IN (SELECT value FROM json_each(?))"
);
/// The rows, pieces and folds of the documents in `?`.
const ROWS_IN_DOCUMENTS: Sql = sql!(
    "etl.render.parts.read_rows_in_documents",
    "SELECT * FROM datalib_nodes INDEXED BY nodes_by_document \
      WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
const SECTIONS_IN_DOCUMENTS: Sql = sql!(
    "etl.render.parts.read_sections_in_documents",
    "SELECT * FROM sections WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
const FOLDS_IN_DOCUMENTS: Sql = sql!(
    "etl.render.parts.read_folds_in_documents",
    "SELECT * FROM folds WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
/// The nodes in the documents `?1`. A problem filed in one is no part of
/// what its renderer hands, and goes only with the documents `?2`.
const HELD_IN: Sql = sql!(
    "etl.render.parts.list_nodes_in",
    "SELECT uuid FROM datalib_nodes INDEXED BY nodes_by_document \
      WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
        AND (uuid NOT IN (SELECT uuid FROM problem_nodes) \
             OR document_uuid IN (SELECT value FROM json_each(?2)))"
);
/// What the store holds, or is to hold, of some nodes.
#[derive(Default)]
struct Side {
    rows: Vec<DatalibNode>,
    sections: Vec<SectionRow>,
    folds: Vec<FoldRow>,
}

impl Side {
    async fn held(conn: &mut SqliteConnection, nodes: &[&str]) -> Result<Self> {
        let rows = ROWS_HELD
            .query_as()
            .bind(serde_json::to_string(nodes)?)
            .fetch_all(&mut *conn)
            .await
            .context("read the rows held")?;
        let mut held = Side {
            rows,
            ..Side::default()
        };
        held.sections = SECTIONS_HELD
            .query_as()
            .bind(serde_json::to_string(&held.places())?)
            .fetch_all(&mut *conn)
            .await
            .context("read the pieces held")?;
        held.folds = FOLDS_HELD
            .query_as()
            .bind(serde_json::to_string(&held.pieces())?)
            .fetch_all(conn)
            .await
            .context("read the folds held")?;
        Ok(held)
    }

    /// All of `documents`.
    async fn whole(conn: &mut SqliteConnection, documents: &[&str]) -> Result<Self> {
        let set = serde_json::to_string(documents)?;
        Ok(Side {
            rows: ROWS_IN_DOCUMENTS
                .query_as()
                .bind(&set)
                .fetch_all(&mut *conn)
                .await
                .context("read the rows of documents")?,
            sections: SECTIONS_IN_DOCUMENTS
                .query_as()
                .bind(&set)
                .fetch_all(&mut *conn)
                .await
                .context("read the pieces of documents")?,
            folds: FOLDS_IN_DOCUMENTS
                .query_as()
                .bind(&set)
                .fetch_all(conn)
                .await
                .context("read the folds of documents")?,
        })
    }

    fn of(parts: &[Checked]) -> Self {
        let each = parts.par_iter().map(|part| {
            let mut row = part.row.clone();
            row.size_bytes = None;
            let (mut piece, mut fold) = (None, None);
            if let (Some(section), Some(document)) = (&part.section, part.document_uuid()) {
                let key = section.order_key.clone().unwrap_or_default().into_string();
                let own = section.stored_at(document, &key);
                row.size_bytes = Some(own.text.len() as i64);
                piece = Some(own);
                fold = section.fold_at(document, &key);
            }
            (row, piece, fold)
        });
        let mut out = Side::default();
        for (row, piece, fold) in each.collect::<Vec<_>>() {
            out.rows.push(row);
            out.sections.extend(piece);
            out.folds.extend(fold);
        }
        out
    }

    /// `[document, node]` of each node that is in a document.
    fn places(&self) -> Vec<(&str, &str)> {
        self.rows
            .iter()
            .filter_map(|r| Some((r.document_uuid.as_deref()?, r.uuid.as_str())))
            .collect()
    }

    /// `[document, order key]` of each piece.
    fn pieces(&self) -> Vec<(&str, &str)> {
        self.sections
            .iter()
            .map(|s| (s.document_uuid.as_str(), s.order_key.as_str()))
            .collect()
    }

    /// `[document, order key]` of each piece in a fold.
    fn folded(&self) -> Vec<(&str, &str)> {
        self.folds
            .iter()
            .map(|f| (f.document_uuid.as_str(), f.order_key.as_str()))
            .collect()
    }

    /// Puts all of it in the key of the document it is in, or takes it out.
    /// A problem filed in a document is no part of what it says.
    fn toggle_in(&self, keys: &mut BTreeMap<String, DocumentKey>) {
        let own = |put: &dyn Fn(&mut DocumentKey)| {
            let mut key = DocumentKey::default();
            put(&mut key);
            key
        };
        let said = self.rows.par_iter().filter(|r| r.kind != PROBLEM.label());
        let said = said.filter_map(|r| Some((r.document_uuid.as_ref()?, own(&|k| k.row(r)))));
        let sections = self.sections.par_iter();
        let sections = sections.map(|s| (&s.document_uuid, own(&|k| k.section(s))));
        let folds = self.folds.par_iter();
        let folds = folds.map(|f| (&f.document_uuid, own(&|k| k.fold(f))));
        let all: Vec<(&String, DocumentKey)> = said.chain(sections).chain(folds).collect();
        for (document, key) in all {
            keys.entry(document.clone()).or_default().toggle_all(&key);
        }
    }

    /// Each node but a document's own, by its document and uuid, with what
    /// it says.
    fn by_node(&self) -> HashMap<(&str, &str), (&DatalibNode, Option<&SectionRow>)> {
        let says: HashMap<(&str, Option<&str>), &SectionRow> = self
            .sections
            .iter()
            .map(|s| ((s.document_uuid.as_str(), s.uuid.as_deref()), s))
            .collect();
        self.rows
            .iter()
            .filter(|r| !r.is_document)
            .filter_map(|r| {
                let at = (r.document_uuid.as_deref()?, r.uuid.as_str());
                Some((at, (r, says.get(&(at.0, Some(at.1))).copied())))
            })
            .collect()
    }
}

/// The documents in which a node other than the document's own is not what
/// it was.
fn changed_in(held: &Side, new: &Side) -> BTreeSet<String> {
    let (held, new) = (held.by_node(), new.by_node());
    held.keys()
        .chain(new.keys())
        .filter(|at| held.get(*at) != new.get(*at))
        .map(|(document, _)| document.to_string())
        .collect()
}

impl IndexedMarkdownStore {
    /// Write each of `parts` over what the store holds of that node, and
    /// take away the nodes `gone`. A uuid is in one of the two, once.
    /// Returns the documents in which a node other than the document's own
    /// is not what it was.
    pub fn put_parts(
        &self,
        render_version: u32,
        parts: &[Checked],
        gone: &[String],
    ) -> Result<BTreeSet<String>> {
        if parts.is_empty() && gone.is_empty() {
            return Ok(BTreeSet::new());
        }
        let maker = Maker {
            render_unit_key: None,
            render_version,
        };
        self.transaction(|| blocking(self.write_parts(|_| Some(&maker), parts, gone)))
    }

    /// Store `md`, in place of what the store held under its uuid.
    pub fn put_document(&self, md: &RenderedDocument) -> Result<()> {
        self.put_nodes(vec![md.clone().into()])
    }

    /// Store what a render that hands documents whole emitted, documents
    /// and places alike, each in place of all the store held under its uuid
    /// and in it. A document with no rows is taken away, and its problems
    /// are kept. A uuid named twice ends as its last.
    pub fn put_nodes(&self, page: Vec<Emitted>) -> Result<()> {
        let page = page
            .into_iter()
            .map(Whole::try_from)
            .collect::<Result<Vec<_>>>()?;
        self.replace(&page)
    }

    /// Take away documents and places, and all the store keeps of them.
    pub fn remove_documents(&self, uuids: &[String]) -> Result<()> {
        let nothing: Vec<Whole> = uuids.iter().map(|u| Whole::nothing(u)).collect();
        self.replace(&nothing)
    }

    fn replace(&self, page: &[Whole]) -> Result<()> {
        if page.is_empty() {
            return Ok(());
        }
        self.transaction(|| {
            blocking(async {
                for run in runs_named_once(page, |w| w.uuid.as_str()) {
                    self.replace_run(run).await?;
                }
                Ok(())
            })
        })
    }

    async fn replace_run(&self, run: &[Whole]) -> Result<()> {
        let makers: HashMap<&str, &Maker> =
            run.iter().map(|w| (w.uuid.as_str(), &w.maker)).collect();
        let owners = serde_json::to_string(&makers.keys().collect::<Vec<_>>())?;
        let parts: Vec<Checked> = run.iter().flat_map(|w| w.parts.iter().cloned()).collect();
        let held: Vec<String> = {
            let mut guard = self.write_lock.acquire().await?;
            let conn = &mut **guard.conn();
            let forgotten = REMOVED_KEPT.query().bind(&owners).execute(&mut *conn).await;
            forgotten.context("forget that these documents were kept")?;
            let is_no_document = |w: &&Whole| !w.parts.iter().any(|p| p.row.is_document);
            let removed: Vec<&str> = run
                .iter()
                .filter(is_no_document)
                .map(|w| w.uuid.as_str())
                .collect();
            HELD_IN
                .query_scalar()
                .bind(&owners)
                .bind(serde_json::to_string(&removed)?)
                .fetch_all(conn)
                .await
                .context("list the nodes of these documents")?
        };
        // An owner is named even where it has no row: it may have a
        // `node_renders` row alone.
        let handed: HashSet<&str> = parts.iter().map(|p| p.uuid()).collect();
        let gone: BTreeSet<String> = held
            .into_iter()
            .chain(makers.keys().map(|u| u.to_string()))
            .filter(|uuid| !handed.contains(uuid.as_str()))
            .collect();
        let gone: Vec<String> = gone.into_iter().collect();
        self.write_parts(|uuid| makers.get(uuid).copied(), &parts, &gone)
            .await?;
        self.write_lock.note_written(makers.keys().copied());

        let mut guard = self.write_lock.acquire().await?;
        let conn = guard.conn();
        let before = self.problems_of(conn, makers.keys().copied()).await?;
        self.put_problems(conn, before, run.iter().flat_map(|w| &w.problems))
            .await
    }

    async fn write_parts<'m>(
        &self,
        maker: impl Fn(&str) -> Option<&'m Maker>,
        parts: &[Checked],
        gone: &[String],
    ) -> Result<BTreeSet<String>> {
        each_named_once(parts, gone)?;
        let nodes: Vec<&str> = parts
            .iter()
            .map(|p| p.uuid())
            .chain(gone.iter().map(String::as_str))
            .collect();
        let mut guard = self.write_lock.acquire().await?;
        let conn = &mut **guard.conn();
        let held = Side::held(conn, &nodes).await?;
        let new = Side::of(parts);
        let renders = renders_after(conn, maker, parts, &nodes, &held, &new).await?;

        for (sql, had, has) in [
            (DELETE_SECTIONS, held.pieces(), new.pieces()),
            (DELETE_FOLDS, held.folded(), new.folded()),
        ] {
            sql.query()
                .bind(serde_json::to_string(&had)?)
                .bind(serde_json::to_string(&has)?)
                .execute(&mut *conn)
                .await
                .with_context(|| format!("delete what these nodes no longer say: {sql}"))?;
        }
        let held_nodes: Vec<HeldNode> = held.rows.iter().map(HeldNode::of).collect();
        // A table made again empty by an earlier build leaves what hung off
        // its rows, so a node not held may still have some.
        let new_nodes: Vec<HeldNode> = new.rows.iter().map(HeldNode::of).collect();
        let write = Write {
            rows: &new.rows,
            parts,
            gone,
            held: &held_nodes,
            places: &places_of(held_nodes.iter().chain(&new_nodes)),
        };
        write_nodes(conn, &self.write_lock, write).await?;
        upsert_sections(conn, &new.sections).await?;
        upsert_folds(conn, &new.folds).await?;
        renders.write(conn).await?;
        Ok(changed_in(&held, &new))
    }
}

/// What `node_renders` is to hold of the documents and places a batch
/// touches.
#[derive(Default)]
struct Renders {
    rows: Vec<RenderedNodeRow>,
    gone: Vec<String>,
}

impl Renders {
    async fn write(&self, conn: &mut SqliteConnection) -> Result<()> {
        if !self.gone.is_empty() {
            DELETE_RENDERS
                .query()
                .bind(serde_json::to_string(&self.gone)?)
                .execute(&mut *conn)
                .await
                .context("delete the documents that hold nothing")?;
        }
        upsert_node_renders(conn, &self.rows).await
    }
}

async fn renders_after<'m>(
    conn: &mut SqliteConnection,
    maker: impl Fn(&str) -> Option<&'m Maker>,
    parts: &[Checked],
    nodes: &[&str],
    held: &Side,
    new: &Side,
) -> Result<Renders> {
    let mut moves: BTreeMap<String, DocumentKey> = BTreeMap::new();
    held.toggle_in(&mut moves);
    new.toggle_in(&mut moves);
    let owners: BTreeSet<&str> = moves
        .keys()
        .map(String::as_str)
        .chain(nodes.iter().copied())
        .collect();
    let rows: Vec<RenderedNodeRow> = RENDERS_HELD
        .query_as()
        .bind(serde_json::to_string(&owners)?)
        .fetch_all(&mut *conn)
        .await
        .context("read what is kept of these documents")?;
    let mut was: HashMap<String, RenderedNodeRow> =
        rows.into_iter().map(|r| (r.uuid.clone(), r)).collect();
    let handed: HashMap<&str, &Checked> = parts.iter().map(|p| (p.uuid(), p)).collect();
    let named: HashSet<&str> = nodes.iter().copied().collect();
    let mut out = Renders::default();
    for uuid in owners {
        let held = was.remove(uuid);
        let is_new = held.is_none();
        let mut key = match held.as_ref().and_then(|r| r.text_hash_blake3.as_deref()) {
            None => DocumentKey::default(),
            Some(text) => DocumentKey::parse(text)
                .with_context(|| format!("document {uuid}'s key {text} is another build's"))?,
        };
        key.toggle_all(&moves.get(uuid).copied().unwrap_or_default());
        let mut row = held.unwrap_or_else(|| only_named(uuid));
        if named.contains(uuid) {
            let owns = |p: &&&Checked| p.document_uuid().is_none_or(|d| d == uuid);
            let owner = handed.get(uuid).filter(owns);
            let facts = owner.and_then(|p| p.document.as_ref());
            key.heading(row.heading.as_deref());
            row.heading = facts.and_then(|f| f.heading.clone());
            key.heading(row.heading.as_deref());
            let front = facts.map(|f| &f.front).filter(|f| !f.is_empty());
            row.front = front.map(|f| f.to_json());
            let read = owner.and_then(|p| p.read_through.as_ref());
            row.read_through = read.map(|key| key.to_string());
            let maker = owner.and_then(|_| maker(uuid));
            row.renderer_version =
                maker.map(|m| format!("{RENDERER_VERSION}.{}", m.render_version));
            row.render_unit_key = maker.and_then(|m| m.render_unit_key.clone());
        }
        let holds_something = key != DocumentKey::default();
        if holds_something || row.renderer_version.is_some() {
            row.text_hash_blake3 = holds_something.then(|| key.text());
            out.rows.push(row);
        } else if !is_new {
            out.gone.push(uuid.to_string());
        }
    }
    Ok(out)
}

fn only_named(uuid: &str) -> RenderedNodeRow {
    RenderedNodeRow {
        uuid: uuid.to_string(),
        renderer_version: None,
        render_unit_key: None,
        text_hash_blake3: None,
        front: None,
        heading: None,
        read_through: None,
    }
}

/// How many nodes, and what hangs off them, are read at once.
pub const NODES_AT_ONCE: usize = 2_000;

/// Documents keyed again at once ([`IndexedMarkdownStore::open`]).
const KEYED_AT_ONCE: usize = 200;

impl IndexedMarkdownStore {
    /// Keys every document again when an earlier build keyed them, since a
    /// key of other rows is none to move from ([`DocumentKey`]). All or none
    /// are keyed anew, so the first tells.
    pub(super) fn key_documents_of_an_earlier_build(&self) -> Result<()> {
        let first: Option<String> = blocking(
            sql!(
                "etl.render.parts.read_first_key",
                "SELECT text_hash_blake3 FROM node_renders \
                  WHERE text_hash_blake3 IS NOT NULL LIMIT 1"
            )
            .query_scalar()
            .fetch_optional(&self.pool),
        )
        .context("read a document's key")?;
        if first.is_none_or(|key| DocumentKey::parse(&key).is_some()) {
            return Ok(());
        }
        self.transaction(|| {
            blocking(async {
                let mut guard = self.write_lock.acquire().await?;
                let conn = &mut **guard.conn();
                let mut keyed: Vec<RenderedNodeRow> = sql!(
                    "etl.render.parts.list_keyed_documents",
                    "SELECT * FROM node_renders WHERE text_hash_blake3 IS NOT NULL"
                )
                .query_as()
                .fetch_all(&mut *conn)
                .await
                .context("list the keyed documents")?;
                for rows in keyed.chunks_mut(KEYED_AT_ONCE) {
                    let documents: Vec<&str> = rows.iter().map(|r| r.uuid.as_str()).collect();
                    let mut keys = BTreeMap::new();
                    Side::whole(conn, &documents).await?.toggle_in(&mut keys);
                    for row in rows.iter_mut() {
                        let mut key = keys.remove(&row.uuid).unwrap_or_default();
                        key.heading(row.heading.as_deref());
                        row.text_hash_blake3 = Some(key.text());
                    }
                    upsert_node_renders(conn, rows).await?;
                }
                Ok(())
            })
        })?;
        self.commit("key every document as this build does")?;
        Ok(())
    }

    pub fn node_count(&self) -> Result<usize> {
        let count: i64 = blocking(
            sql!(
                "etl.render.parts.count_nodes",
                "SELECT count(*) FROM datalib_nodes"
            )
            .query_scalar()
            .fetch_one(&self.pool),
        )
        .context("count the nodes")?;
        Ok(usize::try_from(count)?)
    }

    /// Which of `uuids` are nodes here.
    pub fn holds(&self, uuids: &[String]) -> Result<HashSet<String>> {
        let held: Vec<String> = blocking(
            sql!(
                "etl.render.parts.list_nodes_among",
                "SELECT uuid FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                  WHERE uuid IN (SELECT value FROM json_each(?))"
            )
            .query_scalar()
            .bind(serde_json::to_string(uuids)?)
            .fetch_all(&self.pool),
        )
        .context("read which nodes the store holds")?;
        Ok(held.into_iter().collect())
    }

    /// Those of `uuids` the store holds, but for what each says.
    pub fn nodes_among(&self, uuids: &[String]) -> Result<Vec<NodeParts>> {
        blocking(async {
            let rows = ROWS_HELD
                .query_as()
                .bind(serde_json::to_string(uuids)?)
                .fetch_all(&self.pool)
                .await
                .context("read nodes")?;
            self.with_what_hangs_off(rows).await
        })
    }

    /// The first [`NODES_AT_ONCE`] nodes past `after` in order of uuid, but
    /// for what each says.
    pub fn nodes_after(&self, after: &str) -> Result<Vec<NodeParts>> {
        blocking(async {
            let rows = sql!(
                "etl.render.parts.read_rows_after",
                "SELECT * FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                  WHERE uuid > ? ORDER BY uuid LIMIT ?"
            )
            .query_as()
            .bind(after)
            .bind(NODES_AT_ONCE as i64)
            .fetch_all(&self.pool)
            .await
            .context("read a page of nodes")?;
            self.with_what_hangs_off(rows).await
        })
    }

    async fn with_what_hangs_off(&self, rows: Vec<DatalibNode>) -> Result<Vec<NodeParts>> {
        let held: Vec<HeldNode> = rows.iter().map(HeldNode::of).collect();
        let places = serde_json::to_string(&places_of(&held))?;
        let documents: Vec<&str> = held
            .iter()
            .filter(|n| n.is_document)
            .map(|n| n.uuid.as_str())
            .collect();
        let documents = serde_json::to_string(&documents)?;
        let mut parts: Vec<NodeParts> = rows.into_iter().map(NodeParts::of).collect();
        let at: HashMap<String, usize> = parts
            .iter()
            .enumerate()
            .map(|(i, p)| (p.row.uuid.clone(), i))
            .collect();

        let edges: Vec<EdgeRow> = sql!(
            "etl.render.parts.read_edges",
            "SELECT e.* FROM json_each(?) p \
              CROSS JOIN edges e INDEXED BY edges_by_src_anchor \
                 ON e.src_document_uuid = p.value ->> 0 AND e.src_anchor_uuid IS p.value ->> 1"
        )
        .query_as()
        .bind(&places)
        .fetch_all(&self.pool)
        .await
        .context("read the edges from nodes")?;
        for e in edges {
            let from = e.src_anchor_uuid.as_ref().unwrap_or(&e.src_document_uuid);
            parts[at[from]].edges.push(e);
        }
        let filings: Vec<FilingRow> = sql!(
            "etl.render.parts.read_filings",
            "SELECT f.* FROM json_each(?) p \
              CROSS JOIN node_filings f INDEXED BY sqlite_autoindex_node_filings_1 \
                 ON f.document_uuid = p.value ->> 0 AND f.node_uuid = p.value ->> 1"
        )
        .query_as()
        .bind(&places)
        .fetch_all(&self.pool)
        .await
        .context("read what nodes are filed under")?;
        for f in filings {
            parts[at[&f.node_uuid]].filings.push(f);
        }
        let images: Vec<RowImageRow> = sql!(
            "etl.render.parts.read_images",
            "SELECT i.* FROM json_each(?) p \
              CROSS JOIN row_images i INDEXED BY sqlite_autoindex_row_images_1 \
                 ON i.document_uuid = p.value ->> 0 AND i.row_uuid = p.value ->> 1"
        )
        .query_as()
        .bind(&places)
        .fetch_all(&self.pool)
        .await
        .context("read the images nodes carry")?;
        for i in images {
            parts[at[&i.row_uuid]].images.push(i.image());
        }

        let renders: Vec<RenderedNodeRow> = RENDERS_HELD
            .query_as()
            .bind(&documents)
            .fetch_all(&self.pool)
            .await
            .context("read what is kept of documents")?;
        for r in renders {
            let front = r.front.as_deref().and_then(Front::from_json);
            parts[at[&r.uuid]].document = Some(DocumentFacts {
                front: front.unwrap_or_default(),
                heading: r.heading,
                ..DocumentFacts::default()
            });
        }
        let cards: Vec<ContactRecordRow> = sql!(
            "etl.render.parts.read_contacts",
            "SELECT * FROM contact_records \
              WHERE document_uuid IN (SELECT value FROM json_each(?))"
        )
        .query_as()
        .bind(&documents)
        .fetch_all(&self.pool)
        .await
        .context("read the cards documents are")?;
        for c in cards {
            let card = serde_json::from_str(&c.contact_json).with_context(|| {
                format!("contact record {} of {}", c.contact_key, c.document_uuid)
            })?;
            if let Some(facts) = &mut parts[at[&c.document_uuid]].document {
                facts.contact = Some(card);
            }
        }
        let photos: Vec<SourcePhotoRow> = sql!(
            "etl.render.parts.read_photos",
            "SELECT * FROM source_photos \
              WHERE document_uuid IN (SELECT value FROM json_each(?)) \
              ORDER BY document_uuid, photo_uuid"
        )
        .query_as()
        .bind(&documents)
        .fetch_all(&self.pool)
        .await
        .context("read the photos documents are")?;
        for p in photos {
            let photo = serde_json::from_str(&p.photo_json)
                .with_context(|| format!("source photo {} of {}", p.photo_uuid, p.document_uuid))?;
            if let Some(facts) = &mut parts[at[&p.document_uuid]].document {
                facts.photos.push(photo);
            }
        }
        Ok(parts)
    }

    /// Every document the store holds, but for what it says: what tests and
    /// dev tools compare. Nothing that runs on a person's store reads one
    /// whole.
    pub fn documents(&self) -> Result<Vec<RenderedDocument>> {
        let mut by_document: BTreeMap<String, Vec<NodeParts>> = BTreeMap::new();
        let mut after = String::new();
        loop {
            let page = self.nodes_after(&after)?;
            let Some(last) = page.last() else { break };
            after = last.uuid().to_string();
            for node in page {
                if let Some(document) = node.document_uuid() {
                    let document = document.to_string();
                    by_document.entry(document).or_default().push(node);
                }
            }
        }
        by_document
            .into_iter()
            .map(|(uuid, nodes)| RenderedDocument::of_parts(&uuid, 0, nodes))
            .collect()
    }
}

#[cfg(test)]
#[path = "indexed_markdown_parts_tests.rs"]
mod tests;
