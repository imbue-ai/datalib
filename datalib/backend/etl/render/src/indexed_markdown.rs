//! The per-source render output store: one doltlite database holding
//! every row a source's render produced, plus what render could not do.
//!
//! The index reads it by querying `dolt_diff` for what changed since the
//! commit it last read, which is also how a document a source stopped
//! holding gets named and deleted.
//!
//! Every write goes through a SQL transaction that leaves the store in a
//! state a consumer may read — a document whole with its rows, edges and
//! problems, never a document with its rows deleted and not yet re-inserted.
//! That is what lets a doltlite commit land at any moment between them
//! (a checkpoint, the end of the run) without anyone checking what is
//! in it. How many documents share one transaction is a throughput choice
//! ([`IndexedMarkdownStore::begin_batch`]): each transaction rewrites every
//! page it touched (docs/dev/doltlite.md#what-a-write-costs).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use datalib_contact_schema::NormalizedContact;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_schema::contact_records::DDL as CONTACT_RECORDS_DDL;
use datalib_schema::datalib_nodes::{DatalibNode, DDL as DATALIB_NODES_DDL};
use datalib_schema::edges::DDL as EDGES_DDL;
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::render_cursor::{RenderCursorRow, DDL as RENDER_CURSOR_DDL};
use datalib_schema::render_inputs::{DDL as RENDER_INPUTS_DDL, INDEX_DDL as RENDER_INPUTS_INDEX};
use datalib_schema::source_photos::DDL as SOURCE_PHOTOS_DDL;

use crate::blocks;
use crate::grid_index::{DocumentUpdate, PieceFacts, RenderedDocument, WriteLock};
use crate::order_key::OrderKey;
use crate::problem::{self, ProblemRows, Severity};
use crate::processor::Emitted;
use datalib_etl::bulk::BulkUpsertable;
use datalib_sql::values::fetch as values;
use datalib_sql::{sql, sql_id, Sql};

/// File name inside a source's `render_markdown/`.
pub const STORE_FILE: &str = "indexed_markdown.doltlite_db";

const NODES_PROBLEMS_NAME: Sql = sql!(
    "etl.render.store.find_nodes_problems_name",
    "SELECT uuid, document_uuid, is_place, place_uuid FROM datalib_nodes \
     INDEXED BY sqlite_autoindex_datalib_nodes_1 \
     WHERE uuid IN (SELECT value FROM json_each(?))"
);
const PROBLEM_NODES_OF_STEP: Sql = sql!(
    "etl.render.store.read_problem_nodes_of_step",
    "SELECT * FROM problem_nodes WHERE step_id = ?"
);
const PROBLEM_NODES_OF_TABLES: Sql = sql!(
    "etl.render.store.list_problem_nodes_of_tables",
    "SELECT p.uuid FROM json_each(?) \
       CROSS JOIN problem_nodes p INDEXED BY problem_nodes_by_scope \
         ON p.scope_key >= json_each.value ->> 0 AND p.scope_key < json_each.value ->> 1 \
      WHERE p.step_id = ?"
);
const PROBLEM_NODES_HELD: Sql = sql!(
    "etl.render.store.read_problem_nodes_held",
    "SELECT * FROM problem_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
);
const ROWS_OF_PROBLEMS: Sql = sql!(
    "etl.render.store.read_rows_of_problems",
    "SELECT * FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
     WHERE uuid IN (SELECT value FROM json_each(?))"
);
/// What `remove_documents` deletes beside the rows
/// `grid_index::delete_document_rows` takes, and `put_nodes` before it
/// writes a page, the set bound as one JSON array.
const REMOVED_SECTIONS: Sql = sql!(
    "etl.render.store.delete_sections_of_documents",
    "DELETE FROM sections WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
const REMOVED_FOLDS: Sql = sql!(
    "etl.render.store.delete_folds_of_documents",
    "DELETE FROM folds WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
const REMOVED_KEPT: Sql = sql!(
    "etl.render.store.delete_kept_documents",
    "DELETE FROM kept_documents WHERE document_uuid IN (SELECT value FROM json_each(?))"
);
/// Every column of `sections`, in the order a `SectionRow` is read.
const SECTION_COLUMNS: [&str; 18] = [
    "document_uuid",
    "order_key",
    "uuid",
    "text",
    "text_form",
    "form",
    "heading",
    "link",
    "reactions",
    "replies",
    "replies_held",
    "addressed",
    "labels",
    "class",
    "aside",
    "branch",
    "unread",
    "author_named",
];

/// The pieces of these documents (`?1`) whose `(document_uuid, order_key)`
/// is not one of those kept (`?2`).
const GONE_SECTIONS: Sql = sql!(
    "etl.render.store.delete_sections_gone",
    "DELETE FROM sections \
     WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
       AND (document_uuid, order_key) NOT IN (SELECT value ->> 0, value ->> 1 FROM json_each(?2))"
);
const GONE_FOLDS: Sql = sql!(
    "etl.render.store.delete_folds_gone",
    "DELETE FROM folds \
     WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
       AND (document_uuid, order_key) NOT IN (SELECT value ->> 0, value ->> 1 FROM json_each(?2))"
);

/// A kept section as [`IndexedMarkdownStore::kept_sections`] reads it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct KeptSection {
    pub document_uuid: String,
    pub order_key: String,
    pub uuid: Option<String>,
    pub text: String,
    pub text_form: String,
    pub form: Option<String>,
    /// What the fold this piece opens says it holds, where it opens one.
    pub summary: Option<String>,
    pub addressed: Option<String>,
    pub labels: Option<String>,
    pub author: Option<String>,
    pub author_handle: Option<String>,
    pub created_at: Option<String>,
}

/// The columns of a [`KeptSection`], of the sections `$which` names.
macro_rules! kept_section {
    ($which:literal) => {
        concat!(
            "SELECT s.document_uuid, s.order_key, s.uuid, s.text, s.text_form, s.form, f.summary, \
                    s.addressed, \
                    s.labels, COALESCE(g.author, s.heading) AS author, \
                    g.author_handle, g.created_at \
             FROM sections s LEFT JOIN datalib_nodes g ON g.uuid = s.uuid \
             LEFT JOIN folds f INDEXED BY sqlite_autoindex_folds_1 \
               ON f.document_uuid = s.document_uuid AND f.order_key = s.order_key ",
            $which
        )
    };
}

impl KeptSection {
    fn piece(self) -> Result<datalib_search_index::text::Piece> {
        let addressed = self
            .addressed
            .as_deref()
            .and_then(datalib_schema::sections::parse_addressed)
            .unwrap_or_default()
            .into_iter()
            .map(|a| datalib_search_index::text::Addressed {
                role: a.role.as_str().to_string(),
                name: a.name,
                handle: a.handle,
            })
            .collect();
        let mut says = blocks::read(&self.text_form, &self.text).with_context(|| {
            format!(
                "piece {} of document {}",
                self.order_key, self.document_uuid
            )
        })?;
        if let Some(summary) = self.summary {
            says.insert(0, blocks::Block::Plain(summary));
        }
        let words = blocks::structured_words(&says);
        Ok(datalib_search_index::text::Piece {
            uuid: self.uuid,
            words: words.text,
            parts: words.parts,
            marks: words.marks,
            framed: self.form.is_none(),
            author: self.author,
            author_handle: self.author_handle,
            created_at: self.created_at,
            addressed,
            labels: self
                .labels
                .as_deref()
                .and_then(datalib_schema::sections::parse_labels)
                .unwrap_or_default(),
        })
    }
}

/// A document as the store keeps it beside its rows: its `node_renders`
/// row, and the source its document row names.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StoredDocument {
    pub document_uuid: String,
    pub source_id: String,
    pub renderer_version: Option<String>,
    pub render_unit_key: Option<String>,
    pub text_hash_blake3: Option<String>,
    pub front: Option<String>,
    pub heading: Option<String>,
}

/// The columns of a [`StoredDocument`], for a statement that joins
/// `node_renders r` to the document's row `g`; it keeps only documents.
macro_rules! stored_document {
    ($select:literal, $from:literal, $where:literal) => {
        concat!(
            "SELECT r.uuid AS document_uuid, g.source_id, r.renderer_version, \
                    r.render_unit_key, r.text_hash_blake3, r.front, r.heading",
            $select,
            " FROM ",
            $from,
            " JOIN datalib_nodes g INDEXED BY sqlite_autoindex_datalib_nodes_1 \
               ON g.uuid = r.uuid AND g.is_document = 1 ",
            $where
        )
    };
}

/// A document as the search index takes it: what the store keeps of it,
/// and the name and provider its document row shows.
#[derive(sqlx::FromRow)]
struct DocumentToIndex {
    #[sqlx(flatten)]
    row: StoredDocument,
    name: Option<String>,
    provider: String,
}

/// What the search index files a document under: its render's hash, its
/// front matter, where it sits and the drawing's version, so a change to any draws it again.
/// `None` for a document its renderer handed without sections, which has no
/// text kept.
fn index_key(
    row: &StoredDocument,
    places: &[datalib_search_index::text::Place],
) -> Option<datalib_search_index::IndexKey> {
    row.text_hash_blake3.as_deref().map(|hash| {
        datalib_search_index::IndexKey::drawn_now_of(hash, row.front.as_deref(), places)
    })
}

/// What a keyword pass reads of a render store ([`IndexedMarkdownStore::index_keys_since`]).
pub struct IndexKeys {
    /// The documents whose key may have moved: those still in the store
    /// are in `keys`, and one that is not has gone. `None` when `keys`
    /// holds every document's.
    pub named: Option<HashSet<String>>,
    pub keys: BTreeMap<String, Option<datalib_search_index::IndexKey>>,
}

/// The documents whose search key may have moved between two commits: a
/// document whose row, rows, filings, layout or pieces changed. A place
/// renamed or moved that documents sit under (a row in no document, or a
/// document's own row) moves every key below it, and the render store
/// keeps no index to find them by, so it reads every key. A place added
/// or removed moves none by itself: a document that sits under it moved,
/// and is named.
const SEARCH_DIFF: datalib_etl::doltlite_raw::DiffScanSpec<'static> =
    datalib_etl::doltlite_raw::DiffScanSpec {
        fanout_query: Some(
            "SELECT 1 FROM dolt_diff_datalib_nodes \
              WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type = 'modified' \
                AND (to_document_uuid IS NULL OR to_document_uuid = to_uuid) \
                AND (to_name IS NOT from_name OR to_kind IS NOT from_kind \
                     OR to_parent_uuid IS NOT from_parent_uuid) \
              LIMIT 1",
        ),
        render_unit_query: "
            SELECT DISTINCT document_uuid FROM (
                SELECT coalesce(to_document_uuid, from_document_uuid, to_uuid, from_uuid)
                         AS document_uuid
                  FROM dolt_diff_datalib_nodes
                 WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                UNION
                SELECT coalesce(to_document_uuid, from_document_uuid) AS document_uuid
                  FROM dolt_diff_node_filings
                 WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                UNION
                SELECT coalesce(to_uuid, from_uuid) AS document_uuid
                  FROM dolt_diff_node_renders
                 WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                UNION
                SELECT coalesce(to_document_uuid, from_document_uuid) AS document_uuid
                  FROM dolt_diff_sections
                 WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
            )
            WHERE document_uuid IS NOT NULL
        ",
    };

/// Part of a page, all of one kind, that names each uuid once.
enum Run<'a> {
    Documents(Vec<&'a RenderedDocument>),
    Nodes(Vec<&'a crate::grid_index::RenderedNode>),
    Updates(Vec<&'a DocumentUpdate>),
}

/// `page` cut, in order, where the kind changes or a uuid comes again.
fn runs(page: &[Emitted]) -> Vec<Run<'_>> {
    let mut out = Vec::new();
    for named_once in crate::grid_index::runs_named_once(page, Emitted::owner) {
        for run in
            named_once.chunk_by(|a, b| std::mem::discriminant(a) == std::mem::discriminant(b))
        {
            out.push(match &run[0] {
                Emitted::Document(_) => Run::Documents(
                    run.iter()
                        .filter_map(|e| match e {
                            Emitted::Document(md) => Some(md),
                            _ => None,
                        })
                        .collect(),
                ),
                Emitted::Node(_) => Run::Nodes(
                    run.iter()
                        .filter_map(|e| match e {
                            Emitted::Node(n) => Some(n),
                            _ => None,
                        })
                        .collect(),
                ),
                Emitted::Update(_) => Run::Updates(
                    run.iter()
                        .filter_map(|e| match e {
                            Emitted::Update(u) => Some(u),
                            _ => None,
                        })
                        .collect(),
                ),
            });
        }
    }
    out
}

/// The pieces of each document of a page that a renderer handed whole, as
/// the store keeps them. A document read back from the store carries the
/// hash of its text and no sections, and keeps the pieces it has.
struct Pieces<'a> {
    /// The documents whose pieces are replaced.
    replaced: Vec<&'a RenderedDocument>,
    sections: Vec<datalib_schema::sections::SectionRow>,
    folds: Vec<datalib_schema::folds::FoldRow>,
}

impl<'a> Pieces<'a> {
    /// The pieces of `page`, and the size of each node they name, which
    /// its row carries: worked out once for both.
    fn of(page: &[&'a RenderedDocument]) -> Result<(Self, PieceFacts)> {
        let replaced: Vec<&RenderedDocument> = page
            .iter()
            .copied()
            .filter(|md| md.rows.is_empty() || md.text_hash_blake3.is_none())
            .collect();
        let mut sections = Vec::new();
        let mut folds = Vec::new();
        let mut facts = PieceFacts::default();
        for md in replaced.iter().filter(|md| !md.rows.is_empty()) {
            let nodes: Vec<&str> = md.rows.iter().map(|r| r.uuid.as_str()).collect();
            let strays = crate::section::not_node_bodies(&md.document_uuid, &md.sections, &nodes);
            anyhow::ensure!(
                strays.is_empty(),
                "document {} (provider {}) has pieces that are not one node's body: {}",
                md.document_uuid,
                md.rows.first().map_or("", |r| r.provider.as_str()),
                strays.join("; ")
            );
            let keys = crate::section::order_keys(&md.document_uuid, &md.sections)?;
            let marks = crate::section::folds(&md.document_uuid, &md.sections, &keys);
            let stored = crate::section::stored(&md.document_uuid, &md.sections, &keys);
            facts.add(&md.document_uuid, &stored, &marks);
            sections.extend(stored);
            folds.extend(marks);
        }
        Ok((
            Pieces {
                replaced,
                sections,
                folds,
            },
            facts,
        ))
    }
}

/// Replace what the store keeps of the pieces of each document `pieces`
/// replaces, for a page whose documents are each named once. The grid
/// index keeps none, so this is the render store's own write beside
/// `grid_index::apply_page`. A renderer hands a document whole, so its
/// pieces replace the ones kept, even when it has none (a chat with no
/// messages): the pieces it no longer has go, and the rest are written
/// where they differ, so a piece kept as it was costs no write.
async fn put_sections(write_lock: &WriteLock, pieces: Pieces<'_>) -> Result<()> {
    let Pieces {
        replaced,
        sections,
        folds,
    } = pieces;
    if replaced.is_empty() {
        return Ok(());
    }
    let mut guard = write_lock.acquire().await?;
    let conn: &mut sqlx::SqliteConnection = guard.conn();
    let set = serde_json::to_string(
        &replaced
            .iter()
            .map(|md| md.document_uuid.as_str())
            .collect::<Vec<_>>(),
    )?;
    REMOVED_KEPT
        .query()
        .bind(&set)
        .execute(&mut *conn)
        .await
        .context("forget that these documents were kept")?;
    let section_keys: Vec<(&str, &str)> = sections
        .iter()
        .map(|r| (r.document_uuid.as_str(), r.order_key.as_str()))
        .collect();
    let fold_keys: Vec<(&str, &str)> = folds
        .iter()
        .map(|r| (r.document_uuid.as_str(), r.order_key.as_str()))
        .collect();
    for (gone, keys) in [
        (GONE_SECTIONS, serde_json::to_string(&section_keys)?),
        (GONE_FOLDS, serde_json::to_string(&fold_keys)?),
    ] {
        gone.query()
            .bind(&set)
            .bind(&keys)
            .execute(&mut *conn)
            .await
            .context("delete the pieces these documents no longer have")?;
    }
    upsert_folds(conn, &folds).await?;
    upsert_sections(conn, &sections).await
}

/// Writes `folds`, each where it differs from what the store holds.
async fn upsert_folds(
    conn: &mut sqlx::SqliteConnection,
    folds: &[datalib_schema::folds::FoldRow],
) -> Result<()> {
    let (head, tail) = crate::grid_index::upsert_where_differs(
        "folds",
        &["document_uuid", "order_key"],
        &["document_uuid", "order_key", "class", "summary"],
    );
    values(
        conn,
        sql_id!("etl.render.store.upsert_folds"),
        &head,
        4,
        &tail,
        folds,
        |q, r| {
            q.bind(&r.document_uuid)
                .bind(&r.order_key)
                .bind(&r.class)
                .bind(&r.summary)
        },
    )
    .await
    .context("store folds")?;
    Ok(())
}

/// Writes `sections`, each where it differs from what the store holds.
async fn upsert_sections(
    conn: &mut sqlx::SqliteConnection,
    sections: &[datalib_schema::sections::SectionRow],
) -> Result<()> {
    let (head, tail) = crate::grid_index::upsert_where_differs(
        "sections",
        &["document_uuid", "order_key"],
        &SECTION_COLUMNS,
    );
    values(
        conn,
        sql_id!("etl.render.store.upsert_sections"),
        &head,
        SECTION_COLUMNS.len(),
        &tail,
        sections,
        |q, row| {
            q.bind(&row.document_uuid)
                .bind(&row.order_key)
                .bind(&row.uuid)
                .bind(&row.text)
                .bind(&row.text_form)
                .bind(&row.form)
                .bind(&row.heading)
                .bind(&row.link)
                .bind(&row.reactions)
                .bind(row.replies)
                .bind(row.replies_held)
                .bind(&row.addressed)
                .bind(&row.labels)
                .bind(&row.class)
                .bind(row.aside)
                .bind(&row.branch)
                .bind(row.unread)
                .bind(row.author_named)
        },
    )
    .await
    .context("store sections")?;
    Ok(())
}

/// Where a page of a document starts ([`IndexedMarkdownStore::document_page`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageAsk {
    /// The first page.
    Start,
    /// The page around the piece of this item; the first page when the
    /// document has no piece of it.
    At(String),
    /// The page from this cursor on.
    After(OrderKey),
    /// The page ending just before this cursor.
    Before(OrderKey),
}

/// A page of a document: its nodes, drawn, and the cursors either side
/// of them, `None` where the page reaches that end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentPage {
    pub nodes: Vec<crate::layout::Node>,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// What a document's layout reads of each of its pieces
/// ([`crate::layout::Placed`]).
#[derive(sqlx::FromRow)]
struct PlacedRow {
    order_key: String,
    aside: bool,
    branch: Option<String>,
    unread: bool,
    author_named: bool,
}

/// A document as it is laid out ([`crate::layout`]): the heading its
/// reader draws, where it has one, and its outline. `None` for a document
/// the store does not hold, or holds no pieces of and draws no heading
/// over.
async fn outline_of(
    pool: &SqlitePool,
    document_uuid: &str,
) -> Result<Option<(Option<crate::layout::Heading>, crate::layout::Outline)>> {
    let heading: Option<(Option<String>, Option<String>)> = sql!(
        "etl.render.store.read_document_heading",
        "SELECT r.heading, g.source_url FROM node_renders r \
         JOIN datalib_nodes g INDEXED BY sqlite_autoindex_datalib_nodes_1 ON g.uuid = r.uuid \
         WHERE r.uuid = ?"
    )
    .query_as()
    .bind(document_uuid)
    .fetch_optional(pool)
    .await
    .context("read a document's heading")?;
    let heading = heading.and_then(|(text, source_url)| {
        Some(crate::layout::Heading {
            text: text?,
            document_uuid: document_uuid.to_string(),
            source_url,
        })
    });
    let placed: Vec<PlacedRow> = sql!(
        "etl.render.store.read_document_placement",
        "SELECT order_key, aside, branch, unread, author_named FROM sections \
         WHERE document_uuid = ? ORDER BY order_key"
    )
    .query_as()
    .bind(document_uuid)
    .fetch_all(pool)
    .await
    .context("read how a document's pieces are placed")?;
    if placed.is_empty() && heading.is_none() {
        return Ok(None);
    }
    let folds: Vec<datalib_schema::folds::FoldRow> = sql!(
        "etl.render.store.read_document_folds",
        "SELECT document_uuid, order_key, class, summary FROM folds \
         WHERE document_uuid = ? ORDER BY order_key"
    )
    .query_as()
    .bind(document_uuid)
    .fetch_all(pool)
    .await
    .context("read a document's folds")?;
    let folds = crate::layout::folds_at(&folds);
    let pieces: Vec<crate::layout::Placed> = placed
        .into_iter()
        .map(|p| {
            let row = datalib_schema::sections::SectionRow {
                order_key: p.order_key,
                aside: p.aside,
                branch: p.branch,
                unread: p.unread,
                author_named: p.author_named,
                ..Default::default()
            };
            crate::layout::Placed::of(&row, &folds)
        })
        .collect();
    let outline = crate::layout::Outline::new(heading.is_some(), &pieces);
    Ok(Some((heading, outline)))
}

/// A page of a document drawn: the pieces it names read from the store,
/// with the nodes their items draw from (each item's own and each of
/// its reactions').
async fn draw_page(
    pool: &SqlitePool,
    document_uuid: &str,
    heading: Option<&crate::layout::Heading>,
    page: &crate::layout::Page<'_>,
) -> Result<Vec<crate::layout::Node>> {
    let Some((first, last)) = page.reads() else {
        return crate::layout::draw(page, heading, &HashMap::new(), &HashMap::new());
    };
    // The column list is a constant; every value is bound.
    let sections: Vec<datalib_schema::sections::SectionRow> = Sql::dynamic(
        sql_id!("etl.render.store.read_sections_in_range"),
        format!(
            "SELECT {} FROM sections \
             WHERE document_uuid = ? AND order_key BETWEEN ? AND ? ORDER BY order_key",
            SECTION_COLUMNS.join(", ")
        ),
    )
    .query_as()
    .bind(document_uuid)
    .bind(first)
    .bind(last)
    .fetch_all(pool)
    .await
    .context("read a document's sections")?;
    let uuids: Vec<String> = sections
        .iter()
        .filter(|s| s.form.is_some())
        .flat_map(|s| {
            let reactions = s
                .reactions
                .as_deref()
                .and_then(datalib_schema::sections::parse_reactions)
                .unwrap_or_default();
            s.uuid
                .clone()
                .into_iter()
                .chain(reactions.into_iter().map(|r| r.uuid))
        })
        .collect();
    let rows: Vec<crate::item::RowFacts> = sql!(
        "etl.render.store.read_item_rows",
        "SELECT uuid, author, author_handle, created_at, item_count FROM datalib_nodes \
         WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(serde_json::to_string(&uuids)?)
    .fetch_all(pool)
    .await
    .context("read the rows of a document's items")?;
    let rows = rows.into_iter().map(|r| (r.uuid.clone(), r)).collect();
    let sections = sections
        .into_iter()
        .map(|s| (s.order_key.clone(), s))
        .collect();
    crate::layout::draw(page, heading, &sections, &rows)
}

pub fn path_for(rendered_root: &Path) -> PathBuf {
    rendered_root.join(STORE_FILE)
}

/// Every `CREATE TABLE` this store holds, in creation order.
///
/// One list so the DDL pass cannot cover a different set than the
/// schema check — the same reason `grid_index::index_ddl` exists.
/// This store's DDL as of rung `version` of its [`LADDER`]: without the
/// tables a later rung adds, and with those a later one retires.
fn store_ddl_at(version: u32) -> Vec<&'static str> {
    every_table()
        .filter(|(table, _)| {
            LADDERED
                .iter()
                .all(|&(rung, added)| added != *table || rung <= version)
                && RETIRED
                    .iter()
                    .all(|&(rung, gone)| gone != *table || rung > version)
        })
        .map(|(table, ddl)| {
            RESHAPED
                .iter()
                .find(|&&(rung, reshaped, _)| reshaped == table && version < rung)
                .map_or(ddl, |&(_, _, before)| before)
        })
        .chain(std::iter::once(RENDER_INPUTS_INDEX))
        .collect()
}

fn store_ddl() -> Vec<&'static str> {
    store_ddl_at(datalib_store_meta::ladder::top(LADDER))
}

/// The tables [`LADDER`] adds, each with the rung that adds it. They are
/// filled from what a store already holds, so a store rendered before
/// them climbs to them in place rather than rendering again.
const LADDERED: &[(u32, &str)] = &[
    (1, "document_sizes"),
    (2, "problem_nodes"),
    (2, "kept_documents"),
];

/// The tables [`LADDER`] retires, each with the rung that does. The
/// owner's open drops them ([`IndexedMarkdownStore::open`]).
const RETIRED: &[(u32, &str)] = &[(4, "problems"), (4, "entity_items"), (7, "document_sizes")];

/// The tables [`LADDER`] makes again in a new shape, each with the rung
/// that does and its DDL below that rung.
const RESHAPED: &[(u32, &str, &str)] = &[
    (5, "sections", SECTIONS_KEYED_BY_POSITION),
    (5, "folds", FOLDS_KEYED_BY_POSITION),
    (6, "datalib_nodes", NODES_WITH_MESSAGE_INDEX),
    (8, "datalib_nodes", NODES_WITH_BODY_HASH),
];

