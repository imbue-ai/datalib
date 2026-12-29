//! The keyword index: tables in the grid index's file (plain SQLite, WAL)
//! that the `unified_grid_and_search_index` step writes each searched
//! source's documents into, and search reads beside `datalib_nodes`. They
//! hold each document, its title and its pieces, and the keyword postings
//! of each, and never the text. Where each chunk falls, and its vector,
//! are in the inference cache's file, which each source's `embed` writes
//! (`chunked.rs`, `cache.rs`). Every table's name starts with
//! [`crate::TABLE_PREFIX`]; the grid index's own tables are not ours.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::sqlite::SqlitePool;
use sqlx::SqliteConnection;

use crate::{without_symbols, ChangedNodes, IndexDoc, IndexKey};
use datalib_sql::{sql, sql_id};
use sqlx::Row;

/// The keyword index's tables: a part of the grid index's file
/// (`grid_index::Part::Keywords`), whose writer makes them, and empties
/// them alone when they move; [`Index::open`] makes any that are missing.
pub const DDL: [&str; 8] = [
    // `frame`: the hash of what all its rows share ([`IndexDoc::frame`]).
    // `conversation`: one of its pieces is a message, each its own
    // utterance, so a word search needs one to hold every word; otherwise
    // it is a page, whose pieces are parts of one thing and may hold the
    // words between them.
    "CREATE TABLE IF NOT EXISTS search_documents (
        doc_id INTEGER PRIMARY KEY,
        source_id TEXT NOT NULL,
        document_uuid TEXT NOT NULL UNIQUE,
        text_hash_blake3 TEXT NOT NULL,
        text_version INTEGER NOT NULL,
        frame TEXT NOT NULL,
        conversation INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS search_documents_by_source ON search_documents (source_id)",
    // One row for each of a document's pieces, in the order of
    // `order_key`, and one for its title, whose `order_key` is NULL.
    // `uuid`: the node a hit on it lands on; the document's own for its
    // title and for text that is no message's. `embedded`: the inference
    // cache held a vector for every chunk of the document when this row
    // was last looked at; a piece that changes is a new row, not embedded.
    "CREATE TABLE IF NOT EXISTS search_nodes (
        node_id INTEGER PRIMARY KEY,
        doc_id INTEGER NOT NULL,
        uuid TEXT NOT NULL,
        order_key TEXT NULL,
        message INTEGER NOT NULL,
        embedded INTEGER NOT NULL DEFAULT 0,
        UNIQUE (doc_id, uuid, order_key)
    )",
    "CREATE INDEX IF NOT EXISTS search_nodes_not_embedded ON search_nodes (doc_id, uuid) \
     WHERE embedded = 0 AND order_key IS NOT NULL",
    // Documents whose rows were written since the tree's counts last took
    // them in (`grid_index::count_searched`), noted in the same transaction.
    "CREATE TABLE IF NOT EXISTS search_uncounted (document_uuid TEXT PRIMARY KEY) WITHOUT ROWID",
    // One row per row of `search_nodes`, rowid = node_id. Contentless: the
    // postings and no copy of the text (fts_facts_test). Each word as
    // written, case and accents folded, so a quoted phrase is exact:
    // another form of a word is meaning's to find, not a stemmer's.
    // `context` is on every row: the document's title and the names above
    // it.
    "CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
        title, body, context,
        content='', contentless_delete=1, tokenize='unicode61 remove_diacritics 2'
    )",
    // Raised by every write, so a reader holding what it read can tell
    // whether the index moved without stat-ing a file the grid also writes.
    "CREATE TABLE IF NOT EXISTS search_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        generation INTEGER NOT NULL
    )",
    // The render commit, its tree and the text version a source's keyword
    // pass last finished at, so a pass whose source has not moved reads
    // nothing, and one whose source has reads what the diff since names.
    "CREATE TABLE IF NOT EXISTS search_sources (
        source_id TEXT PRIMARY KEY,
        read_at TEXT NOT NULL,
        read_tree TEXT,
        text_version INTEGER NOT NULL
    )",
];

/// Where a source's keyword pass read: the render store's commit, its
/// tree, which names the commit again after a compaction folds the history,
/// and the text version it drew every document with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadAt {
    pub commit: String,
    pub tree: Option<String>,
    pub text_version: u32,
}

