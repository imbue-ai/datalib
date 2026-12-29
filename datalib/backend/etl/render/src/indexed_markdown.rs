//! The per-source render output store: one doltlite database holding
//! every row a source's render produced, plus what render could not do.
//!
//! The index reads it by querying `dolt_diff` for what changed since the
//! commit it last read, which is also how a document a source stopped
//! holding gets named and deleted.
//!
//! Every write goes through a SQL transaction that leaves the store in a
//! state a consumer may read: a node whole with its edges and problems,
//! never one deleted and not yet re-inserted. That is what lets a doltlite
//! commit land at any moment between them (a checkpoint, the end of the run)
//! without anyone checking what is in it. How many nodes share one
//! transaction is a throughput choice: each transaction rewrites every page
//! it touched (docs/dev/doltlite.md#what-a-write-costs).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_contact_schema::NormalizedContact;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_schema::contact_records::DDL as CONTACT_RECORDS_DDL;
use datalib_schema::datalib_nodes::{DatalibNode, DDL as DATALIB_NODES_DDL};
use datalib_schema::edges::{DDL as EDGES_DDL, EDGE_KINDS_DDL};
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::render_cursor::{RenderCursorRow, DDL as RENDER_CURSOR_DDL};
use datalib_schema::source_photos::DDL as SOURCE_PHOTOS_DDL;

use crate::blocks;
use crate::card_names::{self, Unnamed};
use crate::grid_index::WriteLock;
use crate::order_key::OrderKey;
use crate::problem::{self, ProblemRows, Severity};
use datalib_etl::bulk::BulkUpsertable;
use datalib_search_index::text::{self, Piece};
use datalib_search_index::Names;
use datalib_search_index::{ChangedNodes, IndexSection};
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
const PROBLEM_NODES_HELD: Sql = sql!(
    "etl.render.store.read_problem_nodes_held",
    "SELECT * FROM problem_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
);
const ROWS_OF_PROBLEMS: Sql = sql!(
    "etl.render.store.read_rows_of_problems",
    "SELECT * FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
     WHERE uuid IN (SELECT value FROM json_each(?))"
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
    "addressed",
    "labels",
    "class",
    "aside",
    "branch",
    "unread",
    "read_with",
    "author_named",
];

/// A kept section as [`IndexedMarkdownStore::kept_sections`] reads it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct KeptSection {
    pub document_uuid: String,
    pub order_key: String,
    pub uuid: Option<String>,
    pub text: String,
    pub text_form: String,
    pub form: Option<String>,
    pub addressed: Option<String>,
    pub labels: Option<String>,
    pub author: Option<String>,
    pub author_handle: Option<String>,
    pub created_at: Option<String>,
}

/// What the name of every table `datalib_etl_organize` keeps here starts
/// with. It makes and drops its own, so they are in no shape of this
/// store's and no build of it retires them.
pub const ORGANIZE_PREFIX: &str = "organize_";

/// The columns of a [`KeptSection`], of the sections `$which` names.
macro_rules! kept_section_of {
    ($from:literal, $which:literal) => {
        concat!(
            "SELECT s.document_uuid, s.order_key, s.uuid, s.text, s.text_form, s.form, \
                    s.addressed, \
                    s.labels, COALESCE(g.author, s.heading) AS author, \
                    g.author_handle, g.created_at \
             FROM ",
            $from,
            " LEFT JOIN datalib_nodes g ON g.uuid = s.uuid ",
            $which
        )
    };
}
macro_rules! kept_section {
    ($which:literal) => {
        kept_section_of!("sections s", $which)
    };
}

impl KeptSection {
    /// The piece as [`IndexedMarkdownStore::kept_sections`] would read it
    /// once stored, but for who wrote it and when.
    pub(crate) fn of(row: datalib_schema::sections::SectionRow) -> Self {
        KeptSection {
            document_uuid: row.document_uuid,
            order_key: row.order_key,
            uuid: row.uuid,
            text: row.text,
            text_form: row.text_form,
            form: row.form,
            addressed: row.addressed,
            labels: row.labels,
            author: None,
            author_handle: None,
            created_at: None,
        }
    }