const SECTIONS_KEYED_BY_POSITION: &str = "CREATE TABLE IF NOT EXISTS sections (\n    document_uuid TEXT NOT NULL,\n    seq INTEGER NOT NULL,\n    uuid TEXT,\n    text TEXT NOT NULL,\n    text_form TEXT NOT NULL,\n    form TEXT,\n    heading TEXT,\n    link TEXT,\n    reactions TEXT,\n    replies INTEGER,\n    replies_held INTEGER,\n    aside INTEGER NOT NULL,\n    branch TEXT,\n    unread INTEGER NOT NULL,\n    author_named INTEGER NOT NULL,\n    addressed TEXT,\n    labels TEXT,\n    class TEXT,\n    PRIMARY KEY (document_uuid, seq)\n)";

const NODES_WITH_MESSAGE_INDEX: &str = "CREATE TABLE IF NOT EXISTS datalib_nodes (\n    uuid TEXT NOT NULL,\n    provider TEXT NOT NULL,\n    kind TEXT NOT NULL,\n    source_label TEXT NOT NULL,\n    created_at TEXT,\n    created_at_utc TEXT,\n    modified_at TEXT,\n    modified_at_utc TEXT,\n    touched_at TEXT,\n    touched_at_utc TEXT,\n    is_document INTEGER NOT NULL,\n    author TEXT,\n    author_handle TEXT,\n    email TEXT,\n    phone TEXT,\n    name TEXT,\n    parent_uuid TEXT,\n    sort_key TEXT NOT NULL,\n    place_uuid TEXT,\n    message_index INTEGER,\n    preview TEXT NOT NULL,\n    body_hash_blake3 TEXT NOT NULL,\n    source_id TEXT,\n    source_url TEXT,\n    upstream_id TEXT,\n    upstream_entity_kind TEXT,\n    upstream_account TEXT,\n    document_uuid TEXT,\n    size_bytes INTEGER,\n    item_count INTEGER,\n    diff_status TEXT,\n    diff_changed_columns TEXT,\n    supplied_terms TEXT,\n    people TEXT,\n    image TEXT,\n    h3 INTEGER,\n    search_key TEXT,\n    is_place INTEGER DEFAULT 0 NOT NULL,\n    PRIMARY KEY (uuid)\n)";

const NODES_WITH_BODY_HASH: &str = "CREATE TABLE IF NOT EXISTS datalib_nodes (\n    uuid TEXT NOT NULL,\n    provider TEXT NOT NULL,\n    kind TEXT NOT NULL,\n    source_label TEXT NOT NULL,\n    created_at TEXT,\n    created_at_utc TEXT,\n    modified_at TEXT,\n    modified_at_utc TEXT,\n    touched_at TEXT,\n    touched_at_utc TEXT,\n    is_document INTEGER NOT NULL,\n    author TEXT,\n    author_handle TEXT,\n    email TEXT,\n    phone TEXT,\n    name TEXT,\n    parent_uuid TEXT,\n    sort_key TEXT NOT NULL,\n    place_uuid TEXT,\n    preview TEXT NOT NULL,\n    body_hash_blake3 TEXT NOT NULL,\n    source_id TEXT,\n    source_url TEXT,\n    upstream_id TEXT,\n    upstream_entity_kind TEXT,\n    upstream_account TEXT,\n    document_uuid TEXT,\n    size_bytes INTEGER,\n    item_count INTEGER,\n    diff_status TEXT,\n    diff_changed_columns TEXT,\n    supplied_terms TEXT,\n    people TEXT,\n    image TEXT,\n    h3 INTEGER,\n    search_key TEXT,\n    is_place INTEGER DEFAULT 0 NOT NULL,\n    PRIMARY KEY (uuid)\n)";

const FOLDS_KEYED_BY_POSITION: &str = "CREATE TABLE IF NOT EXISTS folds (\n    document_uuid TEXT NOT NULL,\n    seq INTEGER NOT NULL,\n    class TEXT,\n    summary TEXT,\n    PRIMARY KEY (document_uuid, seq)\n)";