/// How long a write waits for the file. The grid index's step holds it
/// for one source's load at a time: seconds when a sync changes a few
/// thousand documents, many minutes when it loads a large source whole.
const WAIT_FOR_THE_GRID: Duration = Duration::from_secs(60 * 60);

/// About how much drawn text one transaction of [`Index::put`] indexes.
/// Its FTS rows take a few hundred milliseconds a megabyte; a whole batch
/// of large documents in one held another writer of the file for over
/// half a minute.
pub const PUT_BYTES: usize = 1 << 20;

/// Documents removed in one transaction, so a large removal never holds
/// the file the grid index's step is waiting on.
const REMOVE_BATCH: usize = 500;

/// Documents marked embedded, or not, in one transaction.
const MARK_BATCH: usize = 500;

pub struct Index {
    pub(crate) pool: SqlitePool,
}

impl Index {
    /// Opens the index in the grid index's file at `path`.
    pub async fn open(path: &Path) -> Result<Index> {
        let ddl: Vec<&str> = DDL.into_iter().chain([crate::NAMES_DDL]).collect();
        let pool = crate::file::open(path, &ddl, WAIT_FOR_THE_GRID)
            .await
            .with_context(|| format!("open the search index in {}", path.display()))?;
        // A random start: a reader compares the generation with the one it
        // read last, and tables emptied and made again must not count up
        // to that number with other documents in them.
        let started = sql!(
            "search_index.store.insert_initial_generation",
            "INSERT INTO search_state (id, generation) VALUES (1, abs(random() / 2)) \
             ON CONFLICT (id) DO NOTHING"
        )
        .query()
        .execute(&pool)
        .await;
        if let Err(e) = started {
            pool.close().await;
            return Err(e).context("start the search index's generation");
        }
        Ok(Index { pool })
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    /// `document_uuid → key` for every document of `source_id`.
    pub async fn indexed(&self, source_id: &str) -> Result<BTreeMap<String, IndexKey>> {
        let rows: Vec<(String, String, u32)> = sql!(
            "search_index.store.list_documents_of_source",
            "SELECT document_uuid, text_hash_blake3, text_version \
             FROM search_documents INDEXED BY search_documents_by_source WHERE source_id = ?"
        )
        .query_as()
        .bind(source_id)
        .fetch_all(&self.pool)
        .await
        .context("read the indexed documents")?;
        Ok(rows
            .into_iter()
            .map(|(uuid, text_hash_blake3, text_version)| {
                (
                    uuid,
                    IndexKey {
                        text_hash_blake3,
                        text_version,
                    },
                )
            })
            .collect())
    }

    /// What the index holds of these documents for `source_id`: the key
    /// and the [`IndexDoc::frame`] each was last filed with.
    pub async fn indexed_in(
        &self,
        source_id: &str,
        document_uuids: &[String],
    ) -> Result<BTreeMap<String, (IndexKey, String)>> {
        let mut out = BTreeMap::new();
        for batch in document_uuids.chunks(500) {
            let rows: Vec<(String, String, u32, String)> = sql!(
                "search_index.store.list_documents_in_set",
                "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, d.frame \
                   FROM json_each(?1) j \
                   JOIN search_documents d INDEXED BY sqlite_autoindex_search_documents_1 \
                     ON d.document_uuid = j.value WHERE d.source_id = ?2"
            )
            .query_as()
            .bind(serde_json::to_string(batch)?)
            .bind(source_id)
            .fetch_all(&self.pool)
            .await
            .context("read the indexed documents")?;
            for (uuid, text_hash_blake3, text_version, frame) in rows {
                let key = IndexKey {
                    text_hash_blake3,
                    text_version,
                };
                out.insert(uuid, (key, frame));
            }
        }
        Ok(out)
    }

    /// Indexes `docs` whole. A document already held with the same key is
    /// left alone.
    pub async fn put(&self, docs: &[IndexDoc]) -> Result<()> {
        self.file(docs.iter().map(Filing::whole).collect()).await
    }

    /// Files again only the pieces that changed of documents the index
    /// holds, whose frame did not change: a message in a long chat costs
    /// what it costs in a short one.
    pub async fn put_nodes(&self, changed: &[ChangedNodes]) -> Result<()> {
        self.file(changed.iter().map(Filing::of).collect()).await
    }

    /// Commits after about [`PUT_BYTES`] of text, so the file's other
    /// writers wait seconds, not the whole batch, and a document whole: its
    /// key is never there before its rows.
    async fn file(&self, filings: Vec<Filing<'_>>) -> Result<()> {
        let mut rest = filings.as_slice();
        while !rest.is_empty() {
            let mut bytes = 0;
            let take = rest
                .iter()
                .take_while(|f| {
                    let first = bytes == 0;
                    bytes += f.doc.sections.iter().map(|s| s.text.len()).sum::<usize>();
                    first || bytes <= PUT_BYTES
                })
                .count();
            let (now, later) = rest.split_at(take);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            if put_batch(&mut tx, now)
                .await
                .context("index a batch of documents")?
            {
                moved(&mut tx).await?;
            }
            tx.commit().await.context("commit the indexed documents")?;
            rest = later;
        }
        Ok(())
    }

    pub async fn remove(&self, document_uuids: &[String]) -> Result<()> {
        for batch in document_uuids.chunks(REMOVE_BATCH) {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let ids: Vec<i64> = sql!(
                "search_index.store.find_doc_ids_to_remove",
                "SELECT doc_id FROM search_documents \
                  WHERE document_uuid IN (SELECT value FROM json_each(?))"
            )
            .query_scalar()
            .bind(serde_json::to_string(batch)?)
            .fetch_all(&mut *tx)
            .await?;
            let nodes = nodes_of(&mut tx, &ids).await?;
            clear_nodes(&mut tx, &nodes).await?;
            uncounted(&mut tx, batch).await?;
            sql!(
                "search_index.store.delete_documents_by_id",
                "DELETE FROM search_documents WHERE doc_id IN (SELECT value FROM json_each(?))"
            )
            .query()
            .bind(serde_json::to_string(&ids)?)
            .execute(&mut *tx)
            .await?;
            moved(&mut tx).await?;
            tx.commit().await.context("commit the removed documents")?;
        }
        Ok(())
    }

    /// Removes every document whose source is not one of `sources`, and
    /// what its keyword pass last read: a source taken out of the config or
    /// out of search. Returns how many documents went.
    pub async fn keep_sources(&self, sources: &[String]) -> Result<usize> {
        let gone: Vec<String> = sql!(
            "search_index.store.list_documents_of_dropped_sources",
            "SELECT document_uuid FROM search_documents \
              WHERE source_id NOT IN (SELECT value FROM json_each(?))"
        )
        .query_scalar()
        .bind(serde_json::to_string(sources)?)
        .fetch_all(&self.pool)
        .await?;
        if !gone.is_empty() {
            self.remove(&gone).await?;
        }
        sql!(
            "search_index.store.delete_passes_of_dropped_sources",
            "DELETE FROM search_sources WHERE source_id NOT IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(sources)?)
        .execute(&self.pool)
        .await
        .context("delete the search_sources rows of sources no longer searched")?;
        sql!(
            "search_index.store.delete_names_of_dropped_sources",
            "DELETE FROM indexed_names WHERE source_id NOT IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(sources)?)
        .execute(&self.pool)
        .await
        .context("delete the names of sources no longer searched")?;
        Ok(gone.len())
    }

    /// Whether the index holds documents and this build's drawing is in
    /// none of them, so every source's next keyword pass owes every one.
    pub async fn every_document_drawn_otherwise(&self) -> Result<bool> {
        sql!(
            "search_index.store.find_no_document_of_this_version",
            "SELECT EXISTS (SELECT 1 FROM search_documents) \
                AND NOT EXISTS (SELECT 1 FROM search_documents WHERE text_version = ?)"
        )
        .query_scalar()
        .bind(crate::text::INDEX_TEXT_VERSION)
        .fetch_one(&self.pool)
        .await
        .context("look for a document drawn by this version")
    }

    /// Removes every document, and what every source's keyword pass last
    /// read, in one transaction. The passes' rows go too because an embed
    /// takes a source that has one as whole, and deletes the chunks of the
    /// documents the index lacks ([`crate::Reader::pass_finished`]).
    pub async fn empty(&self) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for sql in [
            sql!(
                "search_index.empty.note_every_document_uncounted",
                "INSERT OR IGNORE INTO search_uncounted SELECT document_uuid FROM search_documents"
            ),
            sql!(
                "search_index.empty.delete_search_fts",
                "INSERT INTO search_fts (search_fts) VALUES ('delete-all')"
            ),
            sql!(
                "search_index.empty.delete_search_nodes",
                "DELETE FROM search_nodes"
            ),
            sql!(
                "search_index.empty.delete_search_documents",
                "DELETE FROM search_documents"
            ),
            sql!(
                "search_index.empty.delete_search_sources",
                "DELETE FROM search_sources"
            ),
        ] {
            sql.query().execute(&mut *tx).await?;
        }
        moved(&mut tx).await?;
        tx.commit().await.context("commit the emptied index")
    }

    /// What `source_id`'s last finished keyword pass read, as
    /// [`Index::set_read_at`] wrote it; `None` before its first.
    pub async fn read_at(&self, source_id: &str) -> Result<Option<ReadAt>> {
        let row: Option<(String, Option<String>, u32)> = sql!(
            "search_index.store.read_pass_position",
            "SELECT read_at, read_tree, text_version FROM search_sources WHERE source_id = ?"
        )
        .query_as()
        .bind(source_id)
        .fetch_optional(&self.pool)
        .await
        .context("read where the source's keyword pass last read")?;
        Ok(row.map(|(commit, tree, text_version)| ReadAt {
            commit,
            tree,
            text_version,
        }))
    }

    /// Records that `source_id`'s documents are in line with what it read
    /// at `read_at`; `None` forgets it, so the next pass reads it whole.
    pub async fn set_read_at(&self, source_id: &str, read_at: Option<&ReadAt>) -> Result<()> {
        let done = match read_at {
            Some(at) => {
                sql!(
                    "search_index.store.upsert_pass_position",
                    "INSERT INTO search_sources (source_id, read_at, read_tree, text_version) \
                     VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (source_id) DO UPDATE \
                   SET read_at = excluded.read_at, read_tree = excluded.read_tree, \
                       text_version = excluded.text_version"
                )
                .query()
                .bind(source_id)
                .bind(&at.commit)
                .bind(&at.tree)
                .bind(at.text_version)
                .execute(&self.pool)
                .await
            }
            None => {
                sql!(
                    "search_index.store.delete_pass_position",
                    "DELETE FROM search_sources WHERE source_id = ?"
                )
                .query()
                .bind(source_id)
                .execute(&self.pool)
                .await
            }
        };
        done.context("record where the source's keyword pass read")?;
        Ok(())
    }

    /// Marks every row of these documents embedded, or not.
    pub async fn set_embedded(&self, document_uuids: &[String], embedded: bool) -> Result<()> {
        for batch in document_uuids.chunks(MARK_BATCH) {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let changed: Vec<i64> = sql!(
                "search_index.store.set_embedded",
                "UPDATE search_nodes SET embedded = ?2 \
                  WHERE doc_id IN (SELECT doc_id FROM search_documents \
                          WHERE document_uuid IN (SELECT value FROM json_each(?1))) \
                    AND embedded <> ?2 RETURNING doc_id"
            )
            .query_scalar()
            .bind(serde_json::to_string(batch)?)
            .bind(embedded)
            .fetch_all(&mut *tx)
            .await
            .context("mark which rows are embedded")?;
            let changed: BTreeSet<i64> = changed.into_iter().collect();
            sql!(
                "search_index.store.note_marked_uncounted",
                "INSERT OR IGNORE INTO search_uncounted (document_uuid) \
                 SELECT document_uuid FROM search_documents \
                  WHERE doc_id IN (SELECT value FROM json_each(?))"
            )
            .query()
            .bind(serde_json::to_string(&changed)?)
            .execute(&mut *tx)
            .await
            .context("note the documents whose counts moved")?;
            tx.commit().await.context("commit the embedded marks")?;
        }
        Ok(())
    }

    /// The file's one connection, for what the grid index's own code
    /// writes beside these tables.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

/// A document to index: whole, or, with `only`, the pieces of it so named.
#[derive(Clone, Copy)]
struct Filing<'a> {
    doc: &'a IndexDoc,
    only: Option<&'a [String]>,
}

impl<'a> Filing<'a> {
    fn whole(doc: &'a IndexDoc) -> Self {
        Filing { doc, only: None }
    }

    fn of(changed: &'a ChangedNodes) -> Self {
        Filing {
            doc: &changed.doc,
            only: Some(&changed.uuids),
        }
    }

    /// The rows it makes in the document `doc_id`: a whole one's title,
    /// then its sections'.
    fn rows(self, doc_id: i64) -> impl Iterator<Item = Words<'a>> {
        let doc = self.doc;
        let title = Words {
            doc_id,
            uuid: &doc.document_uuid,
            order_key: None,
            message: false,
            title: &doc.title,
            body: "",
            context: &doc.context,
        };
        let sections = doc.sections.iter().map(move |s| Words {
            doc_id,
            uuid: s.uuid.as_deref().unwrap_or(&doc.document_uuid),
            order_key: Some(&s.order_key),
            message: s.lead.is_some(),
            title: "",
            body: &s.text,
            context: &doc.context,
        });
        self.only
            .is_none()
            .then_some(title)
            .into_iter()
            .chain(sections)
    }
}

/// One row of `search_nodes` and the words it is found by.
struct Words<'a> {
    doc_id: i64,
    uuid: &'a str,
    order_key: Option<&'a str>,
    message: bool,
    title: &'a str,
    body: &'a str,
    context: &'a str,
}