    pub(crate) fn piece(self) -> Result<datalib_search_index::text::Piece> {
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
        let says =
            blocks::read(&self.text_form, &self.text, self.uuid.as_deref()).with_context(|| {
                format!(
                    "piece {} of document {}",
                    self.order_key, self.document_uuid
                )
            })?;
        let words = blocks::structured_words(&says);
        Ok(datalib_search_index::text::Piece {
            uuid: self.uuid,
            order_key: self.order_key,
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
    pub text_hash_blake3: String,
    pub front: Option<String>,
    pub heading: Option<String>,
    /// The document row's name: its title where its front matter names none.
    pub name: Option<String>,
}

/// The columns of a [`StoredDocument`], for a statement that joins
/// `node_renders r` to the document's row `g`; it keeps only documents.
macro_rules! stored_document {
    ($select:literal, $from:literal, $where:literal) => {
        concat!(
            "SELECT r.uuid AS document_uuid, g.source_id, r.renderer_version, \
                    r.text_hash_blake3, r.front, r.heading, g.name",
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
/// and the provider its document row shows.
#[derive(sqlx::FromRow)]
struct DocumentToIndex {
    #[sqlx(flatten)]
    row: StoredDocument,
    provider: String,
}

/// What the search index files a document under: its render's hash, its
/// front matter, its name, where it sits, the names it is drawn with and
/// the drawing's version, so a change to any of them is a change to the
/// document.
fn index_key(
    names: &Names,
    row: &StoredDocument,
    places: &[text::Place],
) -> datalib_search_index::IndexKey {
    datalib_search_index::IndexKey::drawn_now_of(
        names,
        &row.text_hash_blake3,
        row.front.as_deref(),
        row.name.as_deref(),
        places,
    )
}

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
                .bind(&row.addressed)
                .bind(&row.labels)
                .bind(&row.class)
                .bind(row.aside)
                .bind(&row.branch)
                .bind(row.unread)
                .bind(&row.read_with)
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
    read_with: Option<String>,
    author_named: bool,
}

/// What a document's layout reads of its own row and its place's.
#[derive(sqlx::FromRow)]
struct DocumentRow {
    heading: Option<String>,
    source_url: Option<String>,
    read_through: Option<String>,
    place_read_through: Option<String>,
}

/// A document as it is laid out ([`crate::layout`]): the heading its
/// reader draws, where it has one, and its outline. `None` for a document
/// the store does not hold, or holds no pieces of and draws no heading
/// over.
async fn outline_of(
    pool: &SqlitePool,
    document_uuid: &str,
) -> Result<Option<(Option<crate::layout::Heading>, crate::layout::Outline)>> {
    let own: Option<DocumentRow> = sql!(
        "etl.render.store.read_document_heading",
        "SELECT r.heading, g.source_url, r.read_through, \
                p.read_through AS place_read_through \
           FROM node_renders r \
           JOIN datalib_nodes g INDEXED BY sqlite_autoindex_datalib_nodes_1 ON g.uuid = r.uuid \
           LEFT JOIN node_renders p ON p.uuid = g.parent_uuid \
          WHERE r.uuid = ?"
    )
    .query_as()
    .bind(document_uuid)
    .fetch_optional(pool)
    .await
    .context("read a document's heading")?;
    let mut read = crate::layout::ReadThrough::default();
    let heading = own.and_then(|own| {
        read.document = own.read_through;
        read.place = own.place_read_through;
        Some(crate::layout::Heading {
            text: own.heading?,
            document_uuid: document_uuid.to_string(),
            source_url: own.source_url,
        })
    });
    let placed: Vec<PlacedRow> = sql!(
        "etl.render.store.read_document_placement",
        "SELECT order_key, aside, branch, unread, read_with, author_named FROM sections \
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
                read_with: p.read_with,
                author_named: p.author_named,
                ..Default::default()
            };
            crate::layout::Placed::of(&row, &folds, &read)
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
    let mut sections: Vec<datalib_schema::sections::SectionRow> = Sql::dynamic(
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
    let mut rows: Vec<crate::item::RowFacts> = sql!(
        "etl.render.store.read_item_rows",
        "SELECT uuid, author, author_handle, created_at, item_count FROM datalib_nodes \
         WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(serde_json::to_string(&uuids)?)
    .fetch_all(pool)
    .await
    .context("read the rows of a document's items")?;
    let people = rows
        .iter_mut()
        .map(|r| (&mut r.author, r.author_handle.as_deref()));
    let said = sections
        .iter_mut()
        .map(|s| (s.text_form.as_str(), &mut s.text));
    let unnamed = Unnamed::among(people, said)?;
    let names = card_names::on_cards(pool, unnamed.handles()).await?;
    unnamed.name(&names)?;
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
fn store_ddl() -> Vec<&'static str> {
    store_tables().map(|(_, ddl)| ddl).collect()
}

/// `(table, CREATE TABLE)` for every table this store holds but
/// `_datalib_meta`, in creation order.
pub(crate) fn store_tables() -> impl Iterator<Item = (&'static str, &'static str)> {
    DATALIB_NODES_DDL
        .iter()
        .chain(EDGES_DDL.iter())
        .chain(datalib_schema::node_filings::DDL.iter())
        .chain(datalib_schema::node_renders::DDL.iter())
        .chain(datalib_schema::sections::DDL.iter())
        .chain(datalib_schema::folds::DDL.iter())
        .chain(CONTACT_RECORDS_DDL.iter())
        .chain(SOURCE_PHOTOS_DDL.iter())
        .chain(datalib_schema::track_cells::DDL.iter())
        .chain(datalib_schema::row_images::DDL.iter())
        .chain(datalib_schema::problem_nodes::DDL.iter())
        .chain(RENDER_CURSOR_DDL.iter())
        .chain(std::iter::once(&("edge_kinds", EDGE_KINDS_DDL)))
        .copied()
}

/// Indexes that change no row, so they stay out of [`schema_hash`] and
/// are recorded apart ([`shape`]): adding one must not re-render every
/// source. `open` creates them.
fn lookup_indexes() -> impl Iterator<Item = &'static str> {
    crate::grid_index::DOCUMENT_LOOKUP_INDEXES
        .iter()
        .copied()
        .chain([
            // Writing a document again files its problems again.
            "CREATE INDEX IF NOT EXISTS problem_nodes_by_scope ON problem_nodes (scope_key)",
            // Every render pass asks it once per download problem.
            "CREATE INDEX IF NOT EXISTS nodes_by_upstream_key \
             ON datalib_nodes (upstream_entity_kind, upstream_id)",
            card_names::CARDS_BY_KEY_INDEX,
            // Every seal counts them ([`IndexedMarkdownStore::holdings`]).
            "CREATE INDEX IF NOT EXISTS documents_by_item_count \
             ON datalib_nodes (item_count) WHERE is_document = 1",
            // A node is written with its own piece, and no other's.
            "CREATE INDEX IF NOT EXISTS sections_by_node ON sections (document_uuid, uuid)",
        ])
}

const NODE_BY_UPSTREAM: Sql = sql!(
    "etl.render.store.find_row_by_upstream_key",
    "SELECT uuid FROM datalib_nodes \
     INDEXED BY nodes_by_upstream_key \
     WHERE upstream_entity_kind = ? AND upstream_id = ? LIMIT 1"
);

const NODE_MADE_FOR: Sql = sql!(
    "etl.render.store.find_node_made_for",
    "SELECT uuid FROM organize_nodes \
     INDEXED BY organize_nodes_by_unit \
     WHERE function = ? AND unit = ? LIMIT 1"
);

/// A change to this store's tables that a store can be brought through in
/// place, rather than being rendered again.
struct Rung {
    /// The [`shape`]'s `tables` before the change, which a store below this
    /// rung records.
    from: &'static str,
    climb: datalib_store_meta::Migration,
}

/// The render store's migration ladder (`etl/README.md` §"The migration
/// ladder"). A change that has every source rendered again anyway empties
/// it, and the next rung is version 1 again: a store climbs only from the
/// very tables a rung starts from.
const LADDER: &[Rung] = &[
    Rung {
        from: "f20224027e749116f5d9a1a46ce4a0d8a4aab7ed04732edee39e6484d6ffe754",
        climb: datalib_store_meta::Migration {
            version: 1,
            name: "a node says when it was deleted at its source, and a document where it went",
            apply: |conn| {
                Box::pin(async move {
                    // No source rendered before this had either to say.
                    sql!(
                        "etl.render.store.add_deleted_upstream",
                        "ALTER TABLE datalib_nodes ADD COLUMN deleted_upstream_at_utc TEXT"
                    )
                    .query()
                    .execute(&mut *conn)
                    .await?;
                    for (_, ddl) in datalib_schema::track_cells::DDL {
                        Sql::ddl(sql_id!("etl.render.store.create_track_cells"), ddl)
                            .query()
                            .execute(&mut *conn)
                            .await?;
                    }
                    Ok(())
                })
            },
        },
    },
    Rung {
        from: "841a0de3949ad213c768522e1c7051a5a0021ba5da4577427390289fc0fe4c93",
        climb: datalib_store_meta::Migration {
            version: 2,
            name: "where a track went is said of the track, not of its document",
            apply: |conn| {
                Box::pin(async move {
                    // Only a GPX source has any, and its new version writes
                    // them all again.
                    sql!(
                        "etl.render.store.drop_track_cells",
                        "DROP TABLE track_cells"
                    )
                    .query()
                    .execute(&mut *conn)
                    .await?;
                    for (_, ddl) in datalib_schema::track_cells::DDL {
                        Sql::ddl(sql_id!("etl.render.store.create_track_cells_by_node"), ddl)
                            .query()
                            .execute(&mut *conn)
                            .await?;
                    }
                    Ok(())
                })
            },
        },
    },
];

/// The tables of a render store, and the ladder that leads to them.
struct Tables {
    ddl: Vec<&'static str>,
    ladder: &'static [Rung],
}

impl Tables {
    fn ours() -> Self {
        Self {
            ddl: store_ddl(),
            ladder: LADDER,
        }
    }

    fn shape(&self) -> datalib_store_meta::Shape {
        let indexes: Vec<&str> = lookup_indexes().collect();
        let mut shape = datalib_etl::doltlite_raw::derived_shape(&self.ddl, &indexes);
        shape.versions.schema = self.top();
        shape
    }

    fn top(&self) -> u32 {
        self.ladder.last().map_or(0, |rung| rung.climb.version)
    }

    /// What a store at `version` of the ladder records as its tables.
    fn at(&self, version: u32) -> Option<String> {
        if version == self.top() {
            return Some(self.shape().tables);
        }
        let next = self.ladder.get(version as usize)?;
        Some(next.from.to_string())
    }

    /// The store at `path`, climbed to these tables, or made again empty
    /// where no rung starts from what it holds: every row in it is made from
    /// the raw store, and the next render makes them all. Kept in part, a
    /// row would name a node that is gone.
    async fn open(&self, path: &Path) -> Result<SqlitePool> {
        if path.exists() {
            let meta = datalib_store_meta::guard::read_at(path)
                .await
                .with_context(|| format!("read the shape of {}", path.display()))?;
            datalib_store_meta::refuse_if_newer(path, meta.as_ref())?;
            let climbs = meta.is_some_and(|meta| {
                let have = meta.shape();
                self.at(have.versions.schema) == Some(have.tables)
            });
            if !climbs {
                tracing::info!(
                    file = %path.display(),
                    "the render store was written in another shape; deleting it to render the source again"
                );
                std::fs::remove_file(path).with_context(|| format!("delete {}", path.display()))?;
            }
        }
        let ladder: Vec<_> = self.ladder.iter().map(|rung| rung.climb).collect();
        let indexes: Vec<&str> = lookup_indexes().collect();
        datalib_etl::doltlite_raw::open_derived_laddered(
            path,
            &self.ddl,
            &indexes,
            datalib_etl::doltlite_raw::StoreKind::Render,
            &ladder,
        )
        .await
    }
}

/// What the render step folds into its params, so a change to any
/// render-store table re-renders every source, but one [`LADDER`] brings a
/// store through. Nobody has to remember a bump, and a column added to
/// `datalib_nodes` is not `NULL` on every row rendered before it.
pub fn schema_hash() -> String {
    tables_at(0).expect("a ladder starts at 0")
}

/// This store's whole shape, its lookup indexes included: what its owner
/// records and what [`IndexedMarkdownStore::open_for_reading`] requires.
pub fn shape() -> datalib_store_meta::Shape {
    Tables::ours().shape()
}

/// What a store that climbs to [`shape`] in its owner's open records as its
/// tables, at `version` of the ladder.
pub fn tables_at(version: u32) -> Option<String> {
    Tables::ours().at(version)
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
    /// What it calls whoever a record names by handle alone in what the
    /// search index reads ([`Self::drawn_with`]).
    index_names: Names,
}

/// The uuid of the node `name` names, if the store holds it or `name` says.
async fn node_named(
    conn: &mut sqlx::SqliteConnection,
    name: problem::NodeName,
) -> Result<Option<String>> {
    let (find, of, id) = match name {
        problem::NodeName::Uuid(uuid) => return Ok(Some(uuid)),
        problem::NodeName::Upstream(kind, id) => (NODE_BY_UPSTREAM, kind, id),
        problem::NodeName::MadeFor(function, unit) => (NODE_MADE_FOR, function, unit),
    };
    let found = find.query_scalar().bind(of).bind(id).fetch_optional(conn);
    found.await.context("find the node a raw record belongs to")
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

/// What a problem's rows say of the step that found it, and which of its
/// problems this handle has written.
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
        let pool = blocking(Tables::ours().open(&path))
            .with_context(|| format!("open indexed markdown store {}", path.display()))?;
        let step_id = datalib_store_meta::step_of(&path)
            .with_context(|| format!("{} is in no step's tree", path.display()))?;
        let store = Self {
            write_lock: WriteLock::new(pool.clone()),
            pool,
            path,
            now: datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339_secs(),
            pin: None,
            index_names: Names::default(),
            finder: Some(Finder { step_id, provider }),
        };
        store.hold_more_in_memory()?;
        store.key_documents_of_an_earlier_build()?;
        store.name_edge_kinds()?;
        Ok(store)
    }

    /// Nodes are keyed by random ids, so each batch of them reads and
    /// writes pages all over the file: with doltlite's own 64 MB, most are
    /// read and checked again for every batch.
    fn hold_more_in_memory(&self) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            sql!(
                "etl.render.store.set_cache_size",
                "PRAGMA cache_size = -262144"
            )
            .query()
            .execute(&mut **guard.conn())
            .await
            .context("set how much of the store is held in memory")
        })?;
        Ok(())
    }

    fn name_edge_kinds(&self) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            crate::grid_index::write_edge_kind_names(guard.conn()).await
        })?;
        self.commit("the word for each edge kind")?;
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
    /// handle names one commit: `changes_since`'s diff and
    /// the rows read for it must agree. `None` means the store has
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
            index_names: Names::default(),
            finder: None,
        }))
    }

    /// The commit this reader reads at. `None` on the owner's handle.
    pub fn pin(&self) -> Option<&datalib_etl::pin::Pin> {
        self.pin.as_ref()
    }

    /// Draws its documents for the search index with `names`.
    pub fn drawn_with(self, names: Names) -> Self {
        Self {
            index_names: names,
            ..self
        }
    }

    pub fn index_names(&self) -> &Names {
        &self.index_names
    }

    /// Everyone the source has a card for under a handle, by the name on it.
    pub fn names_on_cards(&self) -> Result<Names> {
        blocking(card_names::all(&self.pool))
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

    /// For `datalib_etl_organize`, whose own tables are written in the
    /// batch that writes the documents.
    pub fn write_lock(&self) -> &WriteLock {
        &self.write_lock
    }

    /// Run `f` as one SQL transaction, or as part of the batch already open.
    ///
    /// What `f` writes is replaced whole or not at all.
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
                "SELECT COUNT(*), COALESCE(SUM(item_count), 0) \
                 FROM datalib_nodes INDEXED BY documents_by_item_count \
                 WHERE is_document = 1"
            )
            .query_as()
            .fetch_one(&mut **guard.conn())
            .await
            .context("count the store's documents and items")?;
            Ok(Holdings { documents, items })
        })
    }

    /// How many bytes of text the nodes `only` names hold between them, or
    /// every node when it is `None`: how much a reader has ahead of it
    /// before it reads one. Each node's size is its piece's.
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
                Some(nodes) => {
                    sql!(
                        "etl.render.store.sum_text_bytes_of_nodes",
                        "SELECT COALESCE(SUM(size_bytes), 0) \
                           FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                          WHERE uuid IN (SELECT value FROM json_each(?))"
                    )
                    .query_scalar()
                    .bind(serde_json::to_string(nodes)?)
                    .fetch_one(&mut **conn)
                    .await
                }
            }
            .context("sum the nodes' text bytes")?;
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

    /// The key the search index files each document under, by its uuid.
    pub fn index_keys(&self) -> Result<BTreeMap<String, datalib_search_index::IndexKey>> {
        let rows = self.document_rows()?;
        let uuids: Vec<String> = rows.iter().map(|r| r.document_uuid.clone()).collect();
        let mut places = self.places_of(&uuids)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let at = places.remove(&row.document_uuid).unwrap_or_default();
                let key = index_key(&self.index_names, &row, &at);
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
                    ", g.provider",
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
            let says = blocks::read(&form, &text, Some(&uuid))?;
            Ok((uuid, blocks::words(&says).text))
        };
        let said: Vec<(String, String)> = rows.into_iter().map(words).collect::<Result<_>>()?;
        let mut handles = BTreeSet::new();
        for (_, text) in &said {
            let mut rest = text.as_str();
            while let Some((at, handle)) = datalib_handle::next_in_text(rest) {
                handles.insert(handle.as_str().to_string());
                rest = &rest[at.end..];
            }
        }
        let names = blocking(card_names::on_cards(&self.pool, &handles))?;
        let named =
            |text: &str| datalib_handle::name_in_text(text, |h| card_names::call(&names, h));
        Ok(said
            .into_iter()
            .map(|(uuid, text)| (uuid, named(&text)))
            .collect())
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
            let key = index_key(&self.index_names, &document.row, &facts.places);
            if passage
                .key
                .as_ref()
                .is_some_and(|cut_from| *cut_from != key)
            {
                continue;
            }
            let sections = self.sections_to(document_uuid, passage)?;
            let mut pieces = self.pieces(sections)?;
            self.name_marks(&mut pieces)?;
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

    /// These documents as the search index takes them: drawn from what the
    /// store keeps of them (`datalib_search_index::text`), all read at the
    /// one commit this reader is at, so a document's key always names the
    /// sections it was drawn from.
    pub fn index_docs(
        &self,
        source_id: &str,
        document_uuids: &[String],
    ) -> Result<Vec<datalib_search_index::IndexDoc>> {
        let mut kept = self.pieces_by_document(self.kept_sections(document_uuids)?)?;
        self.documents_drawn(source_id, document_uuids, |document, facts| {
            let pieces = kept.remove(document).unwrap_or_default();
            let sections = text::draw(&pieces, facts);
            Ok((text::head(&pieces, facts), sections))
        })
    }

    fn pieces(&self, mut kept: Vec<KeptSection>) -> Result<Vec<Piece>> {
        if !self.index_names.is_empty() {
            let (people, said): (Vec<_>, Vec<_>) = kept
                .iter_mut()
                .map(|k| {
                    (
                        (&mut k.author, k.author_handle.as_deref()),
                        (k.text_form.as_str(), &mut k.text),
                    )
                })
                .unzip();
            Unnamed::among(people, said)?.name(&self.index_names)?;
        }
        kept.into_iter().map(KeptSection::piece).collect()
    }

    fn pieces_by_document(&self, kept: Vec<KeptSection>) -> Result<HashMap<String, Vec<Piece>>> {
        let documents: Vec<String> = kept.iter().map(|k| k.document_uuid.clone()).collect();
        let mut out: HashMap<String, Vec<Piece>> = HashMap::new();
        let pieces = self.pieces(kept)?;
        for (document, piece) in documents.into_iter().zip(pieces) {
            out.entry(document).or_default().push(piece);
        }
        Ok(out)
    }

    /// Each mark that reads as someone's handle reading as their name.
    fn name_marks(&self, pieces: &mut [Piece]) -> Result<()> {
        let mut someone: Vec<(&mut String, datalib_handle::Handle)> = pieces
            .iter_mut()
            .flat_map(|p| &mut p.marks)
            .filter_map(|m| {
                let handle = datalib_handle::Handle::parse(&m.reads)?;
                Some((&mut m.reads, handle))
            })
            .collect();
        let handles = someone.iter().map(|(_, h)| h.as_str().to_string());
        let names = blocking(card_names::on_cards(&self.pool, &handles.collect()))?;
        for (reads, handle) in &mut someone {
            **reads = card_names::call(&names, handle);
        }
        Ok(())
    }

    /// [`Self::index_docs`] with no section: what a document's own rows
    /// say, and what tells whether every row it has must be filed again
    /// (`IndexDoc::frame`).
    pub fn index_frames(
        &self,
        source_id: &str,
        document_uuids: &[String],
    ) -> Result<Vec<datalib_search_index::IndexDoc>> {
        self.documents_drawn(source_id, document_uuids, |document, facts| {
            Ok((text::head(&self.opening(document)?, facts), Vec::new()))
        })
    }

    /// Adds to each of `changed`, a document of [`Self::index_frames`], the
    /// sections of the pieces it names that the store holds.
    pub fn draw_changed(&self, changed: &mut [datalib_search_index::ChangedNodes]) -> Result<()> {
        let wanted: Vec<(&str, &str)> = changed
            .iter()
            .flat_map(|c| {
                let document = c.doc.document_uuid.as_str();
                c.uuids.iter().map(move |uuid| (document, uuid.as_str()))
            })
            .collect();
        let rows: Vec<KeptSection> = blocking(async {
            sql!(
                "etl.render.store.read_named_sections",
                kept_section_of!(
                    "json_each(?) j CROSS JOIN sections s INDEXED BY sections_by_node \
                       ON s.document_uuid = j.value ->> 0 AND s.uuid = j.value ->> 1",
                    ""
                )
            )
            .query_as()
            .bind(serde_json::to_string(&wanted)?)
            .fetch_all(&self.pool)
            .await
            .context("read the pieces that changed")
        })?;
        let mut kept = self.pieces_by_document(rows)?;
        for ChangedNodes { doc, .. } in changed {
            let pieces = kept.remove(&doc.document_uuid).unwrap_or_default();
            doc.sections = text::draw_some(&pieces, doc.head.as_ref());
        }
        Ok(())
    }

    fn documents_drawn(
        &self,
        source_id: &str,
        document_uuids: &[String],
        mut draw: impl FnMut(&str, &text::Facts) -> Result<(Option<text::Head>, Vec<IndexSection>)>,
    ) -> Result<Vec<datalib_search_index::IndexDoc>> {
        let mut places = self.places_of(document_uuids)?;
        let mut docs = Vec::with_capacity(document_uuids.len());
        for DocumentToIndex { row, provider } in self.documents_to_index(document_uuids)? {
            let mut facts = index_facts(&row, &provider);
            facts.places = places.remove(&row.document_uuid).unwrap_or_default();
            let key = index_key(&self.index_names, &row, &facts.places);
            let (head, sections) = draw(&row.document_uuid, &facts)?;
            let title = text::title(row.name, &facts);
            docs.push(datalib_search_index::IndexDoc {
                source_id: source_id.to_string(),
                document_uuid: row.document_uuid,
                key,
                context: text::context(&title, &facts),
                title,
                head,
                sections,
            });
        }
        Ok(docs)
    }

    /// A document's pieces from its first through the first with words, or
    /// a few past it.
    fn opening(&self, document_uuid: &str) -> Result<Vec<Piece>> {
        let mut limit = 4;
        loop {
            let rows: Vec<KeptSection> = blocking(async {
                sql!(
                    "etl.render.store.read_opening_sections",
                    kept_section!("WHERE s.document_uuid = ? ORDER BY s.order_key LIMIT ?")
                )
                .query_as()
                .bind(document_uuid)
                .bind(limit)
                .fetch_all(&self.pool)
                .await
                .context("read how a document opens")
            })?;
            let read = rows.len();
            let pieces = self.pieces(rows)?;
            if read < limit as usize || pieces.iter().any(text::has_words) {
                return Ok(pieces);
            }
            limit *= 4;
        }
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

    /// Make the problems this step found in each of `scopes` exactly those
    /// of `rows` that name it.
    pub fn put_problems_in(&self, scopes: &[&str], rows: &[ProblemRow]) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let before = self.problems_of(conn, scopes.iter().copied()).await?;
            self.put_problems(conn, before, rows).await
        })
    }

    /// Drop the problems this step filed that are in none of `scopes`.
    pub fn keep_problems_in_only(&self, scopes: &BTreeSet<String>) -> Result<()> {
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let gone: Vec<(String, String)> = sql!(
                "etl.render.store.list_problems_of_step",
                "SELECT uuid, scope_key FROM problem_nodes WHERE step_id = ?"
            )
            .query_as()
            .bind(&self.finder()?.step_id)
            .fetch_all(&mut **conn)
            .await
            .context("list the problems this step filed")?;
            let gone = gone
                .into_iter()
                .filter(|(_, scope)| !scopes.contains(scope))
                .map(|(uuid, _)| uuid)
                .collect();
            self.make_problems_be(conn, gone, &HashMap::new(), &[])
                .await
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

    /// Publish what is written so far: a checkpoint, or the end of a run.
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
        blocking(async {
            let mut guard = self.write_lock.acquire().await?;
            let conn = guard.conn();
            let mut uuids: Vec<Vec<String>> = Vec::with_capacity(named.len());
            for names in named {
                let mut found = Vec::new();
                for name in names {
                    found.extend(node_named(conn, name).await?);
                }
                uuids.push(found);
            }
            let asked: BTreeSet<&str> = uuids.iter().flatten().map(String::as_str).collect();
            let held = held_nodes(conn, &asked).await?;
            let mut wanted = Vec::with_capacity(found.len());
            for (row, uuids) in found.iter().zip(&uuids) {
                let nodes: Vec<&problem::HeldNode> = uuids
                    .iter()
                    .filter_map(|uuid| held.get(uuid.as_str()))
                    .collect();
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

#[path = "indexed_markdown_changes.rs"]
mod changes;
#[path = "indexed_markdown_parts.rs"]
mod parts;
#[path = "indexed_markdown_sums.rs"]
mod sums;
pub use changes::{Changed, Changes, NodeChange};
pub use parts::NODES_AT_ONCE;
pub use sums::DocumentSum;

#[cfg(test)]
#[path = "indexed_markdown_cost_tests.rs"]
mod cost_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid_index::RenderedDocument;
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::problems::{Problem, Reason, Scope, Severity, Stage};
    use datalib_schema::providers::Provider;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    fn store(dir: &Path) -> IndexedMarkdownStore {
        IndexedMarkdownStore::open(dir, Provider::Test).expect("open store")
    }

    /// Every lookup a document's problems make goes through an index:
    /// without them a full render is quadratic in the store's size.
    #[test]
    fn a_documents_problems_are_found_by_index() {
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let mut statements = vec![
            PROBLEM_NODES_HELD,
            NODES_PROBLEMS_NAME,
            ROWS_OF_PROBLEMS,
            crate::grid_index::PROBLEM_NODES_OF_SCOPES,
        ];
        statements.extend_from_slice(crate::grid_index::DELETE_PROBLEM_NODES);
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
            format!("EXPLAIN QUERY PLAN {NODE_BY_UPSTREAM}"),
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

    /// Seconds to replace `replaced` of a store's documents in one
    /// transaction.
    fn seconds_to_replace(st: &IndexedMarkdownStore, replaced: usize) -> f64 {
        let started = std::time::Instant::now();
        st.transaction(|| {
            (0..replaced).try_for_each(|i| st.put_document(&doc(&format!("m{i}"), "fp")))
        })
        .unwrap();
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

    fn doc_with(document_uuid: &str, _label: &str, problems: Vec<ProblemRow>) -> RenderedDocument {
        RenderedDocument {
            document_uuid: document_uuid.to_string(),
            source_id: "src".into(),
            rows: vec![row(document_uuid, document_uuid)],
            sections: Vec::new(),
            front: Default::default(),
            heading: None,
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            track: Vec::new(),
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
        let docs = rd.documents().unwrap();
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
        let docs = rd.documents().unwrap();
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
        assert_eq!(kept(&st), vec![a_now, b.clone()]);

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
            let parts = docs.iter().cloned().flat_map(|d| d.into_parts().unwrap());
            let mut page: Vec<_> = parts.map(|p| p.checked().unwrap()).collect();
            let problems: Vec<_> = page.iter_mut().flat_map(|p| p.take_problems()).collect();
            // Before the store opens: only a connection opened while it
            // records is recorded.
            let recording = datalib_sql_work::record_under(td.path());
            let st = store(td.path());
            recording.take();
            st.transaction(|| {
                if by_page {
                    st.put_parts(1, &page, &[])?;
                    st.put_problems_in(&[], &problems)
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
                    Some(id),
                    blocks::markdown("Tea, Earl Grey, hot.\n"),
                )],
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

    /// Commits `meta` over what the store at `root` records of itself.
    fn record(root: &Path, meta: &[(&str, &str)]) {
        let s = store(root);
        blocking(async {
            for (key, value) in meta {
                let set = test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = ?");
                let set = set.query().bind(*value).bind(*key);
                assert_eq!(set.execute(&s.pool).await.unwrap().rows_affected(), 1);
            }
        });
        s.commit("another build").unwrap();
        s.close();
    }

    /// Part of an earlier build's store must not stay: its pieces would be
    /// drawn in documents whose nodes were made again. A rung of a ladder
    /// since emptied is another shape too.
    #[test]
    fn a_store_in_another_shape_is_made_again_empty() {
        for written in [("schema_hash", "older"), ("schema_version", "12")] {
            let td = tempfile::tempdir().unwrap();
            let s = store(td.path());
            s.put_document(&doc("md-1", "")).unwrap();
            s.commit("rendered").unwrap();
            s.close();
            store(td.path()).close();
            let held = |root: &Path| {
                let rd = IndexedMarkdownStore::open_for_reading(root, None);
                let rd = rd.unwrap().expect("in this build's shape");
                let held = rd.documents().unwrap().len();
                rd.close();
                held
            };
            assert_eq!(held(td.path()), 1, "an open of our own shape keeps it");

            record(td.path(), &[written]);
            store(td.path()).close();
            assert_eq!(held(td.path()), 0, "{written:?}");
        }
    }

    /// The tables as a later build might have them, one rung up from ours.
    fn one_rung_up() -> Tables {
        const RUNGS: u32 = LADDER.len() as u32;
        let same = |rung: &Rung| Rung {
            from: rung.from,
            climb: datalib_store_meta::Migration {
                version: rung.climb.version,
                name: rung.climb.name,
                apply: rung.climb.apply,
            },
        };
        let ours = store_ddl();
        let folds = datalib_schema::folds::DDL[0].1;
        let renamed: &'static str = folds.replace("summary TEXT", "gist TEXT").leak();
        assert_ne!(renamed, folds);
        let ddl = ours.into_iter();
        Tables {
            ddl: ddl.map(|t| if t == folds { renamed } else { t }).collect(),
            ladder: LADDER
                .iter()
                .map(same)
                .chain([Rung {
                    from: shape().tables.leak(),
                    climb: datalib_store_meta::Migration {
                        version: RUNGS + 1,
                        name: "a fold's summary is its gist",
                        apply: |conn| {
                            Box::pin(async move {
                                test_sql!("ALTER TABLE folds RENAME COLUMN summary TO gist")
                                    .query()
                                    .execute(conn)
                                    .await?;
                                Ok(())
                            })
                        },
                    },
                }])
                .collect::<Vec<_>>()
                .leak(),
        }
    }

    /// A store an earlier build made climbs [`LADDER`] with what it holds.
    #[test]
    fn a_store_from_before_the_ladder_climbs_it_and_keeps_its_rows() {
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        s.put_document(&doc("md-1", "")).unwrap();
        s.commit("rendered").unwrap();
        blocking(async {
            for undo in [
                test_sql!("ALTER TABLE datalib_nodes DROP COLUMN deleted_upstream_at_utc"),
                test_sql!("DROP TABLE track_cells"),
                test_sql!("UPDATE _datalib_meta SET value = '0' WHERE key = 'schema_version'"),
            ] {
                undo.query().execute(&s.pool).await.unwrap();
            }
            let was = test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = 'schema_hash'");
            let was = was.query().bind(LADDER[0].from).execute(&s.pool);
            was.await.unwrap();
        });
        s.commit("an earlier build's").unwrap();
        s.close();
        let climbed = store(td.path());
        assert_eq!(climbed.documents().unwrap().len(), 1);
        let empty: i64 = blocking(async {
            let cells = test_sql!("SELECT count(*) FROM track_cells").query_scalar();
            cells.fetch_one(&climbed.pool).await.unwrap()
        });
        assert_eq!(empty, 0);
        climbed.close();
    }

    /// A small change to a table must not cost rendering every source again:
    /// the store climbs with what it holds, and the step's params, which
    /// have it render again when they change, stay as they were.
    #[test]
    fn a_store_a_rung_starts_from_climbs_and_keeps_its_rows() {
        let next = one_rung_up();
        assert_eq!(next.at(LADDER.len() as u32), Some(shape().tables));
        for (written, kept) in [(None, 1), (Some(("schema_hash", "older")), 0)] {
            let td = tempfile::tempdir().unwrap();
            let s = store(td.path());
            s.put_document(&doc("md-1", "")).unwrap();
            let fold = test_sql!(
                "INSERT INTO folds (document_uuid, order_key, summary) VALUES ('md-1', 'a', 'Engage')"
            );
            blocking(fold.query().execute(&s.pool)).unwrap();
            s.commit("rendered").unwrap();
            s.close();
            if let Some(written) = written {
                record(td.path(), &[written]);
            }
            let path = path_for(td.path());
            blocking(async {
                let pool = next.open(&path).await.unwrap();
                let gists: Vec<String> = test_sql!("SELECT gist FROM folds")
                    .query_scalar()
                    .fetch_all(&pool)
                    .await
                    .unwrap();
                assert_eq!(gists, vec!["Engage"; kept], "{written:?}");
                let documents: Vec<String> =
                    test_sql!("SELECT uuid FROM datalib_nodes WHERE is_document = 1")
                        .query_scalar()
                        .fetch_all(&pool)
                        .await
                        .unwrap();
                assert_eq!(documents, vec!["md-1"; kept], "{written:?}");
                let meta = datalib_store_meta::read(&pool).await.unwrap().unwrap();
                assert_eq!(meta.shape(), next.shape());
                pool.close().await;
            });
        }
    }

    /// Changing a table renders every source of every library again, unless
    /// a rung leads there from the tables spelled here.
    #[test]
    fn a_change_to_the_tables_is_a_rung_or_a_decision_to_render_again() {
        assert_eq!(
            shape().tables,
            "185d2ad5666aadd1a7a08c8ea14f30d30cac487e7d891299028358549220b535",
            "the render store's tables changed. Add a rung to `LADDER` whose `from` is the \
             hash this test had, or, if every source must be rendered again, empty `LADDER`. \
             Then put the new hash here."
        );
    }

    #[test]
    fn a_store_a_newer_build_wrote_is_refused_and_not_deleted() {
        let td = tempfile::tempdir().unwrap();
        record(
            td.path(),
            &[("schema_hash", "newer"), ("datalib_version", "9999.0.0")],
        );
        let before = std::fs::read(path_for(td.path())).unwrap();
        let refused = IndexedMarkdownStore::open(td.path(), Provider::Slack);
        assert!(refused.is_err());
        assert!(std::fs::read(path_for(td.path())).unwrap() == before);
    }

    #[test]
    fn a_store_has_the_word_for_each_edge_kind() {
        let d = tempfile::tempdir().unwrap();
        let s = store(d.path());
        let kinds: Vec<String> = blocking(
            test_sql!("SELECT name FROM edge_kinds ORDER BY kind")
                .query_scalar()
                .fetch_all(&s.pool),
        )
        .unwrap();
        assert_eq!(kinds, ["link", "reply_to"]);
        let head = s.content_version().unwrap();
        s.name_edge_kinds().unwrap();
        assert_eq!(s.content_version().unwrap(), head, "written again as it is");
        s.close();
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
                    key: Some(drawn.key.clone()),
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
                    key: Some(datalib_search_index::IndexKey::drawn_now("another")),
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

        let whole = rd.documents().unwrap();
        assert_eq!(shape(whole), vec![expect("a"), expect("b"), expect("c")]);

        let some = rd.nodes_among(&["c-m", "gone"].map(String::from)).unwrap();
        let some: Vec<&str> = some.iter().map(|n| n.uuid()).collect();
        assert_eq!(some, ["c-m"], "an id with no node is absent");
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
            format!("{err:#}").contains("d-two-extra: a node marked is_document is in itself"),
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
        s.put_problems_in(&["md-1"], &twice()).unwrap();
        is_one();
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
        s.put_problems_in(&["md-1"], &[failed("md-1")]).unwrap();
        s.commit("it would not render").unwrap();
        assert_eq!(filed(&s), [at(None, &data, "error", "render_failed")]);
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
        assert_eq!(s.nodes_after("").unwrap().len(), 0);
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
        let names = |_: &str, id: &str| vec![problem::NodeName::Uuid(id.to_string())];
        let file = |found: &[ProblemRow]| {
            s.file_download_problems("src/ingest", found, names)
                .unwrap();
            s.commit("filed").unwrap()
        };
        let parents = || -> Vec<String> { filed(&s).into_iter().map(|f| f.1).collect() };
        let doc = |body| RenderedDocument {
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
        s.put_problems_in(&["md-2"], &[failed("md-2")]).unwrap();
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
        let docs = rd.documents().unwrap();
        assert_eq!(docs.len(), 1);
        assert!(docs[0].rows.iter().any(|r| r.uuid == of("warning")));
        let alone = rd.nodes_among(&[of("error")]).unwrap();
        assert_eq!(alone.len(), 1);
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
        s.put_problems_in(&["users:u1"], &[unreadable]).unwrap();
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

    /// A document read a page at a time, from the start and on by each
    /// page's cursor, is the document whole: every piece once and in order,
    /// and a fold never cut. A page around a piece holds it; back from the last page reads the same
    /// pieces again.
    #[test]
    fn a_document_reads_the_same_a_page_at_a_time() {
        use crate::section::{fold, join, Section};
        let td = tempfile::tempdir().unwrap();
        let st = store(td.path());
        let boxed =
            |u: &str| Section::in_box(u, "msg".into(), blocks::markdown(&format!("{u} said\n")));
        let mut sections = vec![
            Section::says(Some("d1-opening"), blocks::markdown("# Ten Forward\n\n")),
            boxed("a"),
            boxed("b"),
            boxed("c"),
            boxed("d"),
            boxed("e"),
        ];
        fold("tool-group", "🛠 2 tool steps", &mut sections[2..4]);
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