/// The render store's migration ladder (`etl/README.md` § "The migration
/// ladder"). Every other change to its tables renders the source again.
pub const LADDER: &[datalib_store_meta::Migration] = &[
    datalib_store_meta::Migration {
        version: 1,
        name: "document_sizes holds each document's text bytes",
        apply: |conn| {
            Box::pin(async move {
                Sql::ddl(
                    sql_id!("etl.render.store.create_document_sizes"),
                    DOCUMENT_SIZES_OF_AN_EARLIER_BUILD.1,
                )
                .query()
                .execute(&mut *conn)
                .await?;
                sql!(
                    "etl.render.store.fill_document_sizes",
                    "INSERT INTO document_sizes (document_uuid, text_bytes) \
                     SELECT document_uuid, SUM(length(CAST(text AS BLOB))) FROM sections \
                     GROUP BY document_uuid"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    datalib_store_meta::Migration {
        version: 2,
        name:
            "problem_nodes holds what only a problem's row has, kept_documents what a render kept",
        apply: |conn| {
            Box::pin(async move {
                for (id, ddl) in [
                    (
                        sql_id!("etl.render.store.create_problem_nodes"),
                        datalib_schema::problem_nodes::DDL[0].1,
                    ),
                    (
                        sql_id!("etl.render.store.create_kept_documents"),
                        datalib_schema::kept_documents::DDL[0].1,
                    ),
                ] {
                    Sql::ddl(id, ddl).query().execute(&mut *conn).await?;
                }
                // The owner's open files the problems as nodes after the
                // climb (`file_the_problems`).
                sql!(
                    "etl.render.store.fill_kept_documents",
                    "INSERT INTO kept_documents (document_uuid) \
                     SELECT uuid FROM node_renders WHERE uuid IN ( \
                         SELECT scope_key FROM problems \
                          WHERE scope_kind = 'markdown' AND stage = 'render' \
                            AND reason IN ('render_failed', 'no_document'))"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    datalib_store_meta::Migration {
        version: 3,
        name: "the render files its download's problems",
        // The raw store has them, so the step's next run files them
        // ([`RERUN_BELOW`]).
        apply: |_conn| Box::pin(async { Ok(()) }),
    },
    datalib_store_meta::Migration {
        version: 4,
        name: "a problem is kept once, as its node",
        // The owner's open drops `problems` and `entity_items`, after it
        // has filed what a store from below rung 2 holds in the first.
        apply: |_conn| Box::pin(async { Ok(()) }),
    },
    datalib_store_meta::Migration {
        version: 5,
        name: "a piece is keyed by its order key, not its position",
        // A piece at position `seq` takes `OrderKey::position(seq)`: `i`,
        // then `seq` with its sign bit flipped, in 16 hex digits.
        apply: |conn| {
            Box::pin(async move {
                let steps = [
                    sql!(
                        "etl.render.store.move_sections_keyed_by_position_aside",
                        "ALTER TABLE sections RENAME TO sections__keyed_by_position"
                    ),
                    Sql::ddl(
                        sql_id!("etl.render.store.create_sections_keyed_by_order_key"),
                        datalib_schema::sections::DDL[0].1,
                    ),
                    sql!(
                        "etl.render.store.key_sections_by_order_key",
                        "INSERT INTO sections (document_uuid, order_key, uuid, text, text_form, \
                             form, heading, link, reactions, replies, replies_held, aside, \
                             branch, unread, author_named, addressed, labels, class) \
                         SELECT document_uuid, 'i8' || printf('%015x', seq), uuid, text, \
                             text_form, form, heading, link, reactions, replies, replies_held, \
                             aside, branch, unread, author_named, addressed, labels, class \
                         FROM sections__keyed_by_position"
                    ),
                    sql!(
                        "etl.render.store.drop_sections_keyed_by_position",
                        "DROP TABLE sections__keyed_by_position"
                    ),
                    sql!(
                        "etl.render.store.move_folds_keyed_by_position_aside",
                        "ALTER TABLE folds RENAME TO folds__keyed_by_position"
                    ),
                    Sql::ddl(
                        sql_id!("etl.render.store.create_folds_keyed_by_order_key"),
                        datalib_schema::folds::DDL[0].1,
                    ),
                    sql!(
                        "etl.render.store.key_folds_by_order_key",
                        "INSERT INTO folds (document_uuid, order_key, class, summary) \
                         SELECT document_uuid, 'i8' || printf('%015x', seq), class, summary \
                         FROM folds__keyed_by_position"
                    ),
                    sql!(
                        "etl.render.store.drop_folds_keyed_by_position",
                        "DROP TABLE folds__keyed_by_position"
                    ),
                ];
                for step in steps {
                    step.query().execute(&mut *conn).await?;
                }
                Ok(())
            })
        },
    },
    datalib_store_meta::Migration {
        version: 6,
        name: "a node holds no position among its document's",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "etl.render.store.drop_message_index",
                    "ALTER TABLE datalib_nodes DROP COLUMN message_index"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    datalib_store_meta::Migration {
        version: 7,
        name: "a node's size is its piece's",
        // The owner's open drops `document_sizes`: what it summed, the
        // nodes' sizes now sum.
        apply: |conn| {
            Box::pin(async move {
                for step in [
                    sql!(
                        "etl.render.store.clear_node_sizes",
                        "UPDATE datalib_nodes SET size_bytes = NULL WHERE size_bytes IS NOT NULL"
                    ),
                    sql!(
                        "etl.render.store.size_nodes_by_their_pieces",
                        "UPDATE datalib_nodes SET size_bytes = p.bytes \
                           FROM (SELECT document_uuid, uuid, length(CAST(text AS BLOB)) AS bytes \
                                   FROM sections WHERE uuid IS NOT NULL) p \
                          WHERE datalib_nodes.uuid = p.uuid \
                            AND datalib_nodes.document_uuid = p.document_uuid"
                    ),
                ] {
                    step.query().execute(&mut *conn).await?;
                }
                Ok(())
            })
        },
    },
    datalib_store_meta::Migration {
        version: 8,
        name: "a node keeps no hash of its text",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "etl.render.store.drop_body_hash",
                    "ALTER TABLE datalib_nodes DROP COLUMN body_hash_blake3"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
];

/// A store climbing from below this rung of its [`LADDER`] holds less than
/// its step's next run writes, so `--prepare` asks for that run: where the
/// download has nothing new, no other run would come.
pub const RERUN_BELOW: u32 = 3;

/// The DDL of the tables [`RETIRED`] names, as the builds that had them
/// spelled it: part of the shape a store at an earlier rung records.
const PROBLEMS_OF_AN_EARLIER_BUILD: (&str, &str) = ("problems", problem::TABLE_OF_EARLIER_BUILDS);
const ENTITY_ITEMS_OF_AN_EARLIER_BUILD: (&str, &str) = (
    "entity_items",
    "CREATE TABLE IF NOT EXISTS entity_items (\n    entity_key TEXT PRIMARY KEY NOT NULL,\n    item_uuid TEXT NOT NULL\n)",
);
const DOCUMENT_SIZES_OF_AN_EARLIER_BUILD: (&str, &str) = (
    "document_sizes",
    "CREATE TABLE IF NOT EXISTS document_sizes (\n    document_uuid TEXT NOT NULL,\n    text_bytes INTEGER NOT NULL,\n    PRIMARY KEY (document_uuid)\n)",
);

/// `(table, CREATE TABLE)` for every table this store holds but
/// `_datalib_meta`, in creation order.
pub(crate) fn store_tables() -> impl Iterator<Item = (&'static str, &'static str)> {
    every_table().filter(|(table, _)| !RETIRED.iter().any(|(_, gone)| gone == table))
}

/// [`store_tables`] and the [`RETIRED`] ones, each where it was made.
fn every_table() -> impl Iterator<Item = (&'static str, &'static str)> {
    DATALIB_NODES_DDL
        .iter()
        .chain(EDGES_DDL.iter())
        .chain(datalib_schema::node_filings::DDL.iter())
        .chain(datalib_schema::node_renders::DDL.iter())
        .chain(datalib_schema::sections::DDL.iter())
        .chain(datalib_schema::folds::DDL.iter())
        .chain(std::iter::once(&DOCUMENT_SIZES_OF_AN_EARLIER_BUILD))
        .chain(CONTACT_RECORDS_DDL.iter())
        .chain(SOURCE_PHOTOS_DDL.iter())
        .chain(datalib_schema::row_images::DDL.iter())
        .chain(std::iter::once(&PROBLEMS_OF_AN_EARLIER_BUILD))
        .chain(datalib_schema::problem_nodes::DDL.iter())
        .chain(datalib_schema::kept_documents::DDL.iter())
        .chain(std::iter::once(&ENTITY_ITEMS_OF_AN_EARLIER_BUILD))
        .chain(RENDER_CURSOR_DDL.iter())
        .chain(RENDER_INPUTS_DDL.iter())
        .copied()
}

const SECTIONS_BY_NODE: &str =
    "CREATE INDEX IF NOT EXISTS sections_by_node ON sections (document_uuid, uuid)";
const EDGES_BY_SRC_ANCHOR: &str = "CREATE INDEX IF NOT EXISTS edges_by_src_anchor \
     ON edges (src_document_uuid, src_anchor_uuid)";

/// Indexes that change no row, so they stay out of [`schema_hash`] and
/// are recorded apart ([`shape`]): adding one must not re-render every
/// source. `open` creates them.
fn lookup_indexes() -> impl Iterator<Item = &'static str> {
    crate::grid_index::DOCUMENT_LOOKUP_INDEXES
        .iter()
        .copied()
        .chain([
            // The render asks it at every checkpoint (`documents_for_render_units`).
            datalib_schema::node_renders::BY_RENDER_UNIT_INDEX,
            // Writing a document again files its problems again.
            "CREATE INDEX IF NOT EXISTS problem_nodes_by_scope ON problem_nodes (scope_key)",
            // Every render pass asks it once per download problem.
            "CREATE INDEX IF NOT EXISTS nodes_by_upstream_key \
             ON datalib_nodes (upstream_entity_kind, upstream_id)",
            // A document update reads and replaces the pieces of the
            // nodes it names, and the edges from them (`update`).
            SECTIONS_BY_NODE,
            EDGES_BY_SRC_ANCHOR,
        ])
}

const GRID_ROW_BY_UPSTREAM: Sql = sql!(
    "etl.render.store.find_row_by_upstream_key",
    "SELECT uuid FROM datalib_nodes \
     INDEXED BY nodes_by_upstream_key \
     WHERE upstream_entity_kind = ? AND upstream_id = ? LIMIT 1"
);

const DOCUMENTS_FOR_RENDER_UNITS: Sql = sql!(
    "etl.render.store.list_owners_of_render_units",
    "SELECT render_unit_key, uuid \
     FROM node_renders INDEXED BY node_renders_by_render_unit \
     WHERE render_unit_key IN (SELECT value FROM json_each(?1))"
);

/// What the render step folds into its params, so a change to any
/// render-store table re-renders every source: the store's tables less
/// what its [`LADDER`] adds, which a store reaches in place. Nobody has to
/// remember a bump, and a column added to `datalib_nodes` is not `NULL` on
/// every row rendered before it.
pub fn schema_hash() -> String {
    shape_at(0).tables
}

/// This store's whole shape, its lookup indexes included: what its owner
/// records and what [`IndexedMarkdownStore::open_for_reading`] requires.
pub fn shape() -> datalib_store_meta::Shape {
    shape_at(datalib_store_meta::ladder::top(LADDER))
}

/// The shape a store this build wrote records at rung `version` of its
/// [`LADDER`]: one recording it climbs to [`shape`] in its owner's open.
pub fn shape_at(version: u32) -> datalib_store_meta::Shape {
    let indexes: Vec<&str> = lookup_indexes().collect();
    datalib_etl::doltlite_raw::derived_shape_at(&store_ddl_at(version), &indexes, version)
}

/// One raw row a render unit's render asked for, found or not.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Input {
    /// A table of the raw store, bare name.
    pub table: String,
    /// Its primary key as text; a composite key's columns in
    /// the key's order, joined by `|` — see [`join_key`].
    pub id: String,
}

/// `inputs` as one JSON array of `[table, id]` pairs, to bind.
fn input_pairs(inputs: &[Input]) -> Result<String> {
    let pairs: Vec<[&str; 2]> = inputs
        .iter()
        .map(|i| [i.table.as_str(), i.id.as_str()])
        .collect();
    Ok(serde_json::to_string(&pairs)?)
}

/// The `input_id` that stands for every row of a table: a render unit that
/// reads a table whole declares this rather than each key.
pub const WHOLE_TABLE: &str = "*";

impl Input {
    pub fn new(table: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            id: id.into(),
        }
    }

    pub fn whole_table(table: impl Into<String>) -> Self {
        Self::new(table, WHOLE_TABLE)
    }
}

/// How a composite primary key is rendered as one `input_id`, on both
/// sides: the provider declaring it and the driver reading the diff.
pub fn join_key(parts: &[String]) -> String {
    parts.join("|")
}

/// A source's render output store, open for writing.
///
/// The pool is one connection wide and a transaction holds it, so every
/// read the driver may issue inside one goes through the write lock —
/// which hands back the held connection — rather than the pool, which
/// would wait on itself.
/// What a render store holds, whole store: its documents, and the items
/// they count between them — messages, readings, events — which is the
/// number that says how much of a source has arrived.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Holdings {
    pub documents: i64,
    pub items: i64,
}

pub struct IndexedMarkdownStore {
    pool: SqlitePool,
    write_lock: WriteLock,
    path: PathBuf,
    /// The run-pinned "now" stamped onto problem rows — see
    /// [`Self::with_now`].
    now: String,
    /// The commit a reader was opened at; `None` for the owner's handle.
    pin: Option<datalib_etl::pin::Pin>,
    /// Whose problems the owner files; `None` for a reader, which files
    /// none.
    finder: Option<Finder>,
}

/// Those of `uuids` the store holds, by uuid.
async fn held_nodes(
    conn: &mut sqlx::SqliteConnection,
    uuids: &BTreeSet<&str>,
) -> Result<HashMap<String, problem::HeldNode>> {
    if uuids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(NODES_PROBLEMS_NAME
        .query_as::<problem::HeldNode>()
        .bind(serde_json::to_string(uuids)?)
        .fetch_all(conn)
        .await
        .context("find the nodes the problems name")?
        .into_iter()
        .map(|n| (n.uuid.clone(), n))
        .collect())
}

/// Those of the problems `uuids` the store holds, by uuid.
async fn held_problems(
    conn: &mut sqlx::SqliteConnection,
    uuids: &BTreeSet<String>,
) -> Result<HashMap<String, ProblemRows>> {
    if uuids.is_empty() {
        return Ok(HashMap::new());
    }
    let own: Vec<ProblemNodeRow> = PROBLEM_NODES_HELD
        .query_as()
        .bind(serde_json::to_string(uuids)?)
        .fetch_all(&mut *conn)
        .await
        .context("read the problems about to be rewritten")?;
    held_problems_of(conn, own).await
}

/// `own` with the node of each. One whose node went with the document it
/// was filed in is not held.
async fn held_problems_of(
    conn: &mut sqlx::SqliteConnection,
    own: Vec<ProblemNodeRow>,
) -> Result<HashMap<String, ProblemRows>> {
    let uuids: Vec<&str> = own.iter().map(|p| p.uuid.as_str()).collect();
    let mut nodes: HashMap<String, DatalibNode> = ROWS_OF_PROBLEMS
        .query_as::<DatalibNode>()
        .bind(serde_json::to_string(&uuids)?)
        .fetch_all(conn)
        .await
        .context("read the nodes of the problems held")?
        .into_iter()
        .map(|n| (n.uuid.clone(), n))
        .collect();
    Ok(own
        .into_iter()
        .filter_map(|own| {
            let node = nodes.remove(&own.uuid)?;
            Some((own.uuid.clone(), ProblemRows { node, own }))
        })
        .collect())
}

/// What a problem's rows say of the step that found it.
struct Finder {
    step_id: String,
    provider: Provider,
}

/// Run a future to completion from a synchronous caller.
///
/// Without a runtime to join, the future runs on one process-wide
/// runtime rather than a fresh one per call. A per-call runtime is
/// dropped as soon as the future completes, and sqlx returns a
/// checked-out connection to its pool from a task *spawned* at drop
/// (`PoolConnection::drop`): kill the runtime first and that task never
/// runs, the pool never gets the connection back, and the next `acquire` opens
/// a second connection to the same doltlite file while the first is
/// still closing on its worker thread — two live handles on one store,
/// surfacing as `database is locked` under load.
pub fn blocking<F: std::future::Future>(fut: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(fut)),
        Err(_) => fallback_runtime().block_on(fut),
    }
}

fn fallback_runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build a runtime for blocking store calls")
    })
}

impl IndexedMarkdownStore {
    /// `provider` is the source's, for the rows this store writes itself:
    /// its problems' ([`Self::put_problems`]).
    pub fn open(rendered_root: &Path, provider: Provider) -> Result<Self> {
        std::fs::create_dir_all(rendered_root)
            .with_context(|| format!("mkdir -p {}", rendered_root.display()))?;
        let path = path_for(rendered_root);
        let indexes: Vec<&str> = lookup_indexes().collect();
        let pool = blocking(datalib_etl::doltlite_raw::open_derived_laddered(
            &path,
            &store_ddl(),
            &indexes,
            datalib_etl::doltlite_raw::StoreKind::Render,
            LADDER,
            shape_at,
        ))
        .with_context(|| format!("open indexed markdown store {}", path.display()))?;
        let step_id = datalib_store_meta::step_of(&path)
            .with_context(|| format!("{} is in no step's tree", path.display()))?;
        let store = Self {
            write_lock: WriteLock::new(pool.clone()),
            pool,
            path,
            now: datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339_secs(),
            pin: None,
            finder: Some(Finder { step_id, provider }),
        };
        store.drop_tables_of_earlier_builds()?;
        Ok(store)
    }

    /// Drops every table [`store_tables`] does not name, in one commit, so
    /// a build that retires a table writes no code to remove it. What a
    /// re-render could not work out again is taken from them first.
    fn drop_tables_of_earlier_builds(&self) -> Result<()> {
        let held: Vec<String> = blocking(
            sql!(
                "etl.render.store.list_tables",
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                   AND name NOT LIKE 'sqlite_%' AND name <> '_datalib_meta' ORDER BY name"
            )
            .query_scalar()
            .fetch_all(&self.pool),
        )
        .context("list the render store's tables")?;
        let ours: HashSet<&str> = store_tables().map(|(table, _)| table).collect();
        let old: Vec<String> = held
            .into_iter()
            .filter(|table| !ours.contains(table.as_str()))
            .collect();
        if old.is_empty() {
            return Ok(());
        }
        self.carry_the_documents(&old)?;
        if old.iter().any(|table| table == "problems") {
            self.file_the_problems()?;
        }
        if old.iter().any(|table| table == "source_measurements") {
            self.remove_the_storage_reports()?;
        }
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            for table in &old {
                // Audited: the name is quoted.
                Sql::dynamic(
                    sql_id!("etl.render.store.drop_table_of_earlier_build"),
                    format!(
                        "DROP TABLE {}",
                        datalib_etl::doltlite_raw::quote_ident(table)
                    ),
                )
                .query()
                .execute(&mut **guard.conn())
                .await
                .with_context(|| format!("drop an earlier build's {table}"))?;
            }
            anyhow::Ok(())
        })?;
        self.commit(&format!(
            "drop the tables of earlier builds: {}",
            old.join(", ")
        ))?;
        Ok(())
    }

    /// An earlier build kept its documents in a table of their own:
    /// `markdowns`, later `documents`. Their ids go into `node_renders`,
    /// where the sweep after the re-render finds the documents the walk no
    /// longer produces.
    fn carry_the_documents(&self, old: &[String]) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            for (table, carry) in [
                (
                    "markdowns",
                    sql!(
                        "etl.render.store.carry_markdowns_into_node_renders",
                        "INSERT OR IGNORE INTO node_renders (uuid) \
                         SELECT markdown_uuid FROM markdowns"
                    ),
                ),
                (
                    "documents",
                    sql!(
                        "etl.render.store.carry_documents_into_node_renders",
                        "INSERT OR IGNORE INTO node_renders (uuid) \
                         SELECT document_uuid FROM documents"
                    ),
                ),
            ] {
                if old.iter().any(|t| t == table) {
                    carry
                        .query()
                        .execute(&mut **guard.conn())
                        .await
                        .with_context(|| {
                            format!("carry an earlier build's {table} into node_renders")
                        })?;
                }
            }
            anyhow::Ok(())
        })
    }

    /// An earlier build showed what it kept in `source_measurements` as a
    /// "Source Size" document. A source that renders nothing walks no
    /// documents, so no sweep would ever reach its report.
    fn remove_the_storage_reports(&self) -> Result<()> {
        let reports: Vec<String> = blocking(
            sql!(
                "etl.render.store.list_storage_reports",
                "SELECT document_uuid FROM grid_rows \
                 WHERE is_document = 1 AND kind = 'Source Size'"
            )
            .query_scalar()
            .fetch_all(&self.pool),
        )
        .context("list an earlier build's storage reports")?;
        self.remove_documents(&reports)?;
        Ok(())
    }

    /// Open somebody else's render store to read it.
    ///
    /// The index is not this store's owner — the render step is — so this goes
    /// through [`datalib_etl::doltlite_raw::open_reader`] and performs none of the
    /// writes [`Self::open`] does on the way in. Read that function's note for
    /// what those are and why they are a hazard here specifically.
    ///
    /// Pinned at open — at `commit`, or HEAD — so every read through this
    /// handle names one commit: `changed_since`'s diff and
    /// `documents_matching`'s rows must agree. `None` means the store has
    /// no commit to read; the caller contributes nothing rather than
    /// reading the working set.
    ///
    /// No `now`, no write lock: nothing reached through this handle may write.
    ///
    /// A store at a commit whose `_datalib_meta` records another shape
    /// than [`shape`] is refused as `datalib_store_meta::OtherShape`,
    /// before a row is read: its render step brings it up to date.
    pub fn open_for_reading(rendered_root: &Path, commit: Option<&str>) -> Result<Option<Self>> {
        let path = path_for(rendered_root);
        let reader = blocking(datalib_etl::doltlite_raw::open_reader(&path, commit))
            .with_context(|| format!("open render store for reading {}", path.display()))?;
        Self::checked_reader(path, reader)
    }

    /// [`Self::open_for_reading`] at the commit the grid index read, its
    /// `source_cursors` row's commit and tree: a compaction folds the
    /// history into one commit of the same tree, and the index names the
    /// old one until it next runs
    /// ([`datalib_etl::doltlite_raw::open_reader_at_cursor`]).
    pub fn open_at_index_cursor(
        rendered_root: &Path,
        commit: &str,
        tree: Option<&str>,
    ) -> Result<Option<Self>> {
        let path = path_for(rendered_root);
        let reader = blocking(datalib_etl::doltlite_raw::open_reader_at_cursor(
            &path, commit, tree,
        ))
        .with_context(|| format!("open render store for reading {}", path.display()))?;
        Self::checked_reader(path, reader)
    }

    fn checked_reader(
        path: PathBuf,
        reader: Option<datalib_etl::doltlite_raw::Reader>,
    ) -> Result<Option<Self>> {
        let Some(reader) = reader else {
            return Ok(None);
        };
        let checked = blocking(datalib_store_meta::read(reader.pool())).and_then(|meta| {
            let step = datalib_store_meta::step_of(&path);
            datalib_store_meta::require(&path, step.as_deref(), meta.as_ref(), &shape())
        });
        if let Err(e) = checked {
            blocking(reader.close());
            return Err(e);
        }
        let pool = reader.pool().clone();
        Ok(Some(Self {
            write_lock: WriteLock::new(pool.clone()),
            pool,
            path,
            now: String::new(),
            pin: Some(reader.pin().clone()),
            finder: None,
        }))
    }

    /// The commit this reader reads at. `None` on the owner's handle.
    pub fn pin(&self) -> Option<&datalib_etl::pin::Pin> {
        self.pin.as_ref()
    }

    /// Use the run-pinned "now" (`--now` / `$DATALIB_DAG_NOW`) for the
    /// problem timestamps this store stamps, so every row one render
    /// writes agrees. Without it the store samples its own clock at
    /// open, which is right for a test and near enough for a one-off
    /// tool, but leaves a long run's rows spread over its duration.
    pub fn with_now(mut self, now: &str) -> Self {
        if !now.is_empty() {
            self.now = now.to_string();
        }
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The renderer versions the provider's own documents carry.
    ///
    /// Not those of a document a run kept although it could not render it
    /// again: it carries the version that last rendered it, and counting
    /// that would fail every run, or walk the whole source every run,
    /// until the one render unit renders.
    pub fn render_versions(&self) -> Result<BTreeSet<u32>> {
        blocking(async {
            let rows = sql!(
                "etl.render.store.list_renderer_versions",
                "SELECT DISTINCT renderer_version FROM node_renders \
                 WHERE renderer_version IS NOT NULL \
                   AND uuid NOT IN (SELECT document_uuid FROM kept_documents)"
            )
            .query()
            .fetch_all(&self.pool)
            .await
            .context("read renderer versions")?;
            let mut out = BTreeSet::new();
            for r in rows {
                let v: String = r.try_get(0)?;
                if let Some(n) = v.rsplit('.').next().and_then(|s| s.parse::<u32>().ok()) {
                    out.insert(n);
                }
            }
            Ok(out)
        })
    }

    /// Open a batch: one SQL transaction that every write until
    /// [`Self::commit_batch`] joins. The driver holds one open across the
    /// documents between two checkpoints, so a render of 200k documents
    /// is a few hundred transactions rather than 200k.
    pub fn begin_batch(&self) -> Result<()> {
        blocking(self.write_lock.begin_transaction())
    }

    pub fn commit_batch(&self) -> Result<()> {
        blocking(self.write_lock.commit_transaction())
    }

    pub fn rollback_batch(&self) -> Result<()> {
        blocking(self.write_lock.rollback_transaction())
    }

    /// Run `f` as one SQL transaction, or as part of the batch already open.
    ///
    /// A unit of work — a document with its rows, the end-of-run sweep with
    /// the cursor — is replaced whole or not at all, and never straddles a
    /// batch boundary, because the boundary is only ever placed between two
    /// calls to this.
    pub fn transaction<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if blocking(self.write_lock.in_transaction()) {
            return f();
        }
        blocking(self.write_lock.begin_transaction())?;
        match f() {
            Ok(v) => {
                blocking(self.write_lock.commit_transaction())?;
                Ok(v)
            }
            Err(e) => {
                let _ = blocking(self.write_lock.rollback_transaction());
                Err(e)
            }
        }
    }

    /// Store `md`, replacing what the store held for it: a page of one
    /// ([`Self::put_nodes`]).
    pub fn put_document(&self, md: &RenderedDocument) -> Result<()> {
        self.write_runs(&[Run::Documents(vec![md])])
    }

    /// Store a page of what a render emits, documents and nodes in no
    /// document alike, each replacing what the store held under its uuid:
    /// its earlier self, or what that uuid was before, a document's
    /// sections going with it. Each table's rows go in a few statements a
    /// page rather than a few a node, and what is written is what writing
    /// them one after another, in order, would: a uuid named twice is
    /// written twice, the later over the earlier. Always: a document whose
    /// rows come out unchanged writes identical rows, and doltlite's
    /// content-addressed tables then carry no diff for it; that, and
    /// nothing here, is how "unchanged" is decided. A document with no
    /// rows is removed, and the problems it carries are still written in
    /// place of those it had.
    pub fn put_nodes(&self, page: &[Emitted]) -> Result<()> {
        self.write_runs(&runs(page))
    }

    fn write_runs(&self, runs: &[Run<'_>]) -> Result<()> {
        for run in runs {
            let docs: Vec<&RenderedDocument> = match run {
                Run::Documents(docs) => docs.clone(),
                Run::Updates(updates) => updates.iter().map(|u| &u.document).collect(),
                Run::Nodes(_) => continue,
            };
            for md in docs {
                if let Some(row) = md
                    .rows
                    .iter()
                    .find(|r| r.is_document && r.item_count.is_none())
                {
                    bail!(
                        "document {}: its document row {} has no item_count; \
                         every renderer says how many things its document holds",
                        md.document_uuid,
                        row.uuid
                    );
                }
            }
        }
        self.transaction(|| {
            blocking(async {
                for run in runs {
                    match run {
                        Run::Documents(docs) => self.write_documents(docs).await?,
                        Run::Nodes(nodes) => self.write_nodes(nodes).await?,
                        Run::Updates(updates) => {
                            for u in updates {
                                self.write_update(u).await.with_context(|| {
                                    format!("update {}", u.document.document_uuid)
                                })?;
                            }
                        }
                    }
                }
                Ok(())
            })
        })
    }

    async fn write_documents(&self, docs: &[&RenderedDocument]) -> Result<()> {
        let (pieces, sizes) = Pieces::of(docs)?;
        crate::grid_index::apply_page_sized(&self.write_lock, docs, &sizes)
            .await
            .with_context(|| match docs {
                [md] => format!("apply {}", md.document_uuid),
                _ => format!(
                    "apply a page of {} documents, {} to {}",
                    docs.len(),
                    docs[0].document_uuid,
                    docs[docs.len() - 1].document_uuid
                ),
            })?;
        put_sections(&self.write_lock, pieces).await?;
        let mut guard = self.write_lock.acquire().await?;
        let conn = guard.conn();
        let before = self
            .problems_of(conn, docs.iter().map(|md| md.document_uuid.as_str()))
            .await?;
        self.put_problems(conn, before, docs.iter().flat_map(|md| &md.problems))
            .await
    }

    async fn write_nodes(&self, nodes: &[&crate::grid_index::RenderedNode]) -> Result<()> {
        crate::grid_index::apply_nodes(&self.write_lock, nodes)
            .await
            .context("store nodes")?;
        let set = serde_json::to_string(&nodes.iter().map(|n| n.uuid()).collect::<Vec<_>>())?;
        let mut guard = self.write_lock.acquire().await?;
        let conn = guard.conn();
        for sql in [REMOVED_SECTIONS, REMOVED_FOLDS, REMOVED_KEPT] {
            sql.query()
                .bind(&set)
                .execute(&mut **conn)
                .await
                .context("remove the sections of what these nodes were")?;
        }
        // A node written again is no longer what they were found in.
        let gone = self
            .problems_of(conn, nodes.iter().map(|n| n.uuid()))
            .await?;
        self.put_problems(conn, gone, []).await
    }

    /// Drop documents and nodes, and everything the store keeps of them.
    /// However many there are, they go in a handful of statements, each
    /// binding the whole set once.
    pub fn remove_documents(&self, document_uuids: &[String]) -> Result<()> {
        if document_uuids.is_empty() {
            return Ok(());
        }
        self.transaction(|| {
            blocking(async {
                let mut guard = self.write_lock.acquire().await?;
                let conn = guard.conn();
                let set = serde_json::to_string(document_uuids)?;
                crate::grid_index::delete_document_rows(
                    conn,
                    crate::grid_index::Store::Render,
                    document_uuids,
                    crate::grid_index::NodeRows::Delete,
                )
                .await
                .context("remove documents from the store")?;
                for sql in [REMOVED_SECTIONS, REMOVED_FOLDS, REMOVED_KEPT] {
                    sql.query()
                        .bind(&set)
                        .execute(&mut **conn)
                        .await
                        .context("remove the sections of documents removed from the store")?;
                }
                let gone = self
                    .problems_of(conn, document_uuids.iter().map(String::as_str))
                    .await?;
                self.put_problems(conn, gone, []).await
            })
        })
    }

    /// Record what `render_unit_key` was rendered from, replacing what it
    /// declared last time: the inputs it no longer has go, and an input it
    /// declared before costs no write. Joins the open batch, so a render
    /// unit's documents and its inputs reach the store together. Says
    /// whether the render unit had any before.
    pub fn put_inputs(&self, render_unit_key: &str, inputs: &[Input]) -> Result<bool> {
        self.transaction(|| {
            blocking(async {
                let mut guard = self.write_lock.acquire().await?;
                let conn = guard.conn();
                let had: bool = sql!(
                    "etl.render.store.render_unit_has_inputs",
                    "SELECT EXISTS (SELECT 1 FROM render_inputs WHERE render_unit_key = ?)"
                )
                .query_scalar()
                .bind(render_unit_key)
                .fetch_one(&mut **conn)
                .await
                .context("read whether the render unit had inputs")?;
                let keys: Vec<(&str, &str)> = inputs
                    .iter()
                    .map(|i| (i.table.as_str(), i.id.as_str()))
                    .collect();
                sql!(
                    "etl.render.store.delete_inputs_gone",
                    "DELETE FROM render_inputs WHERE render_unit_key = ?1 \
                       AND (input_table, input_id) NOT IN \
                           (SELECT value ->> 0, value ->> 1 FROM json_each(?2))"
                )
                .query()
                .bind(render_unit_key)
                .bind(serde_json::to_string(&keys)?)
                .execute(&mut **conn)
                .await
                .context("delete the inputs the render unit no longer has")?;
                let columns = ["render_unit_key", "input_table", "input_id"];
                let (head, tail) =
                    crate::grid_index::upsert_where_differs("render_inputs", &columns, &columns);
                values(
                    conn,
                    sql_id!("etl.render.store.insert_render_inputs"),
                    &head,
                    3,
                    &tail,
                    inputs,
                    |q, input| q.bind(render_unit_key).bind(&input.table).bind(&input.id),
                )
                .await
                .with_context(|| format!("write render_inputs for {render_unit_key}"))?;
                Ok(had)
            })
        })
    }

    /// Forget the inputs of every render unit but `render_unit_keys`: after a
    /// full walk, a render unit it did not declare is one the source no
    /// longer has. Says how many rows went.
    pub fn keep_inputs_of_only(&self, render_unit_keys: &[&str]) -> Result<u64> {
        let keys = serde_json::to_string(render_unit_keys)?;
        self.transaction(|| {
            blocking(async {
                let mut guard = self.write_lock.acquire().await?;
                let conn = guard.conn();
                Ok(sql!(
                    "etl.render.store.delete_inputs_of_undeclared_render_units",
                    "DELETE FROM render_inputs \
                     WHERE render_unit_key NOT IN (SELECT value FROM json_each(?))"
                )
                .query()
                .bind(&keys)
                .execute(&mut **conn)
                .await
                .context("forget the inputs of render units the walk did not declare")?
                .rows_affected())
            })
        })
    }

    /// What each of `render_unit_keys` was last declared to read.
    pub fn inputs_of(&self, render_unit_keys: &[&str]) -> Result<HashMap<String, Vec<Input>>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let mut out: HashMap<String, Vec<Input>> = HashMap::new();
            for (render_unit, table, id) in sql!(
                "etl.render.store.list_inputs_of_render_units",
                "SELECT render_unit_key, input_table, input_id FROM render_inputs \
                 WHERE render_unit_key IN (SELECT value FROM json_each(?))"
            )
            .query_as::<(String, String, String)>()
            .bind(serde_json::to_string(render_unit_keys)?)
            .fetch_all(&mut **guard.conn())
            .await
            .context("read the inputs of render units")?
            {
                out.entry(render_unit)
                    .or_default()
                    .push(Input::new(table, id));
            }
            Ok(out)
        })
    }

    /// Which render units declare each of `inputs`, matched exactly: a
    /// whole-table declaration does not count as reading one row.
    pub fn readers_of(&self, inputs: &[Input]) -> Result<Vec<(Input, String)>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            Ok(sql!(
                "etl.render.store.list_readers_of_inputs",
                "SELECT input_table, input_id, render_unit_key \
                 FROM render_inputs INDEXED BY render_inputs_by_input \
                 WHERE (input_table, input_id) IN \
                   (SELECT value ->> 0, value ->> 1 FROM json_each(?))"
            )
            .query_as::<(String, String, String)>()
            .bind(input_pairs(inputs)?)
            .fetch_all(&mut **guard.conn())
            .await
            .context("read who declares these inputs")?
            .into_iter()
            .map(|(table, id, render_unit)| (Input::new(table, id), render_unit))
            .collect())
        })
    }

    /// Every raw table any render unit declared an input from.
    pub fn input_tables(&self) -> Result<Vec<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            sql!(
                "etl.render.store.list_input_tables",
                "SELECT DISTINCT input_table FROM render_inputs ORDER BY input_table"
            )
            .query_scalar()
            .fetch_all(&mut **guard.conn())
            .await
            .context("read render_inputs tables")
        })
    }

    /// The render units that declared any of `changed` as an input — the
    /// reverse lookup. `changed` is `(table, id)` as the diff named them;
    /// a render unit that declared a whole table matches any row of it.
    pub fn render_units_reading(&self, changed: &[Input]) -> Result<HashSet<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let mut out = HashSet::new();
            let tables: BTreeSet<&str> = changed.iter().map(|i| i.table.as_str()).collect();
            for table in tables {
                out.extend(
                    sql!(
                        "etl.render.store.list_units_reading_whole_table",
                        "SELECT DISTINCT render_unit_key FROM render_inputs INDEXED BY render_inputs_by_input \
                         WHERE input_table = ? AND input_id = ?"
                    ).query_scalar::<String>()
                    .bind(table)
                    .bind(WHOLE_TABLE)
                    .fetch_all(&mut **guard.conn())
                    .await
                    .context("reverse lookup of whole-table inputs")?,
                );
            }
            out.extend(
                sql!(
                    "etl.render.store.list_units_reading_changed_rows",
                    "SELECT DISTINCT render_unit_key \
                     FROM render_inputs INDEXED BY render_inputs_by_input \
                     WHERE (input_table, input_id) IN \
                       (SELECT value ->> 0, value ->> 1 FROM json_each(?))"
                )
                .query_scalar::<String>()
                .bind(input_pairs(changed)?)
                .fetch_all(&mut **guard.conn())
                .await
                .context("reverse lookup in render_inputs")?,
            );
            Ok(out)
        })
    }

    /// The render units that declared any input from `table`, a whole-table
    /// one included.
    pub fn render_units_reading_table(&self, table: &str) -> Result<HashSet<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let render_units = sql!(
                "etl.render.store.list_units_reading_table",
                "SELECT DISTINCT render_unit_key FROM render_inputs WHERE input_table = ?"
            )
            .query_scalar::<String>()
            .bind(table)
            .fetch_all(&mut **guard.conn())
            .await
            .context("the render units that read one table")?;
            Ok(render_units.into_iter().collect())
        })
    }

    /// Up to `limit` of the row ids `render_unit_key` declared from `table`,
    /// in order, after `after`; a whole-table input is not a row.
    pub fn ids_read_from(
        &self,
        render_unit_key: &str,
        table: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            sql!(
                "etl.render.store.page_input_ids_of_unit",
                "SELECT input_id FROM render_inputs \
                  WHERE render_unit_key = ?1 AND input_table = ?2 AND input_id <> ?3 \
                    AND (?4 IS NULL OR input_id > ?4) \
                  ORDER BY input_id LIMIT ?5"
            )
            .query_scalar::<String>()
            .bind(render_unit_key)
            .bind(table)
            .bind(WHOLE_TABLE)
            .bind(after)
            .bind(limit as i64)
            .fetch_all(&mut **guard.conn())
            .await
            .context("the rows a render unit read from one table")
        })
    }

    /// Every document and node rendered under any of `render_unit_keys`, as
    /// `(render unit, its uuid)`. One query rather than one per render unit — a run
    /// declares as many render units as it rendered.
    pub fn documents_for_render_units(
        &self,
        render_unit_keys: &[&str],
    ) -> Result<Vec<(String, String)>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            DOCUMENTS_FOR_RENDER_UNITS
                .query_as::<(String, String)>()
                .bind(serde_json::to_string(render_unit_keys)?)
                .fetch_all(&mut **guard.conn())
                .await
                .context("documents for render units")
        })
    }

    /// Which of `uuids` this store holds a `datalib_nodes` row for.
    pub fn datalib_nodes_among(&self, uuids: &[String]) -> Result<HashSet<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            Ok(sql!(
                "etl.render.store.find_datalib_nodes_among",
                "SELECT uuid FROM datalib_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
            )
            .query_scalar::<String>()
            .bind(serde_json::to_string(uuids)?)
            .fetch_all(&mut **guard.conn())
            .await
            .context("look up nodes by uuid")?
            .into_iter()
            .collect())
        })
    }

    /// The node minted from each `(upstream_entity_kind, upstream_id)`
    /// key, for the keys the store holds a row for.
    pub fn nodes_by_upstream(
        &self,
        keys: &[(&str, String)],
    ) -> Result<HashMap<(String, String), String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let mut out = HashMap::new();
            for (kind, id) in keys {
                let uuid: Option<String> = GRID_ROW_BY_UPSTREAM
                    .query_scalar()
                    .bind(kind)
                    .bind(id)
                    .fetch_optional(&mut **guard.conn())
                    .await
                    .context("look up a node by its upstream key")?;
                if let Some(uuid) = uuid {
                    out.insert((kind.to_string(), id.clone()), uuid);
                }
            }
            Ok(out)
        })
    }

    /// Where the last render left off, if it recorded it.
    pub fn cursor(&self) -> Result<Option<RenderCursorRow>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            sql!(
                "etl.render.store.read_render_cursor",
                "SELECT * FROM render_cursor LIMIT 1"
            )
            .query_as::<RenderCursorRow>()
            .fetch_optional(&mut **guard.conn())
            .await
            .context("read the render cursor")
        })
    }

    /// Record where this render left off. Call it inside the transaction
    /// that holds the run's last work, so the cursor and the documents it
    /// describes reach the store together.
    pub fn write_cursor(&self, row: &RenderCursorRow) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            sql!(
                "etl.render.store.delete_render_cursor",
                "DELETE FROM render_cursor"
            )
            .query()
            .execute(&mut **conn)
            .await
            .context("clear the prior render cursor")?;
            let sql = Sql::dynamic(
                sql_id!("etl.render.store.insert_render_cursor"),
                datalib_etl::bulk::insert_sql::<RenderCursorRow>(),
            );
            // Audited: `sql` is built from `RenderCursorRow`'s associated
            // consts; every value is bound.
            row.bind_into(sql.query())
                .execute(&mut **conn)
                .await
                .context("write the render cursor")?;
            Ok(())
        })
    }

    /// How many documents this store holds and how many items they
    /// count between them.
    ///
    /// Whole store, not this run: the number is what the source has,
    /// and an incremental render touches a handful of documents out of
    /// a hundred thousand.
    pub fn holdings(&self) -> Result<Holdings> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let (documents, items): (i64, i64) = sql!(
                "etl.render.store.count_documents_and_items",
                "SELECT COUNT(*), COALESCE(SUM(g.item_count), 0) \
                 FROM node_renders r \
                 JOIN datalib_nodes g INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                   ON g.uuid = r.uuid AND g.is_document = 1"
            )
            .query_as()
            .fetch_one(&mut **guard.conn())
            .await
            .context("count the store's documents and items")?;
            Ok(Holdings { documents, items })
        })
    }

    /// How many bytes of text the documents `only` names hold between them,
    /// or every document when it is `None`: how much a reader has ahead of
    /// it before it reads one. Each node's size is its piece's.
    pub fn text_bytes(&self, only: Option<&[String]>) -> Result<i64> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let bytes: i64 = match only {
                None => {
                    sql!(
                        "etl.render.store.sum_text_bytes",
                        "SELECT COALESCE(SUM(size_bytes), 0) FROM datalib_nodes"
                    )
                    .query_scalar()
                    .fetch_one(&mut **conn)
                    .await
                }
                Some(documents) => {
                    sql!(
                        "etl.render.store.sum_text_bytes_of_documents",
                        "SELECT COALESCE(SUM(size_bytes), 0) \
                           FROM datalib_nodes INDEXED BY nodes_by_document \
                          WHERE document_uuid IN (SELECT value FROM json_each(?))"
                    )
                    .query_scalar()
                    .bind(serde_json::to_string(documents)?)
                    .fetch_one(&mut **conn)
                    .await
                }
            }
            .context("sum the documents' text bytes")?;
            Ok(bytes)
        })
    }

    /// Every document, ordered by id: what the search index reads to
    /// learn which documents it still has to index and where their
    /// sections lie.
    pub fn document_rows(&self) -> Result<Vec<StoredDocument>> {
        blocking(async {
            sql!(
                "etl.render.store.list_documents_rows",
                stored_document!("", "node_renders r", "ORDER BY r.uuid")
            )
            .query_as()
            .fetch_all(&self.pool)
            .await
            .context("read documents")
        })
    }

    /// The key the search index files each document under, by its uuid:
    /// `None` for one with no text kept (`index_key`).
    pub fn index_keys(&self) -> Result<BTreeMap<String, Option<datalib_search_index::IndexKey>>> {
        self.keys_of(self.document_rows()?)
    }

    /// [`Self::index_keys`] of the documents whose key may have moved since
    /// the keyword pass read `since` (its commit and tree): those the
    /// diff to this reader's commit names. Every document's, with no
    /// commit, or when a place documents sit under was renamed or moved,
    /// which moves the `In:` line of every document below it.
    pub fn index_keys_since(&self, since: Option<(&str, Option<&str>)>) -> Result<IndexKeys> {
        let pin = self
            .pin()
            .context("the keyword pass reads a pinned reader")?
            .clone();
        let from = match since {
            Some((commit, tree)) => self
                .resolve_commit(commit, tree)?
                // Neither is there: the diff below fails on it and says so.
                .or_else(|| Some(commit.to_string())),
            None => None,
        };
        let scan = blocking(datalib_etl::doltlite_raw::scan_render_units(
            &self.pool,
            from.as_deref(),
            &pin,
            &SEARCH_DIFF,
        ))?;
        let Some(named) = scan.render else {
            return Ok(IndexKeys {
                named: None,
                keys: self.index_keys()?,
            });
        };
        let uuids: Vec<String> = named.iter().cloned().collect();
        let rows = blocking(async {
            sql!(
                "etl.render.store.list_documents_rows_in_set",
                stored_document!(
                    "",
                    "json_each(?) CROSS JOIN node_renders r ON r.uuid = json_each.value",
                    "ORDER BY r.uuid"
                )
            )
            .query_as()
            .bind(serde_json::to_string(&uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read documents")
        })?;
        Ok(IndexKeys {
            named: Some(named),
            keys: self.keys_of(rows)?,
        })
    }

    fn keys_of(
        &self,
        rows: Vec<StoredDocument>,
    ) -> Result<BTreeMap<String, Option<datalib_search_index::IndexKey>>> {
        let uuids: Vec<String> = rows.iter().map(|r| r.document_uuid.clone()).collect();
        let mut places = self.places_of(&uuids)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let at = places.remove(&row.document_uuid).unwrap_or_default();
                let key = index_key(&row, &at);
                (row.document_uuid, key)
            })
            .collect())
    }

    /// Where each of these documents sits, then each place it is filed
    /// under, as the containers above it in this store's tree.
    fn places_of(
        &self,
        document_uuids: &[String],
    ) -> Result<HashMap<String, Vec<datalib_search_index::text::Place>>> {
        let steps: Vec<PlaceStep> = blocking(async {
            sql!(
                "etl.render.store.read_places_of_documents",
                "WITH RECURSIVE \
                 starts(doc, first, filed) AS ( \
                   SELECT g.uuid, g.parent_uuid, 0 FROM json_each(?1) j \
                     CROSS JOIN datalib_nodes g ON g.uuid = j.value \
                     WHERE g.parent_uuid IS NOT NULL \
                   UNION ALL \
                   SELECT f.node_uuid, f.under_uuid, 1 FROM json_each(?1) j \
                     CROSS JOIN node_filings f ON f.document_uuid = j.value AND f.node_uuid = j.value \
                 ), \
                 chain(doc, first, filed, node, depth) AS ( \
                   SELECT doc, first, filed, first, 0 FROM starts \
                   UNION ALL \
                   SELECT c.doc, c.first, c.filed, n.parent_uuid, c.depth + 1 \
                     FROM chain c JOIN datalib_nodes n ON n.uuid = c.node \
                     WHERE n.parent_uuid IS NOT NULL AND c.depth < 64 \
                 ) \
                 SELECT c.doc, c.first, c.filed, c.depth, n.name, n.kind \
                 FROM chain c JOIN datalib_nodes n ON n.uuid = c.node \
                 WHERE (n.document_uuid IS NULL OR n.document_uuid = n.uuid) \
                 ORDER BY c.doc, c.filed, c.first, c.depth DESC"
            )
            .query_as()
            .bind(serde_json::to_string(document_uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read where documents sit")
        })?;
        Ok(places_from_steps(steps))
    }

    /// These documents as the store keeps them, ordered by id, each with
    /// the name and provider of its document row.
    fn documents_to_index(&self, document_uuids: &[String]) -> Result<Vec<DocumentToIndex>> {
        blocking(async {
            sql!(
                "etl.render.store.list_documents_to_index",
                stored_document!(
                    ", g.name, g.provider",
                    "json_each(?) CROSS JOIN node_renders r ON r.uuid = json_each.value",
                    "ORDER BY r.uuid"
                )
            )
            .query_as()
            .bind(serde_json::to_string(document_uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read documents")
        })
    }

    /// What the store keeps of these documents' sections, in order, each
    /// with the author and time of the row it is: what the search index
    /// draws a document's text from. An item no one wrote has no author on
    /// its row, and takes what its header shows in its place
    /// ("Description", "3 people"): that still says what the item is, and
    /// an item with a lead starts a chunk of its own.
    pub fn kept_sections(&self, document_uuids: &[String]) -> Result<Vec<KeptSection>> {
        blocking(async {
            sql!(
                "etl.render.store.read_kept_sections",
                kept_section!(
                    "WHERE s.document_uuid IN (SELECT value FROM json_each(?)) \
                     ORDER BY s.document_uuid, s.order_key"
                )
            )
            .query_as()
            .bind(serde_json::to_string(document_uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read kept sections")
        })
    }

    /// A document drawn from what the store keeps of it, as the nodes
    /// its reader is sent: drawn, exactly the document render drew. `None`
    /// for a document the store does not hold.
    pub fn document(&self, document_uuid: &str) -> Result<Option<Vec<crate::layout::Node>>> {
        blocking(async {
            let Some((heading, outline)) = outline_of(&self.pool, document_uuid).await? else {
                return Ok(None);
            };
            let drawn = draw_page(
                &self.pool,
                document_uuid,
                heading.as_ref(),
                &outline.whole(),
            )
            .await?;
            Ok(Some(drawn))
        })
    }

    /// A page of a document, in its own order: at most `limit` of its
    /// top-level nodes where `ask` says ([`crate::layout::Outline::page`]),
    /// and the cursors either side of them. Only the page's pieces are read
    /// and drawn. `None` for a document the store does not hold; a page
    /// past either end is empty.
    pub fn document_page(
        &self,
        document_uuid: &str,
        ask: PageAsk,
        limit: usize,
    ) -> Result<Option<DocumentPage>> {
        use crate::layout::Ask;
        blocking(async {
            let Some((heading, outline)) = outline_of(&self.pool, document_uuid).await? else {
                return Ok(None);
            };
            let ask = match ask {
                PageAsk::Start => Ask::Start,
                PageAsk::After(cursor) => Ask::After(cursor.into_string()),
                PageAsk::Before(cursor) => Ask::Before(cursor.into_string()),
                PageAsk::At(uuid) => {
                    let key: Option<String> = sql!(
                        "etl.render.store.find_piece_key_by_uuid",
                        "SELECT order_key FROM sections WHERE document_uuid = ? AND uuid = ?"
                    )
                    .query_scalar()
                    .bind(document_uuid)
                    .bind(&uuid)
                    .fetch_optional(&self.pool)
                    .await
                    .context("find a piece of a document")?;
                    key.map_or(Ask::Start, Ask::Around)
                }
            };
            let Some(page) = outline.page(&ask, limit) else {
                return Ok(Some(DocumentPage::default()));
            };
            let nodes = draw_page(&self.pool, document_uuid, heading.as_ref(), &page).await?;
            Ok(Some(DocumentPage {
                nodes,
                before: page.before,
                after: page.after,
            }))
        })
    }

    /// The plain words of each of these items, by its uuid. Read only for
    /// these documents' pieces; an item the store does not hold is left
    /// out.
    pub fn item_texts(
        &self,
        document_uuids: &[String],
        uuids: &[String],
    ) -> Result<Vec<(String, String)>> {
        let rows: Vec<(String, String, String)> = blocking(async {
            sql!(
                "etl.render.store.read_item_texts",
                "SELECT uuid, text_form, text FROM sections \
                 WHERE document_uuid IN (SELECT value FROM json_each(?)) \
                 AND uuid IN (SELECT value FROM json_each(?))"
            )
            .query_as()
            .bind(serde_json::to_string(document_uuids)?)
            .bind(serde_json::to_string(uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read items' texts")
        })?;
        let words = |(uuid, form, text): (String, String, String)| {
            Ok((uuid, blocks::words(&blocks::read(&form, &text)?).text))
        };
        rows.into_iter().map(words).collect()
    }

    /// What each document's passage says, by document: the plain words of
    /// the span of it a search found by meaning. Only the pieces from the
    /// start of the passage's node to its end are read. A document this
    /// store does not hold as the passage was cut from it is left out: its
    /// search index is behind, and the bytes are no place in it.
    pub fn passages(
        &self,
        wanted: &[(String, datalib_search_index::Passage)],
    ) -> Result<HashMap<String, String>> {
        let uuids: Vec<String> = wanted.iter().map(|(d, _)| d.clone()).collect();
        let mut documents: HashMap<String, DocumentToIndex> = self
            .documents_to_index(&uuids)?
            .into_iter()
            .map(|d| (d.row.document_uuid.clone(), d))
            .collect();
        let mut places = self.places_of(&uuids)?;
        let mut out = HashMap::with_capacity(wanted.len());
        for (document_uuid, passage) in wanted {
            let Some(document) = documents.remove(document_uuid) else {
                continue;
            };
            let mut facts = index_facts(&document.row, &document.provider);
            facts.places = places.remove(document_uuid).unwrap_or_default();
            if index_key(&document.row, &facts.places).as_ref() != Some(&passage.key) {
                continue;
            }
            let pieces = self
                .sections_to(document_uuid, passage)?
                .into_iter()
                .map(KeptSection::piece)
                .collect::<Result<Vec<_>>>()?;
            let drawn = datalib_search_index::text::draw(&pieces, &facts);
            let says = datalib_search_index::text::passage(&pieces, &drawn, &passage.chunk);
            out.insert(document_uuid.clone(), says);
        }
        Ok(out)
    }

    /// The sections of `passage`'s node from its first to the last the
    /// passage reaches into. A node starts at the first section of the
    /// item it is named for, and the document's own at its first section.
    /// (An item that follows only blank pieces of a page was drawn with the
    /// page's facts line, which is not seen here: its passage then starts
    /// late by that line, less than two chunks overlap.)
    fn sections_to(
        &self,
        document_uuid: &str,
        passage: &datalib_search_index::Passage,
    ) -> Result<Vec<KeptSection>> {
        blocking(async {
            sql!(
                "etl.render.store.read_sections_of_passage",
                kept_section!(
                    "WHERE s.document_uuid = ?1 AND s.order_key >= COALESCE( \
                       (SELECT min(order_key) FROM sections \
                         WHERE ?2 != ?1 AND document_uuid = ?1 AND uuid = ?2), '') \
                     ORDER BY s.order_key LIMIT ?3"
                )
            )
            .query_as()
            .bind(document_uuid)
            .bind(&passage.node)
            .bind(i64::try_from(passage.chunk.last_section + 1)?)
            .fetch_all(&self.pool)
            .await
            .context("read the sections of a passage")
        })
    }

    /// The document's markdown: its front matter drawn
    /// ([`crate::front_matter::Front::draw`]), then [`Self::document`]'s
    /// pieces joined. The store keeps the front matter as facts, never in
    /// a piece's text.
    pub fn document_text(&self, document_uuid: &str) -> Result<Option<String>> {
        let Some(sections) = self.document(document_uuid)? else {
            return Ok(None);
        };
        let mut text = self
            .front(document_uuid)?
            .map(|front| front.head())
            .unwrap_or_default();
        text.push_str(&crate::layout::joined(&sections));
        Ok(Some(text))
    }

    /// A document's front matter, `None` when its renderer handed none.
    fn front(&self, document_uuid: &str) -> Result<Option<crate::front_matter::Front>> {
        let json: Option<String> = blocking(async {
            sql!(
                "etl.render.store.read_document_front",
                "SELECT front FROM node_renders WHERE uuid = ?"
            )
            .query_scalar()
            .bind(document_uuid)
            .fetch_optional(&self.pool)
            .await
            .context("read a document's front matter")
        })?
        .flatten();
        json.map(|j| {
            crate::front_matter::Front::from_json(&j).with_context(|| {
                format!("document {document_uuid}'s front matter is not this build's")
            })
        })
        .transpose()
    }

    /// Every document the store can spell, by id, as its markdown.
    pub fn document_texts(&self) -> Result<std::collections::BTreeMap<String, String>> {
        let mut texts = std::collections::BTreeMap::new();
        for row in self.document_rows()? {
            if let Some(text) = self.document_text(&row.document_uuid)? {
                texts.insert(row.document_uuid, text);
            }
        }
        Ok(texts)
    }

    /// These documents as the search index takes them, drawn from what
    /// the store keeps of them (`datalib_search_index::text`), all read at
    /// the one commit this reader is at, so a document's key always names
    /// the sections it was drawn from. A document with no [`index_key`] is
    /// left out.
    pub fn index_docs(
        &self,
        source_id: &str,
        document_uuids: &[String],
    ) -> Result<Vec<datalib_search_index::IndexDoc>> {
        let rows = self.documents_to_index(document_uuids)?;
        let mut places = self.places_of(document_uuids)?;
        let mut kept: HashMap<String, Vec<KeptSection>> = HashMap::new();
        for k in self.kept_sections(document_uuids)? {
            kept.entry(k.document_uuid.clone()).or_default().push(k);
        }
        let mut docs = Vec::with_capacity(rows.len());
        for DocumentToIndex {
            row,
            name,
            provider,
        } in rows
        {
            let mut facts = index_facts(&row, &provider);
            facts.places = places.remove(&row.document_uuid).unwrap_or_default();
            let Some(key) = index_key(&row, &facts.places) else {
                continue;
            };
            let pieces = kept
                .remove(&row.document_uuid)
                .unwrap_or_default()
                .into_iter()
                .map(KeptSection::piece)
                .collect::<Result<Vec<_>>>()?;
            docs.push(datalib_search_index::IndexDoc {
                source_id: source_id.to_string(),
                document_uuid: row.document_uuid,
                key,
                title: datalib_search_index::text::title(name, &facts),
                head: datalib_search_index::text::head(&pieces, &facts),
                sections: datalib_search_index::text::draw(&pieces, &facts),
            });
        }
        Ok(docs)
    }

    /// Every document and every node in no document this store holds,
    /// and anything else a row is filed under. The other half of a sweep: a
    /// renderer that walked its whole raw store says what should be here,
    /// and whatever else is here is what the store lost. A store an earlier
    /// build wrote can have lost an owner's `node_renders` row while its nodes
    /// and filings stayed, since a table whose shape changed is made again
    /// empty and the rest are kept; such an owner is still listed, so the
    /// sweep removes what it left.
    pub fn all_owners(&self) -> Result<Vec<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            sql!(
                "etl.render.store.list_owners",
                "SELECT uuid FROM node_renders \
                 UNION SELECT uuid FROM datalib_nodes INDEXED BY nodes_by_document \
                  WHERE document_uuid IS NULL \
                 UNION SELECT document_uuid FROM node_filings"
            )
            .query_scalar()
            .fetch_all(&mut **guard.conn())
            .await
            .context("list every document and node in the store")
        })
    }

    /// Which of [`all_owners`](Self::all_owners) a renderer put here: all
    /// but the problems, which this store files itself.
    pub fn rendered_owners(&self) -> Result<Vec<String>> {
        let problems: HashSet<String> = blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            sql!(
                "etl.render.store.list_problem_nodes",
                "SELECT uuid FROM problem_nodes"
            )
            .query_scalar()
            .fetch_all(&mut **guard.conn())
            .await
            .context("list the problems filed as nodes")
        })?
        .into_iter()
        .collect();
        let mut owners = self.all_owners()?;
        owners.retain(|uuid| !problems.contains(uuid));
        Ok(owners)
    }

    /// Which of `uuids` the store holds as a document or a node.
    pub fn owners_in(&self, uuids: &[String]) -> Result<Vec<String>> {
        blocking(async {
            sql!(
                "etl.render.store.list_owners_in",
                "SELECT uuid FROM node_renders \
                  WHERE uuid IN (SELECT value FROM json_each(?1))"
            )
            .query_scalar()
            .bind(serde_json::to_string(uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read which documents and nodes the store holds")
        })
    }

    /// The nodes among `uuids` that are in no document, as the store holds
    /// them; a uuid with none behind it is absent, as in
    /// [`documents_matching`](Self::documents_matching). Read at the pin
    /// the reader was opened at.
    pub fn nodes_matching(
        &self,
        uuids: &HashSet<String>,
    ) -> Result<Vec<crate::grid_index::RenderedNode>> {
        if uuids.is_empty() {
            return Ok(Vec::new());
        }
        blocking(async {
            let set = serde_json::to_string(uuids)?;
            let rows: Vec<datalib_schema::node_renders::RenderedNodeRow> = sql!(
                "etl.render.store.read_back_node_renders",
                "SELECT r.* FROM json_each(?1) \
                 CROSS JOIN node_renders r ON r.uuid = json_each.value \
                 JOIN datalib_nodes g INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                   ON g.uuid = r.uuid AND g.document_uuid IS NULL \
                 ORDER BY r.uuid"
            )
            .query_as()
            .bind(&set)
            .fetch_all(&self.pool)
            .await
            .context("read rendered nodes")?;
            let mut nodes: HashMap<String, datalib_schema::datalib_nodes::DatalibNode> = sql!(
                "etl.render.store.read_back_rows_of_node_renders",
                "SELECT * FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                  WHERE uuid IN (SELECT value FROM json_each(?1)) \
                    AND document_uuid IS NULL"
            )
            .query_as::<datalib_schema::datalib_nodes::DatalibNode>()
            .bind(&set)
            .fetch_all(&self.pool)
            .await
            .context("read the rows of rendered nodes")?
            .into_iter()
            .map(|n| (n.uuid.clone(), n))
            .collect();
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let uuid = row.uuid.clone();
                let node = nodes
                    .remove(&uuid)
                    .with_context(|| format!("rendered node {uuid} has no row"))?;
                out.push(
                    crate::grid_index::RenderedNode::from_rows(row, &node).with_context(|| {
                        format!(
                            "rendered node {uuid} names provider {:?} or diff status {:?}",
                            node.provider, node.diff_status
                        )
                    })?,
                );
            }
            Ok(out)
        })
    }

    /// Every document this store holds.
    pub fn all_document_uuids(&self) -> Result<Vec<String>> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let rows = sql!(
                "etl.render.store.list_document_uuids",
                "SELECT r.uuid FROM node_renders r \
                 JOIN datalib_nodes g INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                   ON g.uuid = r.uuid AND g.is_document = 1"
            )
            .query()
            .fetch_all(&mut **guard.conn())
            .await
            .context("list every document in the store")?;
            rows.into_iter()
                .map(|r| r.try_get::<String, _>(0).map_err(Into::into))
                .collect()
        })
    }
}