/// Indexes `filings` in a few statements: those already held with the same
/// source and key are left alone, a held one keeps the id it had, and a new
/// one gets an id. `false` when nothing was written.
async fn put_batch(conn: &mut SqliteConnection, filings: &[Filing<'_>]) -> Result<bool> {
    let uuids: Vec<&str> = filings
        .iter()
        .map(|f| f.doc.document_uuid.as_str())
        .collect();
    let held: BTreeMap<String, (String, IndexKey)> = sql!(
        "search_index.store.find_documents_of_batch",
        "SELECT document_uuid, source_id, text_hash_blake3, text_version \
           FROM search_documents \
          WHERE document_uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as::<(String, String, String, u32)>()
    .bind(serde_json::to_string(&uuids)?)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(uuid, source, text_hash_blake3, text_version)| {
        let key = IndexKey {
            text_hash_blake3,
            text_version,
        };
        (uuid, (source, key))
    })
    .collect();
    // The last of a document named twice is the one indexed.
    let mut last: BTreeMap<&str, Filing<'_>> = BTreeMap::new();
    for filing in filings {
        last.insert(&filing.doc.document_uuid, *filing);
    }
    let owed: Vec<Filing<'_>> = last
        .into_values()
        .filter(|f| {
            held.get(&f.doc.document_uuid)
                .is_none_or(|(source, key)| *source != f.doc.source_id || *key != f.doc.key)
        })
        .collect();
    if owed.is_empty() {
        return Ok(false);
    }
    let ids: BTreeMap<String, i64> = datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.upsert_documents"),
        "INSERT INTO search_documents \
         (source_id, document_uuid, text_hash_blake3, text_version, frame, conversation)",
        6,
        "ON CONFLICT (document_uuid) DO UPDATE SET source_id = excluded.source_id, \
         text_hash_blake3 = excluded.text_hash_blake3, \
         text_version = excluded.text_version, frame = excluded.frame \
         RETURNING document_uuid, doc_id",
        &owed,
        |q, f| {
            q.bind(&f.doc.source_id)
                .bind(&f.doc.document_uuid)
                .bind(&f.doc.key.text_hash_blake3)
                .bind(f.doc.key.text_version)
                .bind(f.doc.frame())
                .bind(false)
        },
    )
    .await?
    .iter()
    .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
    .collect::<Result<_, sqlx::Error>>()?;
    uncounted(conn, ids.keys()).await?;
    let mut whole: Vec<i64> = Vec::new();
    let mut only: Vec<(i64, &str)> = Vec::new();
    let mut rows: Vec<Words<'_>> = Vec::new();
    for filing in &owed {
        let doc_id = *ids
            .get(&filing.doc.document_uuid)
            .with_context(|| format!("no id for document {}", filing.doc.document_uuid))?;
        match filing.only {
            None => whole.push(doc_id),
            Some(uuids) => only.extend(uuids.iter().map(|u| (doc_id, u.as_str()))),
        }
        rows.extend(filing.rows(doc_id));
    }
    let mut gone = nodes_of(conn, &whole).await?;
    gone.extend(pieces_named(conn, &only).await?);
    clear_nodes(conn, &gone).await?;
    file_words(conn, &rows).await?;
    sql!(
        "search_index.store.mark_conversations",
        "UPDATE search_documents SET conversation = EXISTS ( \
           SELECT 1 FROM search_nodes n \
            WHERE n.doc_id = search_documents.doc_id AND n.message = 1) \
          WHERE doc_id IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(&ids.values().collect::<Vec<_>>())?)
    .execute(&mut *conn)
    .await
    .context("mark which documents are conversations")?;
    Ok(true)
}

async fn file_words(conn: &mut SqliteConnection, rows: &[Words<'_>]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let ids: HashMap<(i64, String, Option<String>), i64> = datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.insert_nodes"),
        "INSERT INTO search_nodes (doc_id, uuid, order_key, message)",
        4,
        "RETURNING doc_id, uuid, order_key, node_id",
        rows,
        |q, w| {
            q.bind(w.doc_id)
                .bind(w.uuid)
                .bind(w.order_key)
                .bind(w.message)
        },
    )
    .await?
    .iter()
    .map(|r| Ok(((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?), r.try_get(3)?)))
    .collect::<Result<_, sqlx::Error>>()?;
    let texts = rows
        .iter()
        .map(|w| {
            let key = (
                w.doc_id,
                w.uuid.to_string(),
                w.order_key.map(str::to_string),
            );
            let id = *ids
                .get(&key)
                .with_context(|| format!("no id for node {}", w.uuid))?;
            Ok((id, w))
        })
        .collect::<Result<Vec<_>>>()?;
    datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.insert_fts_texts"),
        "INSERT INTO search_fts (rowid, title, body, context)",
        4,
        "",
        &texts,
        |q, (id, w)| {
            q.bind(*id)
                .bind(without_symbols(w.title))
                .bind(without_symbols(w.body))
                .bind(without_symbols(w.context))
        },
    )
    .await?;
    Ok(())
}