/// Each document's places from the steps of their chains, which come
/// ordered by document, placement before filing, then from the top down:
/// where it sits first, then the places it is filed under by their names.
/// One container on the way up from a document: the document, the first
/// container above it, whether that is a filing, how far up, its name and kind.
type PlaceStep = (String, String, i64, i64, Option<String>, Option<String>);

fn places_from_steps(
    steps: Vec<PlaceStep>,
) -> HashMap<String, Vec<datalib_search_index::text::Place>> {
    use datalib_search_index::text::Place;
    let mut chains: Vec<((String, i64, String), Place)> = Vec::new();
    for (doc, first, filed, depth, name, kind) in steps {
        let key = (doc, filed, first);
        if chains.last().is_none_or(|(k, _)| *k != key) {
            chains.push((key, Place::default()));
        }
        let (_, place) = chains.last_mut().expect("just pushed");
        place.path.extend(name);
        if depth == 0 {
            place.kind = kind.unwrap_or_default();
        }
    }
    let mut out: HashMap<String, Vec<(i64, Place)>> = HashMap::new();
    for ((doc, filed, _), place) in chains {
        out.entry(doc).or_default().push((filed, place));
    }
    out.into_iter()
        .map(|(doc, mut places)| {
            places.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
            (doc, places.into_iter().map(|(_, p)| p).collect())
        })
        .collect()
}

/// A document's front matter as the search index draws its facts line
/// from it. A `front` this build cannot read is no facts, as from a store
/// an older build wrote.
fn index_facts(row: &StoredDocument, provider: &str) -> datalib_search_index::text::Facts {
    use crate::front_matter::{Front, FrontValue};
    let front = row
        .front
        .as_deref()
        .and_then(Front::from_json)
        .unwrap_or_default();
    datalib_search_index::text::Facts {
        source_name: datalib_schema::providers::Provider::parse(provider)
            .map_or_else(|| provider.to_string(), |p| p.label().to_string()),
        front: front
            .facts()
            .iter()
            .filter_map(|f| match &f.value {
                FrontValue::Plain(v) | FrontValue::Text(v) | FrontValue::Name(v) => {
                    Some((f.key.clone(), v.clone()))
                }
                FrontValue::Null => None,
            })
            .collect(),
        places: Vec::new(),
    }
}

/// The card each of the documents in the JSON array `wanted` (bound as
/// `?1`) is, by document.
async fn contacts_of(
    pool: &SqlitePool,
    wanted: &str,
) -> Result<HashMap<String, NormalizedContact>> {
    let rows: Vec<datalib_schema::contact_records::ContactRecordRow> = sql!(
        "etl.render.store.read_back_contact_records",
        "SELECT * FROM contact_records \
          WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
          ORDER BY document_uuid"
    )
    .query_as()
    .bind(wanted)
    .fetch_all(pool)
    .await
    .context("read the contact records")?;
    rows.into_iter()
        .map(|r| {
            let contact = serde_json::from_str(&r.contact_json).with_context(|| {
                format!("contact record {} of {}", r.contact_key, r.document_uuid)
            })?;
            Ok((r.document_uuid, contact))
        })
        .collect()
}

/// Record which of `documents` this store keeps though a run could not
/// render them again. One it holds nothing of is not kept.
async fn mark_kept(
    conn: &mut sqlx::SqliteConnection,
    documents: impl Iterator<Item = &str>,
) -> Result<()> {
    sql!(
        "etl.render.store.insert_kept_documents",
        "INSERT OR IGNORE INTO kept_documents (document_uuid) \
         SELECT uuid FROM node_renders WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(&documents.collect::<BTreeSet<_>>())?)
    .execute(&mut *conn)
    .await
    .context("record the documents a render kept")?;
    Ok(())
}

async fn group_by_document<T>(
    pool: &SqlitePool,
    sql: Sql,
    key: &str,
    wanted: &str,
) -> Result<HashMap<String, Vec<T>>, sqlx::Error>
where
    T: for<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow>,
{
    use futures::TryStreamExt;
    let mut by_doc: HashMap<String, Vec<T>> = HashMap::new();
    let mut rows = sql.query().bind(wanted).fetch(pool);
    while let Some(row) = rows.try_next().await? {
        let doc: String = row.try_get(key)?;
        by_doc.entry(doc).or_default().push(T::from_row(&row)?);
    }
    Ok(by_doc)
}

impl IndexedMarkdownStore {
    /// The problems this step found in each of `scopes`, a document's uuid
    /// or a raw record's `<table>:<id>`.
    async fn problems_of(
        &self,
        conn: &mut sqlx::SqliteConnection,
        scopes: impl IntoIterator<Item = &str>,
    ) -> Result<Vec<String>> {
        crate::grid_index::PROBLEM_NODES_OF_SCOPES
            .query_scalar()
            .bind(serde_json::to_string(
                &scopes.into_iter().collect::<BTreeSet<_>>(),
            )?)
            .bind(&self.finder()?.step_id)
            .fetch_all(conn)
            .await
            .context("list the problems filed before")
    }

    /// Put the problems `found` in place of `before`, each a node under what
    /// it is about ([`problem::file`]) and stamped against the one it
    /// rewrites.
    async fn put_problems<'p>(
        &self,
        conn: &mut sqlx::SqliteConnection,
        before: Vec<String>,
        found: impl IntoIterator<Item = &'p ProblemRow>,
    ) -> Result<()> {
        let finder = self.finder()?;
        let found = datalib_schema::problems::one_per_id(found.into_iter().cloned());
        let named: BTreeSet<&str> = found.iter().flat_map(problem::candidates).collect();
        let nodes = held_nodes(conn, &named).await?;
        let uuids: BTreeSet<String> = before
            .into_iter()
            .chain(found.iter().map(problem::uuid_of))
            .collect();
        let earlier = held_problems(conn, &uuids).await?;
        let now = datalib_time::split_stamp(&self.now);
        let now = datalib_time::join_stamp(&now.utc, now.tz_offset.as_deref());
        let mut wanted = Vec::with_capacity(found.len());
        let mut news = Vec::new();
        for row in &found {
            let node = problem::node_found_now(row, &finder.step_id, &nodes, &now);
            let held = earlier.get(&node.uuid);
            let rows = node
                .rows(finder.provider, finder.provider.label())?
                .stamped(held);
            if held.is_none_or(|e| !rows.says_what(e)) {
                news.push(row);
            }
            wanted.push(rows);
        }
        datalib_schema::problems::note_recorded(news);
        self.make_problems_be(conn, uuids, &earlier, &wanted).await
    }

    /// Write those of `wanted` that differ from `held`, and delete what is
    /// in `uuids` and not among them.
    async fn make_problems_be(
        &self,
        conn: &mut sqlx::SqliteConnection,
        uuids: BTreeSet<String>,
        held: &HashMap<String, ProblemRows>,
        wanted: &[ProblemRows],
    ) -> Result<()> {
        let kept: HashSet<&str> = wanted.iter().map(|p| p.own.uuid.as_str()).collect();
        let gone: Vec<String> = uuids
            .into_iter()
            .filter(|uuid| !kept.contains(uuid.as_str()))
            .collect();
        let differing: Vec<ProblemRows> = wanted
            .iter()
            .filter(|p| held.get(&p.own.uuid) != Some(p))
            .cloned()
            .collect();
        crate::grid_index::replace_problem_nodes(conn, &self.write_lock, gone, &differing).await
    }

    fn finder(&self) -> Result<&Finder> {
        self.finder
            .as_ref()
            .context("a reader of a render store files no problems")
    }

    /// Say the documents `rows` are about were kept, and why: each of
    /// `rows` goes over the row of the same id, if there is one, beside
    /// the problems the document's last render left.
    pub fn keep_documents(&self, rows: &[ProblemRow]) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            mark_kept(conn, rows.iter().map(|r| r.scope_key.as_str())).await?;
            self.put_problems(conn, Vec::new(), rows).await
        })
    }

    /// A document's problems without the document: what a run records
    /// for one it tried to produce and could not, keeping what it had.
    /// Same sweep as [`put_document`](Self::put_document)'s, so producing
    /// it next time clears these.
    pub fn put_document_problems(&self, document_uuid: &str, rows: &[ProblemRow]) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let before = self.problems_of(conn, [document_uuid]).await?;
            self.put_problems(conn, before, rows).await?;
            mark_kept(conn, rows.iter().map(|r| r.scope_key.as_str())).await
        })
    }

    /// Problems not attached to any document — a payload that would not
    /// deserialize has no `document_uuid` to be filed under. Keyed by the
    /// raw-store entity id, `<table>:<id>`. `whole_tables` names the
    /// tables the caller read every row of: their entity-scoped
    /// problems are replaced by `problems`, so an entity that reads
    /// cleanly now is cleared. An entity in `problems` from any other
    /// table is replaced by name and its neighbours are left alone.
    pub fn put_entity_problems(
        &self,
        whole_tables: &[&str],
        problems: &[ProblemRow],
    ) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let mut before = self
                .problems_of(conn, problems.iter().map(|p| p.scope_key.as_str()))
                .await?;
            let ranges: Vec<[String; 2]> = whole_tables
                .iter()
                .map(|table| {
                    let start = format!("{table}:");
                    let end = datalib_etl::key_range::prefix_end(&start)
                        .context("a prefix with an end")?;
                    anyhow::Ok([start, end])
                })
                .collect::<Result<_>>()?;
            before.extend(
                PROBLEM_NODES_OF_TABLES
                    .query_scalar::<String>()
                    .bind(serde_json::to_string(&ranges)?)
                    .bind(&self.finder()?.step_id)
                    .fetch_all(&mut **conn)
                    .await
                    .context("list the problems of the tables read whole")?,
            );
            self.put_problems(conn, before, problems).await
        })
    }

    /// Every commit in this store as `(hash, message)`, newest first.
    /// Empty without doltlite.
    pub fn log(&self) -> Result<Vec<(String, String)>> {
        blocking(async {
            if !datalib_etl::doltlite_raw::has_dolt_extensions(&self.pool).await {
                return Ok(Vec::new());
            }
            let rows = sql!(
                "etl.render.store.read_dolt_log",
                "SELECT commit_hash, message FROM dolt_log()"
            )
            .query()
            .fetch_all(&self.pool)
            .await
            .context("read dolt_log")?;
            rows.into_iter()
                .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
                .collect()
        })
    }

    pub fn documents(&self, pin: &datalib_etl::pin::Pin) -> Result<Vec<RenderedDocument>> {
        self.documents_matching(None, pin)
    }

    pub fn changed_since(
        &self,
        cursor: Option<&str>,
        pin: &datalib_etl::pin::Pin,
    ) -> Result<datalib_etl::doltlite_raw::DiffScan> {
        blocking(datalib_etl::doltlite_raw::scan_render_units(
            &self.pool,
            cursor,
            pin,
            &datalib_etl::doltlite_raw::DiffScanSpec {
                // Nothing in a render store fans out to "re-index
                // everything": every row already names the document it
                // belongs to. The providers need this for tables like
                // `users` / `channels`, whose rename shows up inside
                // every rendered doc; by the time rows reach here that
                // fan-out has already happened, on the render side.
                fanout_query: None,
                render_unit_query: "
                    SELECT DISTINCT document_uuid FROM (
                        SELECT coalesce(to_document_uuid, from_document_uuid,
                                        to_uuid, from_uuid) AS document_uuid
                          FROM dolt_diff_datalib_nodes
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                        UNION
                        SELECT coalesce(to_src_document_uuid, from_src_document_uuid)
                                 AS document_uuid
                          FROM dolt_diff_edges
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                        UNION
                        SELECT coalesce(to_document_uuid, from_document_uuid) AS document_uuid
                          FROM dolt_diff_contact_records
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                        UNION
                        SELECT coalesce(to_document_uuid, from_document_uuid) AS document_uuid
                          FROM dolt_diff_node_filings
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                        UNION
                        SELECT coalesce(to_uuid, from_uuid) AS document_uuid
                          FROM dolt_diff_node_renders
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    )
                    WHERE document_uuid IS NOT NULL
                ",
            },
        ))
    }

    /// [`documents`](Self::documents), restricted to `only` when it is
    /// `Some`. An id in `only` with no document behind it is simply
    /// absent from the result — that is how a *deletion* reaches the
    /// caller, which compares what it asked for against what it got.
    ///
    /// Reads at `pin`, which must be the commit the caller's
    /// [`changed_since`](Self::changed_since) scanned to — otherwise the
    /// changed set and the rows behind it describe different commits. This
    /// is the read side of the store; the write side above deliberately does
    /// not go through the pinned views, since a render step writing its own
    /// store has nothing to protect itself from.
    pub fn documents_matching(
        &self,
        only: Option<&HashSet<String>>,
        pin: &datalib_etl::pin::Pin,
    ) -> Result<Vec<RenderedDocument>> {
        let _ = pin; // the reader was opened at it, in `open_for_reading`
        blocking(async {
            // Only the documents asked for: an unchanged source asks for
            // none, and must not cost a read of all of them.
            let mds: Vec<StoredDocument> = match only {
                Some(keep) if keep.is_empty() => return Ok(Vec::new()),
                Some(keep) => sql!(
                    "etl.render.store.read_back_documents_in_set",
                    stored_document!(
                        "",
                        "json_each(?1) CROSS JOIN node_renders r ON r.uuid = json_each.value",
                        "ORDER BY r.uuid"
                    )
                )
                .query_as()
                .bind(serde_json::to_string(keep)?),
                None => sql!(
                    "etl.render.store.read_back_all_documents",
                    stored_document!("", "node_renders r", "ORDER BY r.uuid")
                )
                .query_as(),
            }
            .fetch_all(&self.pool)
            .await
            .context("read documents")?;
            if mds.is_empty() {
                return Ok(Vec::new());
            }
            // One read per table rather than a lookup per document.
            let wanted = serde_json::to_string(
                &mds.iter()
                    .map(|m| m.document_uuid.as_str())
                    .collect::<Vec<_>>(),
            )?;
            let mut rows_by_doc = group_by_document::<datalib_schema::datalib_nodes::DatalibNode>(
                &self.pool,
                sql!(
                    "etl.render.store.read_back_datalib_nodes",
                    "SELECT * FROM datalib_nodes INDEXED BY nodes_by_document \
                  WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
                  ORDER BY document_uuid, uuid"
                ),
                "document_uuid",
                &wanted,
            )
            .await
            .context("read nodes")?;
            let mut edges_by_doc = group_by_document::<datalib_schema::edges::EdgeRow>(
                &self.pool,
                sql!(
                    "etl.render.store.read_back_edges",
                    "SELECT * FROM edges INDEXED BY edges_by_src_document \
                  WHERE src_document_uuid IN (SELECT value FROM json_each(?1)) \
                  ORDER BY src_document_uuid, edge_uuid"
                ),
                "src_document_uuid",
                &wanted,
            )
            .await
            .context("read edges")?;
            let mut filings_by_doc = group_by_document::<datalib_schema::node_filings::FilingRow>(
                &self.pool,
                sql!(
                    "etl.render.store.read_back_filings",
                    "SELECT * FROM node_filings \
                  WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
                  ORDER BY document_uuid, node_uuid, under_uuid"
                ),
                "document_uuid",
                &wanted,
            )
            .await
            .context("read filings")?;
            let mut contacts_by_doc = contacts_of(&self.pool, &wanted).await?;
            let mut photos_by_doc =
                group_by_document::<datalib_schema::source_photos::SourcePhotoRow>(
                    &self.pool,
                    sql!(
                        "etl.render.store.read_back_source_photos",
                        "SELECT * FROM source_photos \
                      WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
                      ORDER BY document_uuid, photo_uuid"
                    ),
                    "document_uuid",
                    &wanted,
                )
                .await
                .context("read source photos")?;
            let mut images_by_doc = group_by_document::<datalib_schema::row_images::RowImageRow>(
                &self.pool,
                sql!(
                    "etl.render.store.read_back_row_images",
                    "SELECT * FROM row_images \
                      WHERE document_uuid IN (SELECT value FROM json_each(?1)) \
                      ORDER BY document_uuid, row_uuid, blake3"
                ),
                "document_uuid",
                &wanted,
            )
            .await
            .context("read the images rows carry")?;
            let mut out = Vec::with_capacity(mds.len());
            for md in mds {
                let rows = rows_by_doc.remove(&md.document_uuid).unwrap_or_default();
                let edges = edges_by_doc.remove(&md.document_uuid).unwrap_or_default();
                let filings = filings_by_doc.remove(&md.document_uuid).unwrap_or_default();
                let contact = contacts_by_doc.remove(&md.document_uuid).map(Box::new);
                let photos = photos_by_doc
                    .remove(&md.document_uuid)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| {
                        serde_json::from_str(&r.photo_json).with_context(|| {
                            format!("source photo {} of {}", r.photo_uuid, r.document_uuid)
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let images = images_by_doc
                    .remove(&md.document_uuid)
                    .unwrap_or_default()
                    .iter()
                    .map(datalib_schema::row_images::RowImageRow::image)
                    .collect();
                // `renderer_version` is `"<index>.<render>"`; the render
                // half is what the renderer declared.
                let render_version =
                    crate::grid_index::render_version_of(md.renderer_version.as_deref())
                        .unwrap_or(0);
                out.push(RenderedDocument {
                    document_uuid: md.document_uuid.clone(),
                    source_id: md.source_id.clone(),
                    render_unit_key: md.render_unit_key.clone(),
                    render_version,
                    rows,
                    sections: Vec::new(),
                    text_hash_blake3: md.text_hash_blake3.clone(),
                    heading: md.heading.clone(),
                    front: md
                        .front
                        .as_deref()
                        .and_then(crate::front_matter::Front::from_json)
                        .unwrap_or_default(),
                    edges,
                    contact,
                    filings,
                    photos,
                    images,
                    problems: Vec::new(),
                });
            }
            Ok(out)
        })
    }

    /// The card each of `documents` is, by document, and nothing else of
    /// them: what the grid index reads to fill its contacts alone.
    pub fn contacts_matching(
        &self,
        documents: &[String],
    ) -> Result<HashMap<String, NormalizedContact>> {
        blocking(contacts_of(&self.pool, &serde_json::to_string(documents)?))
    }

    /// What problems have beside their nodes: those of `only`, or every
    /// one in the store.
    pub fn problem_nodes(&self, only: Option<&[String]>) -> Result<Vec<ProblemNodeRow>> {
        blocking(async {
            match only {
                Some(uuids) => sql!(
                    "etl.render.store.read_problem_nodes_among",
                    "SELECT * FROM problem_nodes \
                      WHERE uuid IN (SELECT value FROM json_each(?)) ORDER BY uuid"
                )
                .query_as()
                .bind(serde_json::to_string(uuids)?),
                None => sql!(
                    "etl.render.store.read_problem_nodes",
                    "SELECT * FROM problem_nodes ORDER BY uuid"
                )
                .query_as(),
            }
            .fetch_all(&self.pool)
            .await
            .context("read the problems filed as nodes")
        })
    }

    /// The problems whose `problem_nodes` row is not what it was at `from`.
    pub(crate) fn problem_nodes_changed(
        &self,
        from: &str,
        pin: &datalib_etl::pin::Pin,
    ) -> Result<Vec<String>> {
        let changed = blocking(datalib_etl::doltlite_raw::changed_keys(
            &self.pool,
            "problem_nodes",
            from,
            pin.commit(),
        ))?;
        Ok(changed.into_iter().map(|c| c.key).collect())
    }

    /// Counts by severity of the problems this step found, over the whole
    /// store: what the step reports at its end. Not the download's, which
    /// name its own step.
    pub fn own_problem_counts(&self) -> Result<HashMap<Severity, i64>> {
        blocking(async {
            let rows: Vec<(String, i64)> = sql!(
                "etl.render.store.count_problems_by_severity",
                "SELECT severity, COUNT(*) FROM problem_nodes WHERE step_id = ? GROUP BY severity"
            )
            .query_as()
            .bind(&self.finder()?.step_id)
            .fetch_all(&self.pool)
            .await
            .context("count problems")?;
            rows.into_iter()
                .map(|(word, n)| {
                    let severity = Severity::parse(&word).with_context(|| {
                        format!("problem_nodes.severity: unknown spelling {word:?}")
                    })?;
                    Ok((severity, n))
                })
                .collect()
        })
    }

    /// One `dolt_commit` for the whole render, not one per document.
    pub fn commit(&self, summary: &str) -> Result<Option<String>> {
        blocking(datalib_etl::doltlite_raw::commit_run(&self.pool, summary))
    }

    /// Make the problems this store files for the download `step_id` exactly
    /// `found`, each under the first of the nodes `names` gives its raw
    /// record that the store holds. Only what differs is written: a library
    /// may hold thousands that no run changes.
    pub fn file_download_problems(
        &self,
        step_id: &str,
        found: &[ProblemRow],
        names: impl Fn(&str, &str) -> Vec<problem::NodeName>,
    ) -> Result<()> {
        use datalib_etl::download_problems::Subject;
        let provider = self.finder()?.provider;
        let named: Vec<Vec<problem::NodeName>> = found
            .iter()
            .map(|row| match Subject::parse(&row.scope_key) {
                Some(Subject::Record { table, id }) => names(table, id),
                _ => Vec::new(),
            })
            .collect();
        let keys: Vec<(&str, String)> = named
            .iter()
            .flatten()
            .filter_map(|name| match name {
                problem::NodeName::Upstream(kind, id) => Some((*kind, id.clone())),
                _ => None,
            })
            .collect();
        let by_upstream = self.nodes_by_upstream(&keys)?;
        let units: Vec<&str> = named
            .iter()
            .flatten()
            .filter_map(|name| match name {
                problem::NodeName::RenderUnit(key) => Some(key.as_str()),
                _ => None,
            })
            .collect();
        let by_unit: HashMap<String, String> = self
            .documents_for_render_units(&units)?
            .into_iter()
            .collect();
        let uuids: Vec<Vec<&str>> = named
            .iter()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| match name {
                        problem::NodeName::Uuid(uuid) => Some(uuid.as_str()),
                        problem::NodeName::Upstream(kind, id) => by_upstream
                            .get(&(kind.to_string(), id.clone()))
                            .map(String::as_str),
                        problem::NodeName::RenderUnit(key) => by_unit.get(key).map(String::as_str),
                    })
                    .collect()
            })
            .collect();
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let asked: BTreeSet<&str> = uuids.iter().flatten().copied().collect();
            let held = held_nodes(conn, &asked).await?;
            let mut wanted = Vec::with_capacity(found.len());
            for (row, uuids) in found.iter().zip(&uuids) {
                let nodes: Vec<&problem::HeldNode> =
                    uuids.iter().filter_map(|uuid| held.get(*uuid)).collect();
                let filing = problem::filing_of_download(row, step_id, &nodes);
                let node = problem::node_of(row, step_id, filing);
                wanted.push(node.rows(provider, provider.label())?);
            }
            let before: Vec<ProblemNodeRow> = PROBLEM_NODES_OF_STEP
                .query_as()
                .bind(step_id)
                .fetch_all(&mut **conn)
                .await
                .context("read the download's problems filed before")?;
            let uuids = before.iter().map(|p| p.uuid.clone()).collect();
            let held = held_problems_of(conn, before).await?;
            self.make_problems_be(conn, uuids, &held, &wanted).await
        })
    }

    /// A store from below [`LADDER`]'s second rung has its problems in
    /// `problems` and no node for any: file them, but for the download's,
    /// which the next render files, and a finding that nothing was lost.
    fn file_the_problems(&self) -> Result<()> {
        self.transaction(|| {
            blocking(async {
                let mut guard = self.write_lock.acquire().await?;
                let conn = guard.conn();
                let any: Option<i64> = sql!(
                    "etl.render.store.find_any_problem_node",
                    "SELECT 1 FROM problem_nodes LIMIT 1"
                )
                .query_scalar()
                .fetch_optional(&mut **conn)
                .await
                .context("look for a problem filed as a node")?;
                if any.is_some() {
                    return Ok(());
                }
                let found: Vec<ProblemRow> = sql!(
                    "etl.render.store.list_problems_of_an_earlier_build",
                    "SELECT * FROM problems \
                      WHERE stage <> 'fetch' AND severity <> 'info' AND reason <> 'noted' \
                      ORDER BY problem_uuid"
                )
                .query()
                .fetch_all(&mut **conn)
                .await
                .context("read an earlier build's problems")?
                .iter()
                .map(ProblemRow::from_row)
                .collect::<Result<_>>()?;
                let named: BTreeSet<&str> = found.iter().flat_map(problem::candidates).collect();
                let held = held_nodes(conn, &named).await?;
                let finder = self.finder()?;
                let wanted = problem::file(&found, &finder.step_id, finder.provider, &held)?;
                crate::grid_index::replace_problem_nodes(
                    conn,
                    &self.write_lock,
                    Vec::new(),
                    &wanted,
                )
                .await
            })
        })
    }

    /// The store's content version, its HEAD's tree. `None` without
    /// doltlite.
    pub fn content_version(&self) -> Result<Option<String>> {
        blocking(datalib_etl::doltlite_raw::content_version(&self.pool))
    }

    /// The version a seal of `commit` reports.
    pub fn tree_of(&self, commit: &str) -> Result<String> {
        blocking(datalib_etl::doltlite_raw::tree_of(&self.pool, commit))
    }

    /// The commit a consumer's cursor names, through a fold: see
    /// [`datalib_etl::doltlite_raw::resolve_commit`].
    pub fn resolve_commit(&self, commit: &str, tree: Option<&str>) -> Result<Option<String>> {
        blocking(datalib_etl::doltlite_raw::resolve_commit(
            &self.pool, commit, tree,
        ))
    }

    pub fn close(self) {
        blocking(self.pool.close());
    }
}

#[path = "indexed_markdown_update.rs"]
mod update;