/// Note that these documents' rows were written, for the tree's counts.
async fn uncounted(
    conn: &mut SqliteConnection,
    document_uuids: impl IntoIterator<Item = &String>,
) -> Result<()> {
    let uuids: Vec<&String> = document_uuids.into_iter().collect();
    sql!(
        "search_index.store.note_uncounted",
        "INSERT OR IGNORE INTO search_uncounted (document_uuid) SELECT value FROM json_each(?)"
    )
    .query()
    .bind(serde_json::to_string(&uuids)?)
    .execute(conn)
    .await
    .context("note the documents whose counts moved")?;
    Ok(())
}

async fn moved(conn: &mut SqliteConnection) -> Result<()> {
    sql!(
        "search_index.store.bump_generation",
        "UPDATE search_state SET generation = generation + 1 WHERE id = 1"
    )
    .query()
    .execute(conn)
    .await
    .context("raise the search index's generation")?;
    Ok(())
}

/// Every row of these documents.
async fn nodes_of(conn: &mut SqliteConnection, doc_ids: &[i64]) -> Result<Vec<i64>> {
    sql!(
        "search_index.clear.find_nodes_of_documents",
        "SELECT node_id FROM search_nodes WHERE doc_id IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(serde_json::to_string(doc_ids)?)
    .fetch_all(conn)
    .await
    .context("find the documents' rows")
}

/// The rows of these pieces, each by its document and its uuid.
async fn pieces_named(conn: &mut SqliteConnection, pieces: &[(i64, &str)]) -> Result<Vec<i64>> {
    sql!(
        "search_index.clear.find_named_pieces",
        "SELECT n.node_id FROM json_each(?) j \
           CROSS JOIN search_nodes n INDEXED BY sqlite_autoindex_search_nodes_1 \
             ON n.doc_id = j.value ->> 0 AND n.uuid = j.value ->> 1 \
          WHERE n.order_key IS NOT NULL"
    )
    .query_scalar()
    .bind(serde_json::to_string(pieces)?)
    .fetch_all(conn)
    .await
    .context("find the rows of the pieces that changed")
}

async fn clear_nodes(conn: &mut SqliteConnection, node_ids: &[i64]) -> Result<()> {
    if node_ids.is_empty() {
        return Ok(());
    }
    let ids = serde_json::to_string(node_ids)?;
    for sql in [
        sql!(
            "search_index.clear.delete_search_fts",
            "DELETE FROM search_fts WHERE rowid IN (SELECT value FROM json_each(?))"
        ),
        sql!(
            "search_index.clear.delete_search_nodes",
            "DELETE FROM search_nodes WHERE node_id IN (SELECT value FROM json_each(?))"
        ),
    ] {
        sql.query().bind(&ids).execute(&mut *conn).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