#[cfg(test)]
#[path = "indexed_markdown_cost_tests.rs"]
mod cost_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::problems::{Problem, Reason, Scope, Severity, Stage};
    use datalib_schema::providers::Provider;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    fn store(dir: &Path) -> IndexedMarkdownStore {
        IndexedMarkdownStore::open(dir, Provider::Test).expect("open store")
    }

    /// Every lookup `put_nodes` and `remove_documents` make, and the
    /// lookup of a render unit's documents at each checkpoint, goes
    /// through an index: without them a full render is quadratic in the
    /// store's size. The render unit lookup scanned the documents at every
    /// checkpoint of a 135k-document render.
    #[test]
    fn replacing_a_document_finds_its_old_rows_by_index() {
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let mut statements = vec![
            DOCUMENTS_FOR_RENDER_UNITS,
            crate::grid_index::DELETE_DOCUMENT_DATALIB_NODES,
            PROBLEM_NODES_HELD,
            PROBLEM_NODES_OF_TABLES,
            NODES_PROBLEMS_NAME,
            ROWS_OF_PROBLEMS,
            crate::grid_index::PROBLEM_NODES_OF_SCOPES,
            REMOVED_SECTIONS,
            REMOVED_FOLDS,
            REMOVED_KEPT,
        ];
        statements.extend_from_slice(crate::grid_index::DELETE_PROBLEM_NODES);
        statements.extend_from_slice(crate::grid_index::DELETE_DOCUMENTS);
        statements.extend_from_slice(crate::grid_index::Store::Render.delete_contacts());
        statements.extend_from_slice(crate::grid_index::Store::Render.delete_node_owners());
        blocking(crate::grid_index::assert_searched_by_index(
            &st.pool,
            &statements,
        ));
        st.close();
    }

    /// A render pass looks up the node of each of the download's
    /// problems by its upstream key. With no index on the key, each lookup
    /// walked every node of the source.
    #[test]
    fn the_upstream_key_lookup_searches_its_index() {
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        // Audited: a constant statement of this module.
        let explain = Sql::dynamic(
            test_sql_id!(),
            format!("EXPLAIN QUERY PLAN {GRID_ROW_BY_UPSTREAM}"),
        );
        let plan: Vec<String> = blocking(
            explain
                .query()
                .bind("message")
                .bind("x")
                .fetch_all(&st.pool),
        )
        .unwrap()
        .iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect();
        assert!(
            plan.iter()
                .any(|d| d.starts_with("SEARCH datalib_nodes USING ")
                    && d.ends_with(
                        "INDEX nodes_by_upstream_key (upstream_entity_kind=? AND upstream_id=?)"
                    )),
            "{plan:?}"
        );
        st.close();
    }

    /// A store call from a thread with no runtime must hand its
    /// connection back to the pool. With a runtime built and dropped per
    /// call, sqlx's return-to-pool task died with the runtime, the pool's
    /// size fell to 0, and the next call opened a second connection to
    /// the same file while the first was still closing — `database is
    /// locked`, about once in thirty runs under a parallel test load.
    #[test]
    fn a_store_call_without_a_runtime_returns_its_connection_to_the_pool() {
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        assert!(tokio::runtime::Handle::try_current().is_err());
        for i in 0..3 {
            st.put_document(&doc(&format!("d{i}"), "fp")).unwrap();
            // `size` is the pool's own count of live connections; the
            // dying runtime dropped the guard that decrements it. Whether
            // it is idle yet is a race with the return task, so not asserted.
            assert_eq!(
                st.pool.size(),
                1,
                "call {i}: the one connection is still pooled"
            );
        }
        st.close();
    }

    /// A store already holding `n` one-row documents, `m0` … `m{n-1}`,
    /// committed. Filled by copying one seed row in a single statement,
    /// so the fill costs the same with or without the lookup indexes.
    fn store_holding(dir: &Path, n: usize) -> IndexedMarkdownStore {
        let st = store(dir);
        st.put_document(&doc("seed", "fp")).unwrap();
        let (_table, columns) = datalib_schema::datalib_nodes::COLUMNS[0];
        let copied: Vec<String> = columns
            .iter()
            .map(|c| match *c {
                "uuid" | "document_uuid" => "'m' || i".to_string(),
                other => other.to_string(),
            })
            .collect();
        // Audited: column names come from the derive's static list; `n` is
        // a number.
        let fill = Sql::dynamic(
            test_sql_id!(),
            format!(
            "WITH RECURSIVE k(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM k WHERE i + 1 < {n}) \
             INSERT INTO datalib_nodes ({}) SELECT {} FROM datalib_nodes, k WHERE uuid = 'seed'",
            columns.join(", "),
            copied.join(", "),
        ),
        );
        blocking(fill.query().execute(&st.pool)).unwrap();
        st.commit("fill").unwrap();
        st
    }

    /// Seconds to replace `replaced` of a store's documents in one batch,
    /// the way the render driver writes them.
    fn seconds_to_replace(st: &IndexedMarkdownStore, replaced: usize) -> f64 {
        let started = std::time::Instant::now();
        st.begin_batch().unwrap();
        for i in 0..replaced {
            st.put_document(&doc(&format!("m{i}"), "fp")).unwrap();
        }
        st.commit_batch().unwrap();
        started.elapsed().as_secs_f64()
    }

    /// Replacing a document costs about the same however many documents
    /// the store holds. Each `put_document` used to scan the whole of
    /// `datalib_nodes` for the document's old rows, so a full render was
    /// quadratic: a 20k-thread mailbox spent minutes there. Compared
    /// against a small store in the same process, so a slow machine
    /// slows both sides alike; each side's best of three, taken in turn,
    /// so a burst of load on a shared CI runner during one measurement
    /// is not read as a scan.
    #[test]
    fn replacing_a_document_does_not_slow_down_as_the_store_grows() {
        const REPLACED: usize = 700;
        const GROWTH: usize = 80;
        let small_dir = tempfile::tempdir().unwrap();
        let small = store_holding(small_dir.path(), REPLACED);
        let big_dir = tempfile::tempdir().unwrap();
        let big = store_holding(big_dir.path(), GROWTH * REPLACED);
        let (mut small_s, mut big_s) = (f64::MAX, f64::MAX);
        for _ in 0..3 {
            small_s = small_s.min(seconds_to_replace(&small, REPLACED));
            big_s = big_s.min(seconds_to_replace(&big, REPLACED));
        }
        assert!(
            big_s < 5.0 * small_s,
            "{GROWTH}x the documents made replacing {REPLACED} take {:.1}x as long \
             ({small_s:.3}s → {big_s:.3}s): a per-document lookup is scanning",
            big_s / small_s
        );
        small.close();
        big.close();
    }

    fn row(uuid: &str, document_uuid: &str) -> DatalibNode {
        let row = DatalibNode::builder()
            .uuid(uuid)
            .kind(datalib_schema::kinds::Kind::new("Test"));
        row_of(row, document_uuid)
    }

    /// A document that is the node it holds, its row built from the node.
    fn node_doc(node: datalib_schema::data_nodes::DataNodeRow) -> RenderedDocument {
        let mut d = doc(&node.uuid, "fp");
        d.rows = vec![row_of(DatalibNode::builder().node(&node), &node.uuid)];
        d
    }

    fn row_of(
        row: datalib_schema::datalib_nodes::DatalibNodeBuilder,
        document_uuid: &str,
    ) -> DatalibNode {
        row.provider(Provider::Test)
            .source_label("Test")
            .words("hello")
            .document_uuid(Some(document_uuid.to_string()))
            .created_at(Some("2026-01-01T00:00:00+00:00".to_string()))
            .is_document(true)
            .item_count(Some(3))
            .build()
            .expect("row")
    }

    /// A document whose pieces are `sections`, with a row under it for
    /// each node a piece names, as a renderer hands it over.
    fn with_pieces(
        mut d: RenderedDocument,
        sections: Vec<crate::section::Section>,
    ) -> RenderedDocument {
        for uuid in sections.iter().filter_map(|s| s.uuid.as_deref()) {
            if d.rows.iter().all(|r| r.uuid != uuid) {
                let mut piece = row(uuid, &d.document_uuid);
                piece.is_document = false;
                d.rows.push(piece);
            }
        }
        d.sections = sections;
        d
    }

    fn doc(document_uuid: &str, label: &str) -> RenderedDocument {
        doc_with(document_uuid, label, Vec::new())
    }

    /// A document's key moves with anything the store holds of it, a
    /// row's author too, which its pieces are drawn with, and comes back
    /// when it does.
    #[test]
    fn a_documents_key_moves_with_its_rows_and_comes_back_with_them() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let key = |s: &IndexedMarkdownStore| -> String {
            blocking(
                test_sql!("SELECT text_hash_blake3 FROM node_renders WHERE uuid = 'md-1'")
                    .query_scalar()
                    .fetch_one(&s.pool),
            )
            .unwrap()
        };
        let mut d = with_pieces(
            doc("md-1", ""),
            vec![crate::section::Section::says(
                Some("m1"),
                crate::blocks::markdown("Engage."),
            )],
        );
        s.put_document(&d).unwrap();
        let first = key(&s);
        d.rows[1].author = Some("William Riker".into());
        s.put_document(&d).unwrap();
        assert_ne!(key(&s), first, "the author its piece is drawn with moved");
        d.rows[1].author = None;
        s.put_document(&d).unwrap();
        assert_eq!(key(&s), first);
        s.close();
    }

    fn doc_with(document_uuid: &str, _label: &str, problems: Vec<ProblemRow>) -> RenderedDocument {
        RenderedDocument {
            text_hash_blake3: None,
            document_uuid: document_uuid.to_string(),
            source_id: "src".into(),
            render_unit_key: None,
            render_version: 7,
            rows: vec![row(document_uuid, document_uuid)],
            sections: Vec::new(),
            front: Default::default(),
            heading: None,
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems,
        }
    }

    fn edge(edge_uuid: &str, src: &str, dst: &str) -> datalib_schema::edges::EdgeRow {
        datalib_schema::edges::EdgeRow {
            kind: datalib_schema::edges::EdgeKind::Link.as_i64(),
            edge_uuid: edge_uuid.into(),
            src_document_uuid: src.into(),
            src_anchor_uuid: None,
            dst_document_uuid: dst.into(),
            dst_anchor_uuid: None,
            label: None,
        }
    }

    /// The reader takes each table in one ordered read and groups it in
    /// memory, where it used to look each document up — a full scan apiece
    /// under `dolt_at_`, so a 20k-document store took minutes. The grouping
    /// must still put every row and edge under its own document, in key
    /// order, and `only` must still drop the rest.
    #[test]
    /// A document's card round-trips through the store with every field
    /// it had, and a re-render that is no card drops it, the way a
    /// re-render drops stale edges.
    fn a_contact_record_travels_with_its_document() {
        use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let mut riker =
            NormalizedContact::new("src", "email:riker@enterprise.org", ContactKind::Person);
        riker.names = vec!["Will Riker".into()];
        riker.handles = vec![
            ContactHandle::email(None, "riker@enterprise.org"),
            ContactHandle::phone(Some("cell".into()), "(555) 010-1234"),
        ];
        let mut d = doc("a", "fp");
        d.contact = Some(Box::new(riker.clone()));
        st.put_document(&d).unwrap();
        st.commit("with riker").unwrap();
        st.close();

        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        let pin = rd.pin().unwrap().clone();
        let docs = rd.documents_matching(None, &pin).unwrap();
        assert_eq!(docs[0].contact.as_deref(), Some(&riker));
        rd.close();

        let st = store(td.path());
        st.put_document(&doc("a", "fp")).unwrap();
        let rows: i64 = blocking(
            test_sql!("SELECT count(*) FROM contact_records")
                .query_scalar()
                .fetch_one(&st.pool),
        )
        .unwrap();
        assert_eq!(rows, 0);
        st.close();
    }

    /// A table an earlier build wrote goes at the next open, whatever its
    /// name, and the store holds what one made afresh does. Slack's store
    /// kept 209,472 rows of the retired `source_contacts`, which no code
    /// had been written to drop.
    #[test]
    fn a_table_this_build_does_not_have_goes_at_the_next_open() {
        let td = tempfile::tempdir().unwrap();
        let tables = |st: &IndexedMarkdownStore| -> Vec<String> {
            blocking(
                test_sql!("SELECT name FROM sqlite_master ORDER BY name")
                    .query_scalar()
                    .fetch_all(&st.pool),
            )
            .unwrap()
        };
        let st = store(td.path());
        let fresh = tables(&st);
        st.put_document(&doc("a", "fp")).unwrap();
        blocking(async {
            for statement in [
                test_sql!("CREATE TABLE source_contacts (key TEXT PRIMARY KEY, name TEXT)"),
                test_sql!("CREATE INDEX source_contacts_by_name ON source_contacts (name)"),
                test_sql!("INSERT INTO source_contacts VALUES ('riker', 'Will Riker')"),
                test_sql!("CREATE TABLE \"odd \"\"name\" (id TEXT PRIMARY KEY)"),
            ] {
                statement.query().execute(&st.pool).await?;
            }
            anyhow::Ok(())
        })
        .unwrap();
        st.commit("an earlier build").unwrap();
        st.close();

        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        assert_eq!(tables(&rd), fresh);
        let pin = rd.pin().unwrap().clone();
        assert_eq!(rd.documents_matching(None, &pin).unwrap().len(), 1);
        rd.close();

        // The next open finds nothing to do, so it commits nothing.
        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        assert_eq!(rd.pin().unwrap(), &pin);
        rd.close();
    }

    /// A node in no document is one of the store's owners as a document
    /// is: listed under its render unit, by the sweep, by its version and
    /// read back whole; a document that takes its uuid ends it as a node,
    /// and removing it takes its row.
    #[test]
    fn a_node_emitted_on_its_own_is_an_owner_like_a_document() {
        use crate::grid_index::RenderedNode;
        use datalib_schema::data_nodes::DataNodeRow;
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let label = RenderedNode::new(
            DataNodeRow::new(
                "label",
                "src",
                datalib_schema::kinds::Kind::new("Email Label"),
            )
            .named(Some("Missions".to_string()))
            .place(),
            Provider::Email,
            "Email",
            "mailboxes",
            7,
        );
        st.put_nodes(&[label.clone().into()]).unwrap();
        st.put_document(&doc("a", "fp")).unwrap();
        assert_eq!(
            st.documents_for_render_units(&["mailboxes"]).unwrap(),
            [("mailboxes".to_string(), "label".to_string())]
        );
        let mut owners = st.all_owners().unwrap();
        owners.sort();
        assert_eq!(owners, ["a", "label"]);
        assert_eq!(st.all_document_uuids().unwrap(), ["a"]);
        assert!(st.render_versions().unwrap().contains(&7));
        st.commit("a node and a document").unwrap();
        st.close();

        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        let wanted: HashSet<String> = ["label".to_string(), "a".to_string()].into();
        assert_eq!(
            rd.nodes_matching(&wanted).unwrap(),
            std::slice::from_ref(&label)
        );
        assert_eq!(rd.owners_in(&["label".to_string()]).unwrap(), ["label"]);
        rd.close();

        let st = store(td.path());
        st.put_document(&doc("label", "fp")).unwrap();
        assert!(st
            .documents_for_render_units(&["mailboxes"])
            .unwrap()
            .is_empty());
        st.put_nodes(&[label.clone().into()]).unwrap();
        assert_eq!(
            st.all_document_uuids().unwrap(),
            ["a"],
            "the node ends the document"
        );
        st.remove_documents(&["label".to_string()]).unwrap();
        assert_eq!(st.all_owners().unwrap(), ["a"]);
        let rows: i64 = blocking(
            test_sql!("SELECT count(*) FROM datalib_nodes WHERE document_uuid IS NULL")
                .query_scalar()
                .fetch_one(&st.pool),
        )
        .unwrap();
        assert_eq!(rows, 0);
        st.close();
    }

    /// A filing is the document's, like its contacts: read back with it,
    /// and gone when a re-render no longer names it. A node that is the
    /// document's own row is read back as that row.
    #[test]
    fn filings_travel_with_their_document() {
        use datalib_schema::data_nodes::{DataNodeRow, Lineage};
        use datalib_schema::node_filings::FilingRow;
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let channel = DataNodeRow::new(
            "channel",
            "src",
            datalib_schema::kinds::Kind::new("Slack Channel"),
        )
        .place();
        let thread = DataNodeRow::new("a", "src", datalib_schema::kinds::Kind::new("Slack Thread"))
            .under(&Lineage::top().below(&channel));
        let mut d = node_doc(thread.clone());
        d.filings = vec![FilingRow::new("a", "a", "label")];
        st.put_document(&d).unwrap();
        st.commit("with a filing").unwrap();
        st.close();

        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        let pin = rd.pin().unwrap().clone();
        let docs = rd.documents_matching(None, &pin).unwrap();
        let own = docs[0].rows.iter().find(|r| r.uuid == "a").unwrap();
        assert_eq!(
            DataNodeRow::of_row(own),
            DataNodeRow {
                created_at: own.created_at.clone(),
                ..thread.sort_key(Some(own.sort_key.clone()))
            }
        );
        assert_eq!(docs[0].filings, vec![FilingRow::new("a", "a", "label")]);
        rd.close();

        let st = store(td.path());
        st.put_document(&doc("a", "fp")).unwrap();
        let n: i64 = blocking(
            test_sql!("SELECT count(*) FROM node_filings")
                .query_scalar()
                .fetch_one(&st.pool),
        )
        .unwrap();
        assert_eq!(n, 0);
        st.close();
    }

    /// A document's sections are kept with it: a re-render replaces
    /// them, a document read back from the store (no sections) keeps
    /// them, and removing the document removes them, leaving other
    /// documents' alone.
    #[test]
    fn sections_travel_with_their_document() {
        use crate::section::Section;
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        type Kept = (String, String, Option<String>, String, Option<String>);
        let kept = |st: &IndexedMarkdownStore| -> Vec<Kept> {
            blocking(
                test_sql!(
                    "SELECT document_uuid, order_key, uuid, text, form FROM sections \
                     ORDER BY document_uuid, order_key"
                )
                .query_as()
                .fetch_all(&st.pool),
            )
            .unwrap()
        };
        let with = |id: &str, sections: Vec<Section>| with_pieces(doc(id, "fp"), sections);
        let item = |uuid: &str, said: &str| {
            Section::item(
                uuid,
                "msg".into(),
                crate::item::Item::new(
                    datalib_schema::sections::ItemForm::Message,
                    vec![blocks::Block::Plain(said.into())],
                ),
            )
        };
        st.put_document(&with(
            "a",
            vec![
                item("a-1", "hi"),
                Section::says(Some("m2"), blocks::markdown("<div>Data: yes</div>\n")),
            ],
        ))
        .unwrap();
        st.put_document(&with("b", vec![item("b", "b")])).unwrap();
        let message = || Some("message".to_string());
        let at = |i: usize| OrderKey::position(i).into_string();
        let b = ("b".into(), at(0), Some("b".into()), "b".into(), message());
        assert_eq!(
            kept(&st),
            vec![
                (
                    "a".into(),
                    at(0),
                    Some("a-1".into()),
                    "hi".into(),
                    message()
                ),
                (
                    "a".into(),
                    at(1),
                    Some("m2".into()),
                    "<div>Data: yes</div>\n".into(),
                    None
                ),
                b.clone(),
            ]
        );

        st.put_document(&with("a", vec![item("a", "bye")])).unwrap();
        let a_now = ("a".into(), at(0), Some("a".into()), "bye".into(), message());
        assert_eq!(kept(&st), vec![a_now.clone(), b.clone()]);

        let read_back = RenderedDocument {
            text_hash_blake3: Some("held".into()),
            ..doc("a", "fp")
        };
        st.put_document(&read_back).unwrap();
        assert_eq!(kept(&st), vec![a_now, b.clone()], "read back: kept");

        st.remove_documents(&["a".to_string()]).unwrap();
        assert_eq!(kept(&st), vec![b]);
        st.close();
    }

    /// A document of the paging tests: one node, `pieces` as its
    /// sections and `problems` about it.
    fn paged_doc(document_uuid: &str, pieces: &[&str], problems: &[&str]) -> RenderedDocument {
        use crate::section::Section;
        let sections = pieces
            .iter()
            .map(|p| {
                Section::says(
                    Some(p),
                    blocks::markdown(&format!("<div>{p} says {document_uuid}</div>\n")),
                )
            })
            .collect();
        with_pieces(
            doc_with(
                document_uuid,
                "fp",
                problems.iter().map(|p| problem(p, document_uuid)).collect(),
            ),
            sections,
        )
    }

    /// The render store a page leaves, over an earlier run's documents,
    /// written as one page or one document at a time.
    fn paged_store(dir: &Path, by_page: bool) -> serde_json::Value {
        let node = |uuid: &str| -> Emitted {
            crate::grid_index::RenderedNode::new(
                datalib_schema::data_nodes::DataNodeRow::new(
                    uuid,
                    "src",
                    datalib_schema::kinds::Kind::new("Folder"),
                )
                .named(Some(uuid.to_string()))
                .place(),
                Provider::Test,
                "Test",
                "folders",
                7,
            )
            .into()
        };
        let earlier: Vec<Emitted> = vec![
            paged_doc("md-a", &["a-1"], &["p-a-kept", "p-a-gone"]).into(),
            paged_doc("md-k", &["k-1"], &[]).into(),
            paged_doc("md-g", &["g-1"], &["p-g"]).into(),
            paged_doc("md-x", &["x-1"], &[]).into(),
            node("md-n"),
        ];
        let st = store(dir).with_now("2026-01-01T00:00:00+00:00");
        st.put_nodes(&earlier).unwrap();
        st.commit("earlier").unwrap();
        st.close();

        // A re-render with a section changed and one added, a problem kept
        // and one new; a document read back without sections; one with no
        // rows left; one named twice; a new one; a node that was a document
        // and a document that was a node, between the documents.
        let mut a = paged_doc("md-a", &["a-1", "a-2"], &["p-a-kept", "p-a-new"]);
        a.sections[0] = crate::section::Section::says(
            Some("a-1"),
            blocks::markdown("<div>a-1 changed</div>\n"),
        );
        let mut k = paged_doc("md-k", &[], &[]);
        k.text_hash_blake3 = Some("held".into());
        let mut g = paged_doc("md-g", &[], &["p-g-left"]);
        g.rows.clear();
        let page: Vec<Emitted> = vec![
            a.into(),
            k.into(),
            node("md-x"),
            g.into(),
            paged_doc("md-t", &["t-1"], &["p-t-1"]).into(),
            node("n-new"),
            paged_doc("md-n", &["n-1"], &[]).into(),
            paged_doc("md-b", &["b-1"], &[]).into(),
            paged_doc("md-t", &["t-2"], &["p-t-2"]).into(),
        ];
        let st = store(dir).with_now("2026-02-01T00:00:00+00:00");
        if by_page {
            st.put_nodes(&page).unwrap();
        } else {
            for one in &page {
                st.put_nodes(std::slice::from_ref(one)).unwrap();
            }
        }
        st.commit("the page").unwrap();
        st.close();
        blocking(datalib_store_dump::dump(&path_for(dir), |table| {
            match table {
                // Which build wrote the store, and when.
                "_datalib_meta" => datalib_store_dump::Keep::Nothing,
                _ => datalib_store_dump::Keep::Rows,
            }
        }))
    }

    /// A page of documents leaves the render store as writing them one
    /// after another does: every table, the problems' first-seen stamps
    /// among them. Guards `put_nodes` against a page that loses a
    /// document's sections, a named-twice document's order, or the stamps
    /// its problems carry over.
    #[test]
    fn a_page_writes_what_its_documents_one_at_a_time_do() {
        let td = tempfile::tempdir().unwrap();
        let paged = paged_store(&td.path().join("paged/src/render_markdown"), true);
        let single = paged_store(&td.path().join("single/src/render_markdown"), false);
        assert_eq!(paged, single);

        let rows = |table: &str, key: &str| -> Vec<String> {
            paged[table]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r[key].as_str().unwrap_or("").to_string())
                .collect()
        };
        let sections: BTreeSet<String> = rows("sections", "uuid").into_iter().collect();
        assert_eq!(
            sections,
            ["a-1", "a-2", "b-1", "k-1", "n-1", "t-2"]
                .map(String::from)
                .into(),
            "md-k keeps its sections; md-g's, md-x's and md-t's first go"
        );
        let documents: BTreeSet<String> = paged["datalib_nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["is_document"].as_i64() == Some(1))
            .map(|r| r["uuid"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            documents,
            ["md-a", "md-b", "md-k", "md-n", "md-t"]
                .map(String::from)
                .into(),
            "md-x is a node now, and md-n a document"
        );
        let in_no_document: BTreeSet<String> = paged["datalib_nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["document_uuid"].is_null() && r["kind"] != "Problem")
            .map(|r| r["uuid"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(in_no_document, ["md-x", "n-new"].map(String::from).into());
        // Each problem's node, with when it was first seen.
        let problems: BTreeMap<String, String> = paged["datalib_nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["kind"] == "Problem")
            .map(|r| {
                (
                    r["uuid"].as_str().unwrap().to_string(),
                    r["created_at"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let at = |item: &str, document: &str| problem::uuid_of(&problem(item, document));
        assert_eq!(
            problems.keys().cloned().collect::<BTreeSet<_>>(),
            [
                at("p-a-kept", "md-a"),
                at("p-a-new", "md-a"),
                at("p-g-left", "md-g"),
                at("p-t-2", "md-t")
            ]
            .into(),
            "md-g keeps the problem it carries though it has no rows left"
        );
        for (item, seen) in [("p-a-kept", "2026-01-01"), ("p-a-new", "2026-02-01")] {
            let held = &problems[&at(item, "md-a")];
            assert!(held.starts_with(seen), "{item}: {held}");
        }
    }

    /// Writing a page runs as many statements for ten documents as for
    /// a hundred: none runs once a document. One at a time, it was about
    /// 25 a document (issue #2303).
    #[test]
    fn a_page_runs_the_same_statements_however_many_documents_it_holds() {
        let ran = |n: usize, by_page: bool| -> usize {
            let td = tempfile::tempdir().unwrap();
            let docs: Vec<RenderedDocument> = (0..n)
                .map(|i| {
                    paged_doc(
                        &format!("md-{i:03}"),
                        &[&format!("m-{i:03}")],
                        &[&format!("p-{i:03}")],
                    )
                })
                .collect();
            let page: Vec<Emitted> = docs.iter().cloned().map(Emitted::from).collect();
            // Before the store opens: only a connection opened while it
            // records is recorded.
            let recording = datalib_sql_work::record_under(td.path());
            let st = store(td.path());
            recording.take();
            st.transaction(|| {
                if by_page {
                    st.put_nodes(&page)
                } else {
                    docs.iter().try_for_each(|md| st.put_document(md))
                }
            })
            .unwrap();
            let ran = recording
                .take()
                .into_iter()
                .filter(|r| datalib_sql_work::judge::reads_or_writes_rows(&r.sql))
                .count();
            drop(recording);
            st.close();
            ran
        };
        let ten = ran(10, true);
        let hundred = ran(100, true);
        let hundred_alone = ran(100, false);
        assert!(ten > 0, "nothing was recorded");
        assert_eq!(ten, hundred, "a statement runs once a document");
        assert!(
            hundred * 10 < hundred_alone,
            "a page of 100 ran {hundred} statements, one at a time {hundred_alone}"
        );
    }

    /// A long email subject is the thread's name cut to a heading's length,
    /// and the search index took that cut name as its title, so the words
    /// past the cut found nothing. A document whose front matter has a
    /// `title` is indexed under it; one with none, under its row's name.
    #[test]
    fn a_document_is_indexed_under_its_front_matter_title() {
        use crate::front_matter::Front;
        use crate::section::Section;
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let named = |id: &str, name: &str, front: Front| {
            let row = DatalibNode::builder()
                .uuid(id)
                .kind(datalib_schema::kinds::Kind::new("Test"))
                .name(name.to_string());
            RenderedDocument {
                rows: vec![row_of(row, id)],
                sections: vec![Section::says(
                    None,
                    blocks::markdown("Tea, Earl Grey, hot.\n"),
                )],
                text_hash_blake3: Some(format!("hash-{id}")),
                front,
                ..doc(id, "fp")
            }
        };
        let cut = "Senior staff: the warp core breach drill moves to Thursday…";
        let whole = "Senior staff: the warp core breach drill moves to Thursday, \
                     bring the plasma flow figures";
        st.put_document(&named(
            "cut",
            cut,
            Front::new().name("name", cut).name("title", whole),
        ))
        .unwrap();
        st.put_document(&named(
            "short",
            "Ten Forward",
            Front::new().name("name", "Ten Forward"),
        ))
        .unwrap();
        let titles: Vec<(String, String)> = st
            .index_docs("src", &["cut".to_string(), "short".to_string()])
            .unwrap()
            .into_iter()
            .map(|d| (d.document_uuid, d.title))
            .collect();
        assert_eq!(
            titles,
            [
                ("cut".into(), whole.into()),
                ("short".into(), "Ten Forward".into())
            ]
        );
        st.close();
    }

    /// The index said how many documents it had left, which told nothing
    /// of how long they would take. Each node's size is the bytes of its
    /// piece's text as the store keeps it, whatever the renderer set; a
    /// node with no piece has none, and a document's bytes are its
    /// nodes'.
    #[test]
    fn a_nodes_size_is_its_pieces_bytes() {
        use crate::section::Section;
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let mut a = with_pieces(
            doc("a", "fp"),
            vec![
                Section::says(Some("a1"), blocks::markdown("Make it so.\n")),
                Section::says(Some("a2"), blocks::markdown("Engagé\n")),
            ],
        );
        for row in &mut a.rows {
            row.size_bytes = Some(4096);
        }
        st.put_document(&a).unwrap();
        st.put_document(&RenderedDocument {
            sections: vec![Section::says(Some("b"), blocks::markdown("Pagé\n"))],
            ..doc("b", "fp")
        })
        .unwrap();
        st.put_document(&doc("c", "fp")).unwrap();
        st.commit("three documents").unwrap();
        let stored: Vec<(String, i64)> = blocking(
            test_sql!(
                "SELECT uuid, length(CAST(text AS BLOB)) FROM sections \
                 WHERE uuid IS NOT NULL ORDER BY uuid"
            )
            .query_as()
            .fetch_all(&st.pool),
        )
        .unwrap();
        let sizes: Vec<(String, Option<i64>)> = blocking(
            test_sql!("SELECT uuid, size_bytes FROM datalib_nodes ORDER BY uuid")
                .query_as()
                .fetch_all(&st.pool),
        )
        .unwrap();
        st.close();
        let piece = |uuid: &str| stored.iter().find(|(u, _)| u == uuid).unwrap().1;
        let (a1, a2, b) = (piece("a1"), piece("a2"), piece("b"));
        assert!(
            a1 > 0 && a2 > 0 && b > 0,
            "the pieces hold text: {stored:?}"
        );
        let of = |uuid: &str, size: Option<i64>| (uuid.to_string(), size);
        assert_eq!(
            sizes,
            [
                of("a", None),
                of("a1", Some(a1)),
                of("a2", Some(a2)),
                of("b", Some(b)),
                of("c", None)
            ]
        );

        let sums = |only: Option<&[&str]>| -> i64 {
            let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
                .unwrap()
                .expect("a committed store is readable");
            let only: Option<Vec<String>> =
                only.map(|ids| ids.iter().map(|s| s.to_string()).collect());
            let bytes = rd.text_bytes(only.as_deref()).unwrap();
            rd.close();
            bytes
        };
        assert_eq!(sums(None), a1 + a2 + b);
        assert_eq!(sums(Some(&["b"])), b);
        assert_eq!(sums(Some(&["c"])), 0);

        let st = store(td.path());
        st.remove_documents(&["a".to_string()]).unwrap();
        st.commit("a goes").unwrap();
        st.close();
        assert_eq!(sums(None), b);
    }

    /// A store that kept each document's size apart climbs to sizing each
    /// node by its piece in place, without a render: a node with no piece
    /// loses the size it had, and the sizes summed are what the table held.
    #[test]
    fn a_store_that_sized_documents_climbs_to_sizing_nodes() {
        let td = tempfile::tempdir().unwrap();
        let path = path_for(td.path());
        let indexes: Vec<&str> = lookup_indexes().collect();
        blocking(async {
            let pool = datalib_etl::doltlite_raw::open_derived_indexed(
                &path,
                &store_ddl_at(6),
                &indexes,
                datalib_etl::doltlite_raw::StoreKind::Render,
            )
            .await
            .unwrap();
            for (uuid, document, size) in [
                ("a", "a", Some(6)),
                ("a1", "a", Some(1)),
                ("a2", "a", None),
                ("b1", "b", None),
            ] {
                test_sql!(
                    "INSERT INTO datalib_nodes \
                     (uuid, provider, kind, source_label, is_document, sort_key, preview, \
                      body_hash_blake3, document_uuid, size_bytes) \
                     VALUES (?, 'test', 'Test', 'Test', 0, '', '', '', ?, ?)"
                )
                .query()
                .bind(uuid)
                .bind(document)
                .bind(size)
                .execute(&pool)
                .await
                .unwrap();
            }
            for (document, key, uuid, text) in [
                ("a", "a0", Some("a1"), "abc"),
                ("a", "a1", Some("a2"), "dé"),
                ("b", "a0", Some("b1"), "xy"),
                ("b", "a1", None, "unnamed"),
            ] {
                test_sql!(
                    "INSERT INTO sections \
                     (document_uuid, order_key, uuid, text, text_form, aside, unread, \
                      author_named) \
                     VALUES (?, ?, ?, ?, 'plain', 0, 0, 0)"
                )
                .query()
                .bind(document)
                .bind(key)
                .bind(uuid)
                .bind(text)
                .execute(&pool)
                .await
                .unwrap();
            }
            test_sql!("INSERT INTO document_sizes VALUES ('a', 6), ('b', 9)")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            datalib_store_meta::write(
                &pool,
                datalib_etl::doltlite_raw::StoreKind::Render,
                &shape_at(6),
            )
            .await
            .unwrap();
            datalib_etl::doltlite_raw::commit_run(&pool, "sized by document")
                .await
                .unwrap();
            pool.close().await;
        });

        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("the climbed store is in this build's shape");
        let sizes: Vec<(String, Option<i64>)> = blocking(
            test_sql!("SELECT uuid, size_bytes FROM datalib_nodes ORDER BY uuid")
                .query_as()
                .fetch_all(&rd.pool),
        )
        .unwrap();
        let of = |uuid: &str, size: Option<i64>| (uuid.to_string(), size);
        assert_eq!(
            sizes,
            [
                of("a", None),
                of("a1", Some(3)),
                of("a2", Some(3)),
                of("b1", Some(2))
            ]
        );
        assert_eq!(rd.text_bytes(Some(&["a".to_string()])).unwrap(), 6);
        let tables: i64 = blocking(
            test_sql!("SELECT COUNT(*) FROM sqlite_master WHERE name = 'document_sizes'")
                .query_scalar()
                .fetch_one(&rd.pool),
        )
        .unwrap();
        assert_eq!(tables, 0, "the climb retires document_sizes");
        rd.close();
    }

    /// A store of 0.63.0 kept each piece at its position. It climbs in
    /// place, each piece and fold taking the key of its position, so its
    /// documents stay readable while its sources render again.
    #[test]
    fn a_store_keyed_by_position_climbs_to_order_keys() {
        let td = tempfile::tempdir().unwrap();
        let path = path_for(td.path());
        let indexes: Vec<&str> = lookup_indexes().collect();
        blocking(async {
            let pool = datalib_etl::doltlite_raw::open_derived_indexed(
                &path,
                &store_ddl_at(4),
                &indexes,
                datalib_etl::doltlite_raw::StoreKind::Render,
            )
            .await
            .unwrap();
            for (id, seq) in [("a", 0), ("a", 1), ("a", 17), ("b", 0)] {
                test_sql!(
                    "INSERT INTO sections \
                     (document_uuid, seq, text, text_form, aside, unread, author_named) \
                     VALUES (?, ?, 'Engage.', 'plain', 0, 0, 0)"
                )
                .query()
                .bind(id)
                .bind(seq)
                .execute(&pool)
                .await
                .unwrap();
            }
            test_sql!(
                "INSERT INTO folds (document_uuid, seq, class, summary) \
                 VALUES ('a', 1, 'log', 'Captain''s log')"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            datalib_store_meta::write(
                &pool,
                datalib_etl::doltlite_raw::StoreKind::Render,
                &shape_at(4),
            )
            .await
            .unwrap();
            datalib_etl::doltlite_raw::commit_run(&pool, "as 0.63.0 wrote it")
                .await
                .unwrap();
            pool.close().await;
        });

        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("the climbed store is in this build's shape");
        let keys = |table: &str| -> Vec<(String, String)> {
            blocking(
                Sql::dynamic(
                    test_sql_id!(),
                    format!("SELECT document_uuid, order_key FROM {table} ORDER BY 1, 2"),
                )
                .query_as()
                .fetch_all(&rd.pool),
            )
            .unwrap()
        };
        let at = |id: &str, n: usize| (id.to_string(), OrderKey::position(n).into_string());
        assert_eq!(
            keys("sections"),
            [at("a", 0), at("a", 1), at("a", 17), at("b", 0)]
        );
        assert_eq!(keys("folds"), [at("a", 1)]);
        rd.close();
    }

    /// A store whose nodes hold their position climbs without it and
    /// keeps every node, so its documents stay readable through the
    /// upgrade.
    #[test]
    fn a_store_whose_nodes_hold_a_position_climbs_without_it() {
        let td = tempfile::tempdir().unwrap();
        let path = path_for(td.path());
        let indexes: Vec<&str> = lookup_indexes().collect();
        blocking(async {
            let pool = datalib_etl::doltlite_raw::open_derived_indexed(
                &path,
                &store_ddl_at(5),
                &indexes,
                datalib_etl::doltlite_raw::StoreKind::Render,
            )
            .await
            .unwrap();
            test_sql!(
                "INSERT INTO datalib_nodes \
                 (uuid, provider, kind, source_label, is_document, sort_key, message_index, \
                  preview, body_hash_blake3) \
                 VALUES ('m1', 'test', 'Test Message', 'Test', 0, '', 3, 'Engage.', '')"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            datalib_store_meta::write(
                &pool,
                datalib_etl::doltlite_raw::StoreKind::Render,
                &shape_at(5),
            )
            .await
            .unwrap();
            datalib_etl::doltlite_raw::commit_run(&pool, "as 0.64.0 wrote it")
                .await
                .unwrap();
            pool.close().await;
        });

        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("the climbed store is in this build's shape");
        let nodes: Vec<(String, String)> = blocking(
            test_sql!("SELECT uuid, preview FROM datalib_nodes")
                .query_as()
                .fetch_all(&rd.pool),
        )
        .unwrap();
        assert_eq!(nodes, [("m1".to_string(), "Engage.".to_string())]);
        rd.close();
    }

    /// A store whose nodes hold a hash of their text climbs without it
    /// and keeps every node.
    #[test]
    fn a_store_whose_nodes_hold_a_hash_climbs_without_it() {
        let td = tempfile::tempdir().unwrap();
        let path = path_for(td.path());
        let indexes: Vec<&str> = lookup_indexes().collect();
        blocking(async {
            let pool = datalib_etl::doltlite_raw::open_derived_indexed(
                &path,
                &store_ddl_at(7),
                &indexes,
                datalib_etl::doltlite_raw::StoreKind::Render,
            )
            .await
            .unwrap();
            test_sql!(
                "INSERT INTO datalib_nodes \
                 (uuid, provider, kind, source_label, is_document, sort_key, preview, \
                  body_hash_blake3) \
                 VALUES ('m1', 'test', 'Test Message', 'Test', 0, '', 'Engage.', 'af1349b9')"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            datalib_store_meta::write(
                &pool,
                datalib_etl::doltlite_raw::StoreKind::Render,
                &shape_at(7),
            )
            .await
            .unwrap();
            datalib_etl::doltlite_raw::commit_run(&pool, "as rung 7 wrote it")
                .await
                .unwrap();
            pool.close().await;
        });

        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("the climbed store is in this build's shape");
        let nodes: Vec<(String, String)> = blocking(
            test_sql!("SELECT uuid, preview FROM datalib_nodes")
                .query_as()
                .fetch_all(&rd.pool),
        )
        .unwrap();
        assert_eq!(nodes, [("m1".to_string(), "Engage.".to_string())]);
        rd.close();
    }

    /// A rung reads the shape it was written for: a store from before
    /// `sections` keyed its rows by `document_uuid` would fail it, and the
    /// render step with it. A store in any other shape skips the ladder and
    /// is rebuilt, which renders every document and writes its size.
    #[test]
    fn a_store_in_another_shape_is_rebuilt_rather_than_climbed() {
        let td = tempfile::tempdir().unwrap();
        let path = path_for(td.path());
        let indexes = lookup_indexes_before_the_ladder();
        blocking(async {
            let pool = datalib_etl::doltlite_raw::open_derived_indexed(
                &path,
                &store_ddl_at(0),
                &indexes,
                datalib_etl::doltlite_raw::StoreKind::Render,
            )
            .await
            .unwrap();
            test_sql!(
                "INSERT INTO sections \
                 (document_uuid, seq, text, text_form, aside, unread, author_named) \
                 VALUES ('a', 0, 'abc', 'plain', 0, 0, 0)"
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            for older in [
                test_sql!("ALTER TABLE sections RENAME COLUMN document_uuid TO markdown_uuid"),
                test_sql!("UPDATE _datalib_meta SET value = 'older' WHERE key = 'schema_hash'"),
            ] {
                older.query().execute(&pool).await.unwrap();
            }
            datalib_etl::doltlite_raw::commit_run(&pool, "an older build's shape")
                .await
                .unwrap();
            pool.close().await;
        });

        store(td.path()).close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("the rebuilt store is in this build's shape");
        assert_eq!(
            rd.text_bytes(None).unwrap(),
            0,
            "rebuilt empty, for a render"
        );
        rd.close();
    }

    /// A rung reads and writes each table in the shape it was written for.
    /// A change to such a table needs a rung of its own: this spells each
    /// out, so one made without a rung fails here rather than emptying it.
    #[test]
    fn each_laddered_table_is_what_its_rung_made() {
        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            norm(DOCUMENT_SIZES_OF_AN_EARLIER_BUILD.1),
            norm(
                "CREATE TABLE IF NOT EXISTS document_sizes (
                    document_uuid TEXT NOT NULL,
                    text_bytes INTEGER NOT NULL,
                    PRIMARY KEY (document_uuid)
                )"
            )
        );
        assert_eq!(
            norm(datalib_schema::problem_nodes::DDL[0].1),
            norm(
                "CREATE TABLE IF NOT EXISTS problem_nodes (
                    uuid TEXT NOT NULL,
                    source_id TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    severity TEXT NOT NULL,
                    code TEXT NOT NULL,
                    step_id TEXT NOT NULL,
                    PRIMARY KEY (uuid)
                )"
            )
        );
        assert_eq!(
            norm(datalib_schema::kept_documents::DDL[0].1),
            norm(
                "CREATE TABLE IF NOT EXISTS kept_documents (
                    document_uuid TEXT NOT NULL,
                    PRIMARY KEY (document_uuid)
                )"
            )
        );
        assert_eq!(
            datalib_schema::sections::DDL[0].1,
            SECTIONS_KEYED_BY_POSITION
                .replace("seq INTEGER", "order_key TEXT")
                .replace("(document_uuid, seq)", "(document_uuid, order_key)")
        );
        assert_eq!(
            datalib_schema::folds::DDL[0].1,
            FOLDS_KEYED_BY_POSITION
                .replace("seq INTEGER", "order_key TEXT")
                .replace("(document_uuid, seq)", "(document_uuid, order_key)")
        );
        assert_eq!(
            NODES_WITH_BODY_HASH,
            NODES_WITH_MESSAGE_INDEX.replace("    message_index INTEGER,\n", "")
        );
        assert_eq!(
            DATALIB_NODES_DDL[0].1,
            NODES_WITH_BODY_HASH.replace("    body_hash_blake3 TEXT NOT NULL,\n", "")
        );
        assert_eq!(datalib_store_meta::ladder::top(LADDER), 8);
        assert_ne!(schema_hash(), shape().tables);
    }

    /// The search index reads a document's kept sections with the author
    /// and time of the row each is, in order, and only the documents it
    /// asks for, at the commit the reader opened. An item whose row names
    /// no author takes the label its header shows ("Description"), which
    /// leads its chunk.
    #[test]
    fn a_reader_gets_kept_sections_with_their_rows_facts() {
        use crate::section::Section;
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        for id in ["a", "b"] {
            let d = with_pieces(
                doc(id, "fp"),
                vec![
                    Section::says(
                        Some(&format!("{id}-opening")),
                        blocks::markdown("Page text\n"),
                    ),
                    Section::item(
                        &format!("{id}-1"),
                        "msg".into(),
                        crate::item::Item {
                            heading: Some("Description".into()),
                            ..crate::item::Item::new(
                                datalib_schema::sections::ItemForm::Message,
                                vec![blocks::Block::Plain("hi".into())],
                            )
                        },
                    ),
                ],
            );
            st.put_document(&d).unwrap();
        }
        st.commit("two documents").unwrap();
        st.close();

        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        let got = rd.kept_sections(&["a".to_string()]).unwrap();
        let shape: Vec<_> = got
            .iter()
            .map(|k| {
                (
                    k.order_key.clone(),
                    k.uuid.as_deref(),
                    k.form.is_none(),
                    k.author.as_deref(),
                    k.created_at.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (
                    OrderKey::position(0).into_string(),
                    Some("a-opening"),
                    true,
                    None,
                    Some("2026-01-01T00:00:00+00:00")
                ),
                (
                    OrderKey::position(1).into_string(),
                    Some("a-1"),
                    false,
                    Some("Description"),
                    Some("2026-01-01T00:00:00+00:00")
                ),
            ]
        );
        let to_index = rd.documents_to_index(&["b".to_string()]).unwrap();
        assert_eq!(
            to_index
                .iter()
                .map(|d| (d.row.document_uuid.as_str(), d.provider.as_str()))
                .collect::<Vec<_>>(),
            [("b", Provider::Test.as_str())],
            "each document with its document row's provider"
        );
        rd.close();
    }

    /// Every chunk a document is cut into reads back as the words it was
    /// cut from, and nothing the index drew around them: the facts line, an
    /// envelope, the marks. One cut from another rendering reads as nothing,
    /// since its bytes are no place in this one.
    #[test]
    fn a_passage_says_the_words_its_chunk_was_cut_from() {
        use crate::section::Section;
        use datalib_search_index::{chunk::four_bytes_a_token, Passage};
        let readings = |from: usize| -> String {
            (from..from + 600)
                .map(|n| format!("Reading n{n} is **nominal**. "))
                .collect()
        };
        let item = |id: &str, says: String| {
            Section::item(
                id,
                "msg".into(),
                crate::item::Item {
                    heading: Some("Geordi La Forge".into()),
                    ..crate::item::Item::new(
                        datalib_schema::sections::ItemForm::Message,
                        blocks::markdown(&says),
                    )
                },
            )
        };
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let d = with_pieces(
            doc("log", "fp"),
            vec![
                Section::says(
                    Some("log"),
                    blocks::markdown(&format!("# Log\n\n{}", readings(0))),
                ),
                item("m1", "Reading n1000 is in.".into()),
                item("m2", readings(2000)),
                Section::says(Some("end"), blocks::markdown("Reading n3000 closes it.")),
            ],
        );
        st.put_document(&d).unwrap();
        st.commit("a log").unwrap();
        st.close();

        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        let drawn = rd
            .index_docs("test", &["log".to_string()])
            .unwrap()
            .remove(0);
        let named = |text: &str| -> Vec<String> {
            text.split_whitespace()
                .filter(|w| {
                    w.strip_prefix('n')
                        .is_some_and(|d| d.parse::<u32>().is_ok())
                })
                .map(String::from)
                .collect()
        };
        let mut chunks = 0;
        for node in drawn.nodes() {
            let text: String = node.sections.iter().map(|s| s.text.as_str()).collect();
            for cut in node.prompted(&four_bytes_a_token).unwrap() {
                let passage = Passage {
                    key: drawn.key.clone(),
                    node: node.uuid.to_string(),
                    chunk: cut.chunk,
                };
                let said = rd
                    .passages(&[("log".to_string(), passage.clone())])
                    .unwrap();
                let said = &said["log"];
                let span = &text[cut.chunk.start..cut.chunk.end];
                assert!(!named(span).is_empty());
                assert_eq!(named(said), named(span), "{:?}", cut.chunk);
                for drawn_around in ["*", "#", "Source:", "Geordi"] {
                    assert!(!said.contains(drawn_around), "{drawn_around} in {said:.80}");
                }
                let stale = Passage {
                    key: datalib_search_index::IndexKey::drawn_now("another"),
                    ..passage
                };
                assert!(rd
                    .passages(&[("log".to_string(), stale)])
                    .unwrap()
                    .is_empty());
                chunks += 1;
            }
        }
        assert!(
            chunks > 6,
            "the long pieces are cut inside themselves: {chunks}"
        );
        rd.close();
    }

    #[test]
    fn a_pinned_read_groups_rows_and_edges_under_their_own_documents() {
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        st.transaction(|| {
            for id in ["b", "a", "c"] {
                let mut d = doc(id, "fp");
                for extra in ["z", "m"] {
                    let mut r = row(&format!("{id}-{extra}"), id);
                    r.is_document = false;
                    d.rows.push(r);
                }
                d.edges = vec![
                    edge(&format!("{id}-e2"), id, "a"),
                    edge(&format!("{id}-e1"), id, "c"),
                ];
                st.put_document(&d)?;
            }
            Ok(())
        })
        .unwrap();
        st.commit("three documents").unwrap();
        st.close();

        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("a committed store is readable");
        let pin = rd.pin().unwrap().clone();
        let shape = |docs: Vec<RenderedDocument>| -> Vec<(String, Vec<String>, Vec<String>)> {
            docs.into_iter()
                .map(|d| {
                    (
                        d.document_uuid,
                        d.rows.into_iter().map(|r| r.uuid).collect(),
                        d.edges.into_iter().map(|e| e.edge_uuid).collect(),
                    )
                })
                .collect()
        };
        let expect = |id: &str| {
            (
                id.to_string(),
                vec![id.to_string(), format!("{id}-m"), format!("{id}-z")],
                vec![format!("{id}-e1"), format!("{id}-e2")],
            )
        };

        let whole = rd.documents_matching(None, &pin).unwrap();
        assert_eq!(shape(whole), vec![expect("a"), expect("b"), expect("c")]);

        let only: HashSet<String> = ["c", "gone"].map(String::from).into();
        let some = rd.documents_matching(Some(&only), &pin).unwrap();
        assert_eq!(
            shape(some),
            vec![expect("c")],
            "an id with no document is absent"
        );

        let none = rd.documents_matching(Some(&HashSet::new()), &pin).unwrap();
        assert!(none.is_empty());
        rd.close();
    }

    /// A renderer that forgets to mark its document row, or marks two,
    /// fails its render outright: the old fallback ("the row whose uuid
    /// matches, else the first") is exactly the guess `is_document`
    /// exists to remove.
    #[test]
    fn a_document_must_have_exactly_one_document_row() {
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());

        let mut none = doc("d-none", "fp");
        none.rows[0].is_document = false;
        let err = st.put_document(&none).unwrap_err();
        assert!(
            format!("{err:#}").contains("none of its 1 rows is marked is_document"),
            "{err:#}"
        );

        let mut two = doc("d-two", "fp");
        two.rows.push(row("d-two-extra", "d-two"));
        let err = st.put_document(&two).unwrap_err();
        assert!(
            format!("{err:#}").contains("both marked is_document"),
            "{err:#}"
        );

        // Neither half-written document reached the store.
        let n: i64 = blocking(async {
            test_sql!("SELECT COUNT(*) FROM node_renders")
                .query_scalar()
                .fetch_one(&st.pool)
                .await
        })
        .unwrap();
        assert_eq!(n, 0);
        st.close();
    }

    fn problem(uuid: &str, scope: &str) -> ProblemRow {
        ProblemRow::new(
            "src",
            Stage::DatalibNode,
            Scope::Markdown(scope),
            Some(uuid),
            Severity::Warning,
            Problem::field("created_at", Reason::CoercionFailed, "not-a-date"),
        )
    }

    /// The write path has no skip of its own: the same document written
    /// twice is the same row twice, and doltlite reports nothing between
    /// the two commits. The store-level check is `dolt_diff` staying
    /// empty; here, that the second write is accepted and the row is one.
    #[tokio::test(flavor = "multi_thread")]
    async fn writing_the_same_document_twice_is_one_row() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        s.put_document(&doc("md-1", "fp-1")).unwrap();
        s.put_document(&doc("md-1", "fp-1")).unwrap();
        let n: i64 = blocking(async {
            test_sql!("SELECT COUNT(*) FROM node_renders")
                .query_scalar()
                .fetch_one(&s.pool)
                .await
        })
        .unwrap();
        assert_eq!(n, 1);
        assert_eq!(s.render_versions().unwrap(), [7].into_iter().collect());
    }

    /// A store an earlier build wrote keeps its documents but loses its
    /// storage report: the "Source Size" document and the
    /// `source_measurements` table go at the first open, and a second
    /// open finds nothing to do.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_earlier_builds_storage_report_is_removed_at_open() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        {
            let s = store(root);
            s.put_document(&doc("md-1", "fp-1")).unwrap();
            let mut report = doc("report", "fp-r");
            for row in &mut report.rows {
                row.kind = "Source Size".to_string();
            }
            s.put_document(&report).unwrap();
            blocking(async {
                for statement in [
                    test_sql!(
                        "CREATE TABLE source_measurements (subject TEXT, measured_at_utc TEXT, \
                         PRIMARY KEY (subject, measured_at_utc))"
                    ),
                    test_sql!(
                        "CREATE TABLE grid_rows (uuid VARCHAR(96) PRIMARY KEY, \
                         document_uuid VARCHAR(96), is_document INTEGER, kind TEXT)"
                    ),
                    test_sql!(
                        "INSERT INTO grid_rows VALUES ('report', 'report', 1, 'Source Size')"
                    ),
                ] {
                    statement.query().execute(&s.pool).await?;
                }
                anyhow::Ok(())
            })
            .unwrap();
            s.commit("an earlier build").unwrap();
            s.close();
        }
        let s = store(root);
        assert_eq!(
            s.holdings().unwrap(),
            Holdings {
                documents: 1,
                items: 3
            },
            "the report went and the document stayed"
        );
        let left: bool = blocking(async {
            test_sql!(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'source_measurements')"
            )
            .query_scalar()
            .fetch_one(&s.pool)
            .await
        })
        .unwrap();
        assert!(!left, "source_measurements is dropped");
        s.close();
        let s = store(root);
        assert_eq!(s.holdings().unwrap().documents, 1);
        s.close();
    }

    /// A table whose shape changed is made again empty and the others are
    /// kept, so an upgrade can leave a document's filings with no
    /// `node_renders` row. Its owner is still listed, or the sweep after the
    /// re-render could never remove them.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_owner_whose_node_renders_row_went_is_still_listed() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let mut d = doc("md-1", "fp");
        d.filings = vec![datalib_schema::node_filings::FilingRow::new(
            "md-1", "md-1", "label",
        )];
        s.put_document(&d).unwrap();
        blocking(async {
            test_sql!("DELETE FROM node_renders")
                .query()
                .execute(&s.pool)
                .await
        })
        .unwrap();
        assert_eq!(s.all_owners().unwrap(), ["md-1"]);
        s.remove_documents(&["md-1".to_string()]).unwrap();
        let nodes: i64 = blocking(async {
            test_sql!("SELECT COUNT(*) FROM node_filings")
                .query_scalar()
                .fetch_one(&s.pool)
                .await
        })
        .unwrap();
        assert_eq!(nodes, 0, "the sweep removes what the owner left");
        s.close();
    }

    /// A store an earlier build wrote keeps its documents in `markdowns`,
    /// or later in `documents`.
    /// Were they dropped with that table, the sweep after the re-render
    /// could not find the documents upstream no longer has, and their rows
    /// would stay in the grid for good.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_earlier_builds_documents_tables_are_carried_into_node_renders() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        {
            let s = store(root);
            s.put_document(&doc("md-1", "fp-1")).unwrap();
            s.put_document(&doc("md-2", "fp-2")).unwrap();
            blocking(async {
                for statement in [
                    test_sql!(
                        "CREATE TABLE markdowns (markdown_uuid VARCHAR(96) NOT NULL, \
                         source_id VARCHAR(64) NOT NULL, provider VARCHAR(32) NOT NULL, \
                         kind VARCHAR(32) NOT NULL, title TEXT, PRIMARY KEY (markdown_uuid))"
                    ),
                    test_sql!(
                        "INSERT INTO markdowns VALUES ('md-1', 'src', 'test', 'Chat', 'a title')"
                    ),
                    test_sql!(
                        "CREATE TABLE documents (document_uuid VARCHAR(96) NOT NULL, \
                         source_id VARCHAR(64) NOT NULL, renderer_version VARCHAR(32), \
                         PRIMARY KEY (document_uuid))"
                    ),
                    test_sql!("INSERT INTO documents VALUES ('md-2', 'src', '1.7')"),
                    // An earlier build kept no rows this build reads.
                    test_sql!("DELETE FROM node_renders"),
                    test_sql!("DELETE FROM datalib_nodes"),
                ] {
                    statement.query().execute(&s.pool).await?;
                }
                anyhow::Ok(())
            })
            .unwrap();
            s.commit("an earlier build").unwrap();
            assert!(
                s.all_owners().unwrap().is_empty(),
                "the documents are in markdowns"
            );
            s.close();
        }
        let s = store(root);
        let mut owners = s.all_owners().unwrap();
        owners.sort();
        assert_eq!(owners, ["md-1", "md-2"]);
        let left: bool = blocking(async {
            test_sql!(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master \
                 WHERE name IN ('markdowns', 'documents'))"
            )
            .query_scalar()
            .fetch_one(&s.pool)
            .await
        })
        .unwrap();
        assert!(!left, "markdowns and documents are dropped");
        s.close();
    }

    /// A document that does not say how many things it holds would
    /// read as holding none, and the Items column would quietly
    /// undercount; the render store refuses it instead.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_row_without_an_item_count_is_refused() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        let mut uncounted = doc("md-1", "fp-1");
        uncounted.rows[0].item_count = None;
        let err = s.put_document(&uncounted).unwrap_err();
        assert!(format!("{err:#}").contains("has no item_count"), "{err:#}");
        assert_eq!(s.holdings().unwrap(), Holdings::default());
    }

    /// Re-rendering replaces a document's rows rather than accumulating
    /// them — the delete-then-insert that makes a re-render idempotent.
    #[tokio::test(flavor = "multi_thread")]
    async fn re_rendering_a_document_replaces_its_rows() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        s.put_document(&doc("md-1", "fp-1")).unwrap();
        s.put_document(&doc("md-1", "fp-2")).unwrap();

        let n: i64 = blocking(async {
            test_sql!("SELECT COUNT(*) FROM datalib_nodes")
                .query_scalar()
                .fetch_one(&s.pool)
                .await
        })
        .unwrap();
        assert_eq!(n, 1, "one row, not two");
    }

    /// A document holding, beside its own row, the item `row_uuid`.
    fn doc_in(document_uuid: &str, row_uuid: &str, fp: &str) -> RenderedDocument {
        let mut d = doc(document_uuid, fp);
        let mut item = row(row_uuid, document_uuid);
        item.is_document = false;
        d.rows.push(item);
        d
    }

    /// A row that moved between two documents of one source — a message
    /// in a chat whose document id is minted from a name that changed —
    /// is taken over by the document
    /// that now emits it, whichever of the two renders first. Found by
    /// the provider contract harness on google_takeout: the incoming
    /// document failed on `UNIQUE constraint failed: datalib_nodes.uuid`
    /// while the old owner, rendered by an earlier run, still held it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_row_that_moved_between_documents_is_taken_over() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let earlier = store(root);
        earlier
            .put_document(&doc_in("doc-a", "row-1", "fp-a"))
            .unwrap();
        earlier.close();

        // A second open is a second run, whatever the clock says.
        let later = store(root);
        later
            .put_document(&doc_in("doc-b", "row-1", "fp-b"))
            .expect("the row moves to doc-b");
        let owner: String = blocking(async {
            test_sql!("SELECT document_uuid FROM datalib_nodes WHERE uuid = 'row-1'")
                .query_scalar()
                .fetch_one(&later.pool)
                .await
        })
        .unwrap();
        assert_eq!(owner, "doc-b");
        // doc-a re-renders without the row: its delete-by-owner must not
        // touch what doc-b now holds.
        later.put_document(&doc("doc-a", "fp-a2")).unwrap();
        let n: i64 = blocking(async {
            test_sql!("SELECT COUNT(*) FROM datalib_nodes WHERE uuid = 'row-1'")
                .query_scalar()
                .fetch_one(&later.pool)
                .await
        })
        .unwrap();
        assert_eq!(n, 1, "the moved row survives its old owner's re-render");
    }

    /// Two documents of one run minting one row uuid is a finding, not a
    /// move, and still fails.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_documents_in_one_run_minting_one_uuid_is_an_error() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        s.put_document(&doc_in("doc-a", "row-1", "fp-a")).unwrap();
        let err = s
            .put_document(&doc_in("doc-b", "row-1", "fp-b"))
            .expect_err("a same-run collision must fail");
        assert!(format!("{err:#}").contains("written this run"), "{err:#}");
    }

    /// The sweep is scoped to the document reprocessed. A document that
    /// was *skipped* this run keeps its problems — the failure mode
    /// worth a test, because the obvious "delete what wasn't re-emitted"
    /// rule empties the table on every steady-state run.
    #[tokio::test(flavor = "multi_thread")]
    async fn problems_survive_a_run_that_skipped_their_document() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        s.put_document(&doc_with("md-1", "fp-1", vec![problem("row-a", "md-1")]))
            .unwrap();
        s.put_document(&doc_with("md-2", "fp-1", vec![problem("row-b", "md-2")]))
            .unwrap();
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Warning)
                .copied(),
            Some(2)
        );

        // A second run that only reprocesses md-2, and finds it clean.
        s.put_document(&doc("md-2", "fp-2")).unwrap();

        let counts = s.own_problem_counts().unwrap();
        assert_eq!(
            counts.get(&Severity::Warning).copied(),
            Some(1),
            "md-2's problem cleared; md-1's must not have — it was never looked at"
        );
    }

    /// A document that comes back with no rows — every one rejected by
    /// validation — is not a document: its `node_renders` row goes, so a
    /// render unit sweep never finds it under the render unit it used to be in.
    /// The problems saying why stay. Found by the contract harness on a
    /// gitlab merge request re-keyed under another render unit whose rows all
    /// failed `created_at`: the store kept the old render unit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_re_rendered_with_no_rows_is_gone_render_unit_and_all() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        let mut first = doc("md-1", "fp-1");
        first.render_unit_key = Some("mr!17".into());
        s.put_document(&first).unwrap();
        assert_eq!(
            s.documents_for_render_units(&["mr!17"]).unwrap(),
            vec![("mr!17".to_string(), "md-1".to_string())]
        );

        let mut empty = doc_with("md-1", "fp-2", vec![problem("row-a", "md-1")]);
        empty.render_unit_key = Some("mr!17~new".into());
        empty.rows.clear();
        s.put_document(&empty).unwrap();

        assert!(
            s.documents_for_render_units(&["mr!17", "mr!17~new"])
                .unwrap()
                .is_empty(),
            "no node_renders row under either render unit"
        );
        assert!(s.all_document_uuids().unwrap().is_empty());
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Warning)
                .copied(),
            Some(1),
            "the record of why every row went stays"
        );
    }

    /// A problem clears when the document is reprocessed and comes back
    /// clean. This is "overwritten or removed upon later success".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fixed_document_loses_its_problems() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        s.put_document(&doc_with("md-1", "fp-1", vec![problem("row-a", "md-1")]))
            .unwrap();
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Warning)
                .copied(),
            Some(1)
        );

        s.put_document(&doc("md-1", "fp-2")).unwrap();
        assert!(
            s.own_problem_counts().unwrap().is_empty(),
            "reprocessed clean ⇒ no problem rows left"
        );
    }

    /// One record with the same thing wrong in two places: a deck that
    /// lacks two images. The two rows share an id, which once failed the
    /// write, and so the source's whole render.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_record_wrong_in_two_places_is_one_problem() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let twice = || {
            let at = |path: &str| ProblemRow {
                path: Some(path.to_string()),
                sample: path.to_string(),
                ..problem("row-a", "md-1")
            };
            vec![at("/slides/0"), at("/slides/1")]
        };
        let held = || -> Vec<String> {
            blocking(async {
                test_sql!(
                    "SELECT n.name FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid"
                )
                .query_scalar()
                .fetch_all(&s.pool)
                .await
            })
            .unwrap()
        };
        let is_one = || {
            let held = held();
            assert_eq!(held.len(), 1, "{held:?}");
            assert!(
                held[0].ends_with("2 times: /slides/0; /slides/1"),
                "{held:?}"
            );
        };
        s.put_document(&doc_with("md-1", "fp-1", twice())).unwrap();
        is_one();
        s.keep_documents(&twice()).unwrap();
        is_one();
        s.put_document_problems("md-1", &twice()).unwrap();
        is_one();
    }

    /// A document the run could not produce at all — a PDF whose
    /// conversion failed — carries its problem on its own scope with no
    /// document behind it, and the run that does produce it sweeps the
    /// problem like any other. Reported twice, it is one row with its
    /// first-seen stamp kept.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_that_failed_to_render_keeps_its_problem_until_it_renders() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        let failed = ProblemRow::new(
            "src",
            Stage::Render,
            Scope::Markdown("md-1"),
            Some("md-1"),
            Severity::Error,
            Problem::record(Reason::RenderFailed, "pdftotext: exit 1"),
        );
        s.put_document_problems("md-1", std::slice::from_ref(&failed))
            .unwrap();
        s.put_document_problems("md-1", &[failed]).unwrap();
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Error)
                .copied(),
            Some(1),
            "the same failure twice is one row"
        );
        assert!(
            s.all_document_uuids().unwrap().is_empty(),
            "no document behind it"
        );

        s.put_document(&doc("md-1", "fp-1")).unwrap();
        assert!(
            s.own_problem_counts().unwrap().is_empty(),
            "the run that produced the document swept its failure"
        );
    }

    /// The indexes on the tables a store has at its ladder's foot.
    fn lookup_indexes_before_the_ladder() -> Vec<&'static str> {
        lookup_indexes()
            .filter(|ddl| {
                !LADDERED
                    .iter()
                    .any(|(_, t)| ddl.contains(&format!(" ON {t} ")))
            })
            .collect()
    }

    fn failed(document: &str) -> ProblemRow {
        ProblemRow::new(
            "src",
            Stage::Render,
            Scope::Markdown(document),
            Some(document),
            Severity::Error,
            Problem::record(Reason::RenderFailed, "pdftotext: exit 1"),
        )
    }

    /// The problems a store holds as nodes: each one's document and
    /// parent, then its severity and code.
    fn filed(s: &IndexedMarkdownStore) -> Vec<(Option<String>, String, String, String)> {
        blocking(
            test_sql!(
                "SELECT n.document_uuid, n.parent_uuid, p.severity, p.code \
                 FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid \
                 ORDER BY 1, 2, 4"
            )
            .query_as()
            .fetch_all(&s.pool),
        )
        .unwrap()
    }

    /// A commit files every problem the store has as a node: under its
    /// document where there is one, and under the source's data, in no
    /// document, where there is none. It moves when the document
    /// appears, and goes when the problem does.
    #[test]
    fn a_problem_is_filed_where_what_it_is_about_is() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let data = datalib_uri::library::source_data_uuid("src");
        let at = |doc: Option<&str>, parent: &str, severity: &str, code: &str| {
            (
                doc.map(String::from),
                parent.to_string(),
                severity.to_string(),
                code.to_string(),
            )
        };
        s.put_document_problems("md-1", &[failed("md-1")]).unwrap();
        s.commit("it would not render").unwrap();
        assert_eq!(filed(&s), [at(None, &data, "error", "render_failed")]);
        assert_eq!(
            s.all_owners().unwrap().len(),
            1,
            "in no document, so a reader finds it as a node of its own"
        );
        assert!(
            s.rendered_owners().unwrap().is_empty(),
            "and no renderer made it, so no sweep takes it"
        );
        assert_eq!(s.commit("nothing new").unwrap(), None);

        s.put_document(&doc_with("md-1", "", vec![problem("p", "md-1")]))
            .unwrap();
        s.commit("it rendered, with a field lost").unwrap();
        let under = filed(&s);
        assert_eq!(under.len(), 1);
        assert_eq!(
            (under[0].0.as_deref(), under[0].1.as_str(), &under[0].2[..]),
            (Some("md-1"), "md-1", "warning")
        );
        assert_eq!(s.rendered_owners().unwrap(), ["md-1"]);

        s.put_document(&doc_with("md-1", "", vec![problem("p", "md-1")]))
            .unwrap();
        assert_eq!(
            s.commit("rendered again, the same").unwrap(),
            None,
            "a problem written again unchanged changes nothing"
        );

        s.remove_documents(&["md-1".to_string()]).unwrap();
        s.commit("it went").unwrap();
        assert_eq!(filed(&s), []);
        assert_eq!(s.all_owners().unwrap(), Vec::<String>::new());
    }

    fn missed(key: &str) -> ProblemRow {
        missed_field(key, None)
    }

    fn missed_field(key: &str, field: Option<&str>) -> ProblemRow {
        ProblemRow::new(
            "src",
            Stage::Fetch,
            Scope::Entity(key),
            field,
            Severity::Error,
            Problem::record(Reason::FetchFailed, "HTTP 503"),
        )
        .stamped(None, "2026-12-15T00:00:00Z", None)
    }

    /// What the download could not do is filed under its record's
    /// document, or under the download's step; a set that did not change
    /// writes nothing, a document rendered again keeps its own, and one
    /// fetched at last goes.
    #[test]
    fn a_download_problem_is_filed_once_and_goes_when_it_is_fixed() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let step = datalib_uri::library::step_uuid("src/ingest");
        let names = |_: &str, id: &str| {
            vec![
                problem::NodeName::Uuid(id.to_string()),
                problem::NodeName::RenderUnit("unit".into()),
            ]
        };
        let file = |found: &[ProblemRow]| {
            s.file_download_problems("src/ingest", found, names)
                .unwrap();
            s.commit("filed").unwrap()
        };
        let parents = || -> Vec<String> { filed(&s).into_iter().map(|f| f.1).collect() };
        let doc = |body| RenderedDocument {
            render_unit_key: Some("unit".into()),
            ..doc_with("md-1", body, vec![problem("p", "md-1")])
        };
        s.put_document(&doc("")).unwrap();
        s.commit("rendered").unwrap();
        let found = [
            missed("things:md-1"),
            missed_field("things:md-1", Some("a second one, on the same record")),
            missed("listing:things"),
        ];
        assert!(file(&found).is_some());
        let mut all = [vec!["md-1".to_string(); 3], vec![step.clone()]].concat();
        all.sort();
        let sorted = || {
            let mut p = parents();
            p.sort();
            p
        };
        assert_eq!(sorted(), all, "beside the problem the render found");
        assert_eq!(file(&found), None, "the same again writes nothing");

        s.put_document(&doc("")).unwrap();
        file(&found);
        assert_eq!(sorted(), all, "its document's rows were written again");

        file(&[missed("things:gone")]);
        assert_eq!(parents(), ["md-1", "md-1"], "found by the render unit");

        file(&[]);
        assert_eq!(parents(), ["md-1"], "the render's own stays");
    }

    /// What the index reads of a commit has the problems in it: the
    /// document's among its rows, and the one in no document as a node.
    #[test]
    fn a_reader_finds_the_problems_where_they_are_filed() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        s.put_document(&doc_with("md-1", "", vec![problem("p", "md-1")]))
            .unwrap();
        s.put_document_problems("md-2", &[failed("md-2")]).unwrap();
        s.commit("one of each").unwrap();
        s.close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("the store it just wrote");
        let problems = rd.problem_nodes(None).unwrap();
        assert_eq!(problems.len(), 2);
        let of = |severity: &str| {
            problems
                .iter()
                .find(|p| p.severity == severity)
                .expect("one of each")
                .uuid
                .clone()
        };
        let docs = rd.documents(rd.pin().unwrap()).unwrap();
        assert_eq!(docs.len(), 1);
        assert!(docs[0].rows.iter().any(|r| r.uuid == of("warning")));
        let alone = rd.nodes_matching(&HashSet::from([of("error")])).unwrap();
        assert_eq!(alone.len(), 1);
        rd.close();
    }

    /// A document a run could not render again keeps its old text, and
    /// its renderer's version counts for nothing until it renders.
    #[test]
    fn a_kept_document_is_kept_until_it_renders() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let mut old = doc("md-1", "");
        old.render_version = 6;
        s.put_document(&old).unwrap();
        s.put_document(&doc("md-2", "")).unwrap();
        s.keep_documents(&[failed("md-1")]).unwrap();
        assert_eq!(s.render_versions().unwrap(), BTreeSet::from([7]));
        s.put_document(&old).unwrap();
        assert_eq!(s.render_versions().unwrap(), BTreeSet::from([6, 7]));
    }

    /// What the builds up to rung 3 also kept: each problem in a table of
    /// its own, under the stage that found it, and the download's records
    /// by node. Such a build also kept findings that were no problem.
    fn keep_them_in_a_table(s: &IndexedMarkdownStore, rows: &[(&str, ProblemRow)]) {
        blocking(async {
            for (_, ddl) in [
                PROBLEMS_OF_AN_EARLIER_BUILD,
                ENTITY_ITEMS_OF_AN_EARLIER_BUILD,
            ] {
                Sql::ddl(test_sql_id!(), ddl)
                    .query()
                    .execute(&s.pool)
                    .await
                    .unwrap();
            }
            let insert = test_sql!(
                "INSERT INTO problems (problem_uuid, source_id, stage, severity, outcome, \
                 reason, scope_kind, scope_key, item_uuid, field, sample, first_seen_at_utc, \
                 changed_at_utc) VALUES (?, ?, ?, ?, 'ok', ?, ?, ?, ?, ?, ?, \
                 '2025-05-05T00:00:00.000000+00:00', '2025-05-05T00:00:00.000000+00:00')"
            );
            for (stage, row) in rows {
                for (uuid, severity) in [
                    (row.problem_uuid.clone(), row.severity.as_str()),
                    (format!("{}-finding", row.problem_uuid), "info"),
                ] {
                    insert
                        .query()
                        .bind(uuid)
                        .bind(&row.source_id)
                        .bind(*stage)
                        .bind(severity)
                        .bind(row.reason.as_str())
                        .bind(row.scope_kind.as_str())
                        .bind(&row.scope_key)
                        .bind(&row.item_uuid)
                        .bind(&row.field)
                        .bind(&row.sample)
                        .execute(&s.pool)
                        .await
                        .unwrap();
                }
            }
        });
    }

    /// Puts `sections` and `folds` back in the shape the builds below
    /// [`LADDER`]'s fifth rung wrote, each piece at its place in order,
    /// and gives each node the position and the hash of its text those
    /// builds kept.
    fn as_below_rung_5(pool: &sqlx::SqlitePool) {
        blocking(async {
            for column in [
                test_sql!("ALTER TABLE datalib_nodes ADD COLUMN message_index INTEGER"),
                test_sql!(
                    "ALTER TABLE datalib_nodes ADD COLUMN body_hash_blake3 TEXT NOT NULL DEFAULT ''"
                ),
            ] {
                column.query().execute(pool).await.unwrap();
            }
            for (table, before, columns) in [
                (
                    "sections",
                    SECTIONS_KEYED_BY_POSITION,
                    "uuid, text, text_form, form, heading, link, reactions, replies, \
                     replies_held, aside, branch, unread, author_named, addressed, labels, class",
                ),
                ("folds", FOLDS_KEYED_BY_POSITION, "class, summary"),
            ] {
                for text in [
                    format!("ALTER TABLE {table} RENAME TO {table}__keyed"),
                    before.to_string(),
                    format!(
                        "INSERT INTO {table} (document_uuid, seq, {columns}) \
                         SELECT document_uuid, \
                             ROW_NUMBER() OVER (PARTITION BY document_uuid ORDER BY order_key) - 1, \
                             {columns} FROM {table}__keyed"
                    ),
                    format!("DROP TABLE {table}__keyed"),
                ] {
                    Sql::dynamic(test_sql_id!(), text)
                        .query()
                        .execute(pool)
                        .await
                        .unwrap();
                }
            }
        });
    }

    fn retired_tables(s: &IndexedMarkdownStore) -> i64 {
        blocking(
            test_sql!(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('problems', 'entity_items')"
            )
            .query_scalar()
            .fetch_one(&s.pool),
        )
        .unwrap()
    }

    /// A store of the last release keeps the nodes it has, with their
    /// stamps, and loses the tables that said the same; the shape its
    /// step's parameters name is the one that release recorded, so nothing
    /// renders again.
    #[test]
    fn a_store_with_its_problems_twice_keeps_the_nodes() {
        assert!(shape_at(3).tables != shape_at(4).tables);
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path()).with_now("2026-01-01T00:00:00+00:00");
        s.put_document(&doc_with("md-1", "", vec![problem("p", "md-1")]))
            .unwrap();
        s.file_download_problems("src/ingest", &[missed("things:1")], |_, _| Vec::new())
            .unwrap();
        keep_them_in_a_table(&s, &[("render", problem("p", "md-1"))]);
        as_below_rung_5(&s.pool);
        blocking(async {
            datalib_store_meta::write(
                &s.pool,
                datalib_etl::doltlite_raw::StoreKind::Render,
                &shape_at(3),
            )
            .await
            .unwrap();
            datalib_etl::doltlite_raw::commit_run(&s.pool, "as the last release wrote it")
                .await
                .unwrap();
        });
        let nodes = |s: &IndexedMarkdownStore| -> Vec<(String, String)> {
            blocking(
                test_sql!("SELECT uuid, IFNULL(created_at, '') FROM datalib_nodes ORDER BY uuid")
                    .query_as()
                    .fetch_all(&s.pool),
            )
            .unwrap()
        };
        let held = (filed(&s), nodes(&s));
        s.close();
        let s = store(td.path());
        assert_eq!((filed(&s), nodes(&s)), held);
        assert_eq!(retired_tables(&s), 0);
        s.close();
    }

    /// The store the release before this one left, with a kept document
    /// and a lost field, climbs in place: the next open says which
    /// document was kept and files both problems, and nothing renders.
    #[test]
    fn a_store_from_before_the_problem_nodes_climbs_to_them_in_place() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let mut kept = doc("md-1", "");
        kept.render_version = 6;
        s.put_document(&kept).unwrap();
        s.put_document(&doc_with("md-2", "", vec![problem("p", "md-2")]))
            .unwrap();
        s.keep_documents(&[failed("md-1")]).unwrap();
        s.commit("as this build writes it").unwrap();
        let wanted = filed(&s);
        assert_eq!(wanted.len(), 2);
        keep_them_in_a_table(
            &s,
            &[
                ("datalib_node", problem("p", "md-2")),
                ("render", failed("md-1")),
                ("fetch", missed("things:1")),
            ],
        );
        as_below_rung_5(&s.pool);
        blocking(async {
            for undo in [
                test_sql!(
                    "DELETE FROM datalib_nodes WHERE uuid IN (SELECT uuid FROM problem_nodes)"
                ),
                test_sql!("DROP TABLE problem_nodes"),
                test_sql!("DROP TABLE kept_documents"),
            ] {
                undo.query().execute(&s.pool).await.unwrap();
            }
            datalib_store_meta::write(
                &s.pool,
                datalib_etl::doltlite_raw::StoreKind::Render,
                &shape_at(1),
            )
            .await
            .unwrap();
            datalib_etl::doltlite_raw::commit_run(&s.pool, "as the release before wrote it")
                .await
                .unwrap();
        });
        s.close();

        let s = store(td.path());
        assert_eq!(filed(&s), wanted, "the download's is left for the render");
        assert_eq!(s.render_versions().unwrap(), BTreeSet::from([7]));
        assert_eq!(retired_tables(&s), 0);
        let first_seen: Vec<String> = blocking(
            test_sql!(
                "SELECT substr(created_at, 1, 10) FROM datalib_nodes \
                  WHERE uuid IN (SELECT uuid FROM problem_nodes)"
            )
            .query_scalar()
            .fetch_all(&s.pool),
        )
        .unwrap();
        assert_eq!(first_seen, ["2025-05-05", "2025-05-05"]);
        s.close();
        let rd = IndexedMarkdownStore::open_for_reading(td.path(), None)
            .unwrap()
            .expect("in this build's shape");
        assert_eq!(rd.problem_nodes(None).unwrap().len(), 2, "and committed");
        rd.close();
    }

    /// The download's problems, filed here under its own step, are not
    /// render's: its count leaves them out, or the Manage screen shows one
    /// warning on both the Download and the Render row.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_downloads_problems_are_not_counted_as_renders() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        s.file_download_problems("src/ingest", &[missed("listing:org:Acme")], |_, _| {
            Vec::new()
        })
        .unwrap();
        assert_eq!(filed(&s).len(), 1);
        assert!(s.own_problem_counts().unwrap().is_empty());

        let unreadable = ProblemRow::new(
            "src",
            Stage::Parse,
            Scope::Entity("users:u1"),
            None,
            Severity::Error,
            Problem::record(Reason::Undeserializable, "{"),
        );
        s.put_entity_problems(&["users"], &[unreadable]).unwrap();
        assert_eq!(
            s.own_problem_counts().unwrap(),
            HashMap::from([(Severity::Error, 1)])
        );
    }

    /// When a problem was first seen and last changed, across a run that
    /// finds it again and one that finds it says something else.
    #[test]
    fn a_problem_found_again_keeps_when_it_was_first_seen() {
        let td = tempfile::tempdir().unwrap();
        let found = |day: &str, why: &str| -> (String, String) {
            let s = store(td.path()).with_now(&format!("2026-01-{day}T00:00:00+00:00"));
            let row = ProblemRow {
                sample: why.to_string(),
                ..problem("p", "md-1")
            };
            s.put_document(&doc_with("md-1", day, vec![row])).unwrap();
            s.commit(day).unwrap();
            let stamps = blocking(
                test_sql!(
                    "SELECT substr(sort_key, 9, 2), substr(modified_at, 9, 2) \
                       FROM datalib_nodes WHERE uuid = (SELECT uuid FROM problem_nodes) \
                        AND substr(sort_key, 1, 10) = substr(created_at, 1, 10)"
                )
                .query_as()
                .fetch_one(&s.pool),
            )
            .unwrap();
            s.close();
            stamps
        };
        let at = |first: &str, changed: &str| (first.to_string(), changed.to_string());
        assert_eq!(found("01", "yesterday"), at("01", "01"));
        assert_eq!(found("02", "yesterday"), at("01", "01"), "the same again");
        assert_eq!(found("03", "tomorrow"), at("01", "03"), "it says more now");
    }

    /// Entity-scoped problems clear by what the parse read: a table it
    /// read whole is replaced by the report, a table it read in part
    /// keeps what it had, and an entity named in the report is always
    /// replaced by name.
    #[tokio::test(flavor = "multi_thread")]
    async fn entity_problems_clear_by_what_the_parse_read() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        let unreadable = |entity: &str| {
            ProblemRow::new(
                "src",
                Stage::Parse,
                Scope::Entity(entity),
                None,
                Severity::Error,
                Problem::record(Reason::Undeserializable, "{"),
            )
        };
        s.put_entity_problems(
            &["users", "messages"],
            &[unreadable("users:u1"), unreadable("messages:m1")],
        )
        .unwrap();
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Error)
                .copied(),
            Some(2)
        );
        // A narrowed run read users whole and no messages: u1 reads
        // cleanly now and goes; m1 was not looked at and stays.
        s.put_entity_problems(&["users"], &[]).unwrap();
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Error)
                .copied(),
            Some(1),
            "the table not read keeps its rows"
        );
        // A partial read that names m1 again replaces it by name and
        // adds m2, without claiming anything about the rest.
        s.put_entity_problems(&[], &[unreadable("messages:m1"), unreadable("messages:m2")])
            .unwrap();
        assert_eq!(
            s.own_problem_counts()
                .unwrap()
                .get(&Severity::Error)
                .copied(),
            Some(2)
        );
        s.put_entity_problems(&["messages"], &[]).unwrap();
        assert!(s.own_problem_counts().unwrap().is_empty());
    }

    /// A render unit that declared a whole table is stale when any row of it
    /// moves, and one that declared a row is not stale for its neighbours.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_whole_table_input_matches_any_row_of_it() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let s = store(root);
        s.put_inputs("page", &[Input::whole_table("readings")])
            .unwrap();
        s.put_inputs("one", &[Input::new("readings", "r-1")])
            .unwrap();

        let stale = s
            .render_units_reading(&[Input::new("readings", "r-2")])
            .unwrap();
        assert_eq!(stale, ["page".to_string()].into_iter().collect());
        let stale = s
            .render_units_reading(&[Input::new("readings", "r-1")])
            .unwrap();
        assert_eq!(
            stale,
            ["page".to_string(), "one".to_string()]
                .into_iter()
                .collect()
        );
        let stale = s
            .render_units_reading(&[Input::new("devices", "d-1")])
            .unwrap();
        assert!(stale.is_empty());
    }

    /// A document read a page at a time, from the start and on by each
    /// page's cursor, is the document whole: every piece once and in order,
    /// and a fold never cut. A page around a piece holds it; back from the last page reads the same
    /// pieces again.
    #[test]
    fn a_document_reads_the_same_a_page_at_a_time() {
        use crate::section::{join, Section};
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let boxed =
            |u: &str| Section::in_box(u, "msg".into(), blocks::markdown(&format!("{u} said\n")));
        let sections = vec![
            Section::says(Some("d1-opening"), blocks::markdown("# Ten Forward\n\n")),
            boxed("a"),
            Section::fold_open("tool-group", "🛠 2 tool steps"),
            boxed("b"),
            boxed("c"),
            Section::fold_close(),
            boxed("d"),
            boxed("e"),
        ];
        st.put_document(&with_pieces(doc("d1", "fp"), sections.clone()))
            .unwrap();

        let page = |ask| st.document_page("d1", ask, 2).unwrap().unwrap();
        let text = |p: &DocumentPage| crate::layout::joined(&p.nodes);
        let mut pages = vec![page(PageAsk::Start)];
        while let Some(after) = pages.last().unwrap().after.clone() {
            pages.push(page(PageAsk::After(OrderKey::parse(&after).unwrap())));
        }
        assert_eq!(
            pages.iter().map(|p| p.nodes.len()).collect::<Vec<_>>(),
            [2, 2, 1],
            "title and a; the fold whole and d; e"
        );
        assert_eq!(pages.iter().map(text).collect::<String>(), join(&sections));

        fn holds(nodes: &[crate::layout::Node], uuid: &str) -> bool {
            nodes.iter().any(|n| match n {
                crate::layout::Node::Piece { uuid: u, .. } => u.as_deref() == Some(uuid),
                crate::layout::Node::Fold { pieces, .. } => holds(pieces, uuid),
            })
        }
        let around = page(PageAsk::At("c".into()));
        assert!(holds(&around.nodes, "c"));
        let back = page(PageAsk::Before(
            OrderKey::parse(pages[1].after.as_deref().unwrap()).unwrap(),
        ));
        assert_eq!(text(&back), text(&pages[1]));
        assert_eq!(st.document_page("nope", PageAsk::Start, 2).unwrap(), None);
        st.close();
    }
}
