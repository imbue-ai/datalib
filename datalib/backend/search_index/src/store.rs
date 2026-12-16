//! The keyword index: tables in the grid index's file (plain SQLite, WAL)
//! that the `unified_grid_and_search_index` step writes each searched
//! source's documents into, and search reads beside `datalib_nodes`. They
//! hold each document's nodes, each node's sections and their keyword
//! postings, and never the text. Where each chunk falls, and its vector,
//! are in the inference cache's file, which each source's `embed` writes
//! (`chunked.rs`, `cache.rs`). Every table's name starts with
//! [`crate::TABLE_PREFIX`]; the grid index's own tables are not ours.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use sqlx::sqlite::SqlitePool;
use sqlx::SqliteConnection;

use crate::{IndexDoc, IndexKey, IndexNodes, NodeDigest};
use datalib_sql::{sql, sql_id};
use sqlx::Row;

/// The keyword index's tables: a part of the grid index's file
/// (`grid_index::Part::Keywords`), whose writer makes them, and empties
/// them alone when they move; [`Index::open`] makes any that are missing.
pub const DDL: [&str; 7] = [
    // `conversation`: its pieces are messages, each its own utterance, so a
    // word search needs one to hold every word; otherwise it is a page,
    // whose pieces are parts of one thing and may hold the words between
    // them. `digest`: its nodes' (`crate::NodeDigest`), kept up to date as
    // they change. `frame`: what its nodes take from it as a whole
    // (`text::frame`).
    "CREATE TABLE IF NOT EXISTS search_documents (
        doc_id INTEGER PRIMARY KEY,
        source_id TEXT NOT NULL,
        document_uuid TEXT NOT NULL UNIQUE,
        digest TEXT NOT NULL,
        frame TEXT NOT NULL,
        text_version INTEGER NOT NULL,
        conversation INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS search_documents_by_source ON search_documents (source_id)",
    // One row per node of a document ([`crate::IndexNode`]), under the
    // hash of what its sections were drawn from: a node whose hash is
    // unchanged keeps its rows.
    "CREATE TABLE IF NOT EXISTS search_nodes (
        node_id INTEGER PRIMARY KEY,
        doc_id INTEGER NOT NULL,
        uuid TEXT NOT NULL,
        hash TEXT NOT NULL,
        UNIQUE (doc_id, uuid)
    )",
    // `uuid`: the message's, the row a hit on it lands on; `NULL` for text
    // that is no message's.
    "CREATE TABLE IF NOT EXISTS search_sections (
        section_id INTEGER PRIMARY KEY,
        node_id INTEGER NOT NULL,
        part INTEGER NOT NULL,
        uuid TEXT NULL,
        UNIQUE (node_id, part)
    )",
    // One row per section, rowid = section_id. Contentless: the postings
    // and no copy of the text (fts_facts_test). Each word as written, case
    // and accents folded, so a quoted phrase is exact: another form of a
    // word is meaning's to find, not a stemmer's.
    "CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(
        title, body,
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

pub struct Index {
    pool: SqlitePool,
}

impl Index {
    /// Opens the index in the grid index's file at `path`.
    pub async fn open(path: &Path) -> Result<Index> {
        let pool = crate::file::open(path, &DDL, WAIT_FOR_THE_GRID)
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
            "SELECT document_uuid, digest, text_version \
             FROM search_documents INDEXED BY search_documents_by_source WHERE source_id = ?"
        )
        .query_as()
        .bind(source_id)
        .fetch_all(&self.pool)
        .await
        .context("read the indexed documents")?;
        Ok(rows
            .into_iter()
            .map(|(uuid, digest, text_version)| {
                (
                    uuid,
                    IndexKey {
                        digest,
                        text_version,
                    },
                )
            })
            .collect())
    }

    /// What the index holds of these documents of `source_id`: each one's
    /// key and frame. A document it does not hold is left out.
    pub async fn filed_in(
        &self,
        source_id: &str,
        document_uuids: &[String],
    ) -> Result<BTreeMap<String, Filed>> {
        let mut out = BTreeMap::new();
        for batch in document_uuids.chunks(500) {
            let rows: Vec<(String, String, u32, String)> = sql!(
                "search_index.store.list_documents_in_set",
                "SELECT d.document_uuid, d.digest, d.text_version, d.frame FROM json_each(?1) j \
                   JOIN search_documents d INDEXED BY sqlite_autoindex_search_documents_1 \
                     ON d.document_uuid = j.value WHERE d.source_id = ?2"
            )
            .query_as()
            .bind(serde_json::to_string(batch)?)
            .bind(source_id)
            .fetch_all(&self.pool)
            .await
            .context("read the indexed documents")?;
            out.extend(rows.into_iter().map(|(uuid, digest, text_version, frame)| {
                let key = IndexKey {
                    digest,
                    text_version,
                };
                (uuid, Filed { key, frame })
            }));
        }
        Ok(out)
    }

    /// Every document of `source_id` with its frame.
    pub async fn frames(&self, source_id: &str) -> Result<BTreeMap<String, String>> {
        let rows: Vec<(String, String)> = sql!(
            "search_index.store.list_frames_of_source",
            "SELECT document_uuid, frame \
             FROM search_documents INDEXED BY search_documents_by_source WHERE source_id = ?"
        )
        .query_as()
        .bind(source_id)
        .fetch_all(&self.pool)
        .await
        .context("read the indexed documents' frames")?;
        Ok(rows.into_iter().collect())
    }

    /// Indexes `docs`, committing after about [`PUT_BYTES`] of their text
    /// so the file's other writers wait seconds, not the whole batch. A
    /// document already held with the same key is left alone; in a changed
    /// one, each node whose hash moved has its sections replaced, and the
    /// rest are left as they are, in one transaction. How many it wrote.
    pub async fn put(&self, docs: &[IndexDoc]) -> Result<usize> {
        let mut wrote = 0;
        let mut rest = docs;
        while !rest.is_empty() {
            let mut bytes = 0;
            let take = rest
                .iter()
                .take_while(|d| {
                    let first = bytes == 0;
                    bytes += d.sections.iter().map(|s| s.text.len()).sum::<usize>();
                    first || bytes <= PUT_BYTES
                })
                .count();
            let (now, later) = rest.split_at(take);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let written = put_batch(&mut tx, now)
                .await
                .context("index a batch of documents")?;
            if written > 0 {
                moved(&mut tx).await?;
            }
            tx.commit().await.context("commit the indexed documents")?;
            wrote += written;
            rest = later;
        }
        Ok(wrote)
    }

    /// Files `parts`, each some nodes of a document the index holds drawn
    /// again ([`IndexNodes`]), committing after about [`PUT_BYTES`] of
    /// their text. A node whose hash did not move is left as it is; a gone
    /// one is deleted; the document's digest moves by the nodes that did.
    /// Fails on a document the index does not hold, which is put whole.
    /// How many documents it wrote.
    pub async fn put_nodes(&self, parts: &[IndexNodes]) -> Result<usize> {
        let mut written = 0;
        let mut rest = parts;
        while !rest.is_empty() {
            let mut bytes = 0;
            let take = rest
                .iter()
                .take_while(|p| {
                    let first = bytes == 0;
                    bytes += p
                        .nodes
                        .iter()
                        .flat_map(|n| &n.sections)
                        .map(|s| s.text.len())
                        .sum::<usize>();
                    first || bytes <= PUT_BYTES
                })
                .count();
            let (now, later) = rest.split_at(take);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let mut wrote = 0;
            for part in now {
                let put = put_part(&mut tx, part).await.with_context(|| {
                    format!("index some nodes of document {}", part.document_uuid)
                })?;
                wrote += usize::from(put);
            }
            if wrote > 0 {
                moved(&mut tx).await?;
            }
            tx.commit().await.context("commit the indexed nodes")?;
            written += wrote;
            rest = later;
        }
        Ok(written)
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
            clear(&mut tx, &ids).await?;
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
                "search_index.empty.delete_search_fts",
                "INSERT INTO search_fts (search_fts) VALUES ('delete-all')"
            ),
            sql!(
                "search_index.empty.delete_search_sections",
                "DELETE FROM search_sections"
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

    #[cfg(test)]
    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

/// What the index holds of a document: its key and its frame
/// ([`crate::text::frame`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filed {
    pub key: IndexKey,
    pub frame: String,
}

/// Indexes `docs` in a few statements: those already held with the same
/// source, key and frame are left alone; a changed one keeps the id it had
/// and the nodes whose hash did not move, and has the others replaced; a
/// new one gets an id. How many documents it wrote.
async fn put_batch(conn: &mut SqliteConnection, docs: &[IndexDoc]) -> Result<usize> {
    let held: BTreeMap<String, (i64, String, Filed)> = sql!(
        "search_index.store.find_documents_of_batch",
        "SELECT document_uuid, doc_id, source_id, digest, text_version, frame \
           FROM search_documents \
          WHERE document_uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as::<(String, i64, String, String, u32, String)>()
    .bind(serde_json::to_string(
        &docs
            .iter()
            .map(|d| d.document_uuid.as_str())
            .collect::<Vec<_>>(),
    )?)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(uuid, id, source, digest, text_version, frame)| {
        let key = IndexKey {
            digest,
            text_version,
        };
        (uuid, (id, source, Filed { key, frame }))
    })
    .collect();
    // The last of a document named twice is the one indexed.
    let mut last: BTreeMap<&str, &IndexDoc> = BTreeMap::new();
    for doc in docs {
        last.insert(&doc.document_uuid, doc);
    }
    let owed: Vec<(&IndexDoc, String)> = last
        .into_values()
        .map(|d| (d, d.frame()))
        .filter(|(d, frame)| {
            held.get(&d.document_uuid).is_none_or(|(_, source, filed)| {
                *source != d.source_id || filed.key != d.key || filed.frame != *frame
            })
        })
        .collect();
    if owed.is_empty() {
        return Ok(0);
    }
    let ids: BTreeMap<String, i64> = datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.upsert_documents"),
        "INSERT INTO search_documents \
         (source_id, document_uuid, digest, frame, text_version, conversation)",
        6,
        "ON CONFLICT (document_uuid) DO UPDATE SET source_id = excluded.source_id, \
         digest = excluded.digest, frame = excluded.frame, \
         text_version = excluded.text_version, conversation = excluded.conversation \
         RETURNING document_uuid, doc_id",
        &owed,
        |q, (d, frame)| {
            q.bind(&d.source_id)
                .bind(&d.document_uuid)
                .bind(&d.key.digest)
                .bind(frame)
                .bind(d.key.text_version)
                .bind(d.is_conversation())
        },
    )
    .await?
    .iter()
    .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
    .collect::<Result<_, sqlx::Error>>()?;
    let held_nodes: Vec<(i64, i64, String, String)> = sql!(
        "search_index.store.find_nodes_of_batch",
        "SELECT doc_id, node_id, uuid, hash FROM search_nodes \
          WHERE doc_id IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(serde_json::to_string(&ids.values().collect::<Vec<_>>())?)
    .fetch_all(&mut *conn)
    .await?;
    let mut held_of: BTreeMap<i64, BTreeMap<String, (i64, String)>> = BTreeMap::new();
    for (doc_id, node_id, uuid, hash) in held_nodes {
        held_of
            .entry(doc_id)
            .or_default()
            .insert(uuid, (node_id, hash));
    }
    let mut gone: Vec<i64> = Vec::new();
    let mut nodes: Vec<Drawn> = Vec::new();
    for (doc, _) in &owed {
        let doc_id = *ids
            .get(&doc.document_uuid)
            .with_context(|| format!("no id for document {}", doc.document_uuid))?;
        let mut held = held_of.remove(&doc_id).unwrap_or_default();
        for node in doc.nodes() {
            let hash = node.hash();
            match held.remove(node.uuid) {
                Some((_, h)) if h == hash => continue,
                Some((node_id, _)) => gone.push(node_id),
                None => {}
            }
            nodes.push(Drawn { doc_id, node, hash });
        }
        gone.extend(held.into_values().map(|(node_id, _)| node_id));
    }
    clear_nodes(conn, &gone).await?;
    insert_nodes(conn, &nodes).await?;
    Ok(owed.len())
}

/// Files some nodes of a document the index holds ([`Index::put_nodes`]).
/// `false` when nothing was written.
async fn put_part(conn: &mut SqliteConnection, part: &IndexNodes) -> Result<bool> {
    let held_doc: Option<(i64, String)> = sql!(
        "search_index.store.find_document_of_part",
        "SELECT doc_id, digest FROM search_documents \
          INDEXED BY sqlite_autoindex_search_documents_1 \
          WHERE document_uuid = ? AND source_id = ?"
    )
    .query_as()
    .bind(&part.document_uuid)
    .bind(&part.source_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((doc_id, digest)) = held_doc else {
        anyhow::bail!("the index does not hold it, so it is put whole");
    };
    let mut digest =
        NodeDigest::parse(&digest).with_context(|| format!("its digest {digest:?} is not one"))?;
    let drawn = part.nodes();
    let named: Vec<&str> = drawn
        .iter()
        .map(|n| n.uuid)
        .chain(part.gone.iter().map(String::as_str))
        .collect();
    let mut held: BTreeMap<String, (i64, String)> = sql!(
        "search_index.store.find_nodes_of_part",
        "SELECT n.uuid, n.node_id, n.hash FROM json_each(?2) j \
           JOIN search_nodes n INDEXED BY sqlite_autoindex_search_nodes_1 \
             ON n.doc_id = ?1 AND n.uuid = j.value"
    )
    .query_as::<(String, i64, String)>()
    .bind(doc_id)
    .bind(serde_json::to_string(&named)?)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|(uuid, node_id, hash)| (uuid, (node_id, hash)))
    .collect();
    let mut gone: Vec<i64> = Vec::new();
    let mut nodes: Vec<Drawn> = Vec::new();
    for node in drawn {
        let hash = node.hash();
        match held.remove(node.uuid) {
            Some((_, h)) if h == hash => continue,
            Some((node_id, h)) => {
                gone.push(node_id);
                digest.toggle(node.uuid, &h);
            }
            None => {}
        }
        digest.toggle(node.uuid, &hash);
        nodes.push(Drawn { doc_id, node, hash });
    }
    for uuid in &part.gone {
        if let Some((node_id, h)) = held.remove(uuid) {
            gone.push(node_id);
            digest.toggle(uuid, &h);
        }
    }
    if nodes.is_empty() && gone.is_empty() {
        return Ok(false);
    }
    clear_nodes(conn, &gone).await?;
    insert_nodes(conn, &nodes).await?;
    sql!(
        "search_index.store.update_document_digest",
        "UPDATE search_documents SET digest = ? WHERE doc_id = ?"
    )
    .query()
    .bind(digest.hex())
    .bind(doc_id)
    .execute(&mut *conn)
    .await?;
    Ok(true)
}

/// Inserts `nodes`, their sections and their words.
async fn insert_nodes(conn: &mut SqliteConnection, nodes: &[Drawn<'_>]) -> Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    let node_ids: BTreeMap<(i64, String), i64> = datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.insert_nodes"),
        "INSERT INTO search_nodes (doc_id, uuid, hash)",
        3,
        "RETURNING doc_id, uuid, node_id",
        nodes,
        |q, n| q.bind(n.doc_id).bind(n.node.uuid).bind(&n.hash),
    )
    .await?
    .iter()
    .map(|r| Ok(((r.try_get(0)?, r.try_get(1)?), r.try_get(2)?)))
    .collect::<Result<_, sqlx::Error>>()?;
    let mut sections: Vec<Placed> = Vec::new();
    for n in nodes {
        let node_id = *node_ids
            .get(&(n.doc_id, n.node.uuid.to_string()))
            .with_context(|| format!("no id for node {}", n.node.uuid))?;
        for (part, section) in n.node.sections.iter().enumerate() {
            sections.push(Placed {
                node_id,
                part: part as i64,
                uuid: section.uuid.as_deref(),
                // The title is on the document's first section.
                title: if n.node.frame.opens && part == 0 {
                    n.node.frame.title
                } else {
                    ""
                },
                text: &section.text,
            });
        }
    }
    let section_ids: BTreeMap<(i64, i64), i64> = datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.insert_sections"),
        "INSERT INTO search_sections (node_id, part, uuid)",
        3,
        "RETURNING node_id, part, section_id",
        &sections,
        |q, s| q.bind(s.node_id).bind(s.part).bind(s.uuid),
    )
    .await?
    .iter()
    .map(|r| Ok(((r.try_get(0)?, r.try_get(1)?), r.try_get(2)?)))
    .collect::<Result<_, sqlx::Error>>()?;
    let texts = sections
        .iter()
        .map(|s| {
            let id = *section_ids
                .get(&(s.node_id, s.part))
                .with_context(|| format!("no id for part {} of node {}", s.part, s.node_id))?;
            Ok((id, s))
        })
        .collect::<Result<Vec<_>>>()?;
    datalib_sql::values::fetch(
        conn,
        sql_id!("search_index.store.insert_fts_texts"),
        "INSERT INTO search_fts (rowid, title, body)",
        3,
        "",
        &texts,
        |q, (id, s)| q.bind(*id).bind(s.title).bind(s.text),
    )
    .await?;
    Ok(())
}

/// A node of a document to index, its hash and its document's id.
struct Drawn<'a> {
    doc_id: i64,
    node: crate::IndexNode<'a>,
    hash: String,
}

/// One section of a node as the index places it, and the words it
/// indexes.
struct Placed<'a> {
    node_id: i64,
    part: i64,
    uuid: Option<&'a str>,
    title: &'a str,
    text: &'a str,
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

/// Everything the index holds for these documents but their `search_documents` rows.
async fn clear(conn: &mut SqliteConnection, doc_ids: &[i64]) -> Result<()> {
    let node_ids: Vec<i64> = sql!(
        "search_index.clear.find_nodes_of_documents",
        "SELECT node_id FROM search_nodes WHERE doc_id IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(serde_json::to_string(doc_ids)?)
    .fetch_all(&mut *conn)
    .await?;
    clear_nodes(conn, &node_ids).await
}

/// These nodes and everything the index holds for them.
async fn clear_nodes(conn: &mut SqliteConnection, node_ids: &[i64]) -> Result<()> {
    if node_ids.is_empty() {
        return Ok(());
    }
    let ids = serde_json::to_string(node_ids)?;
    for sql in [
        sql!(
            "search_index.clear.delete_search_fts",
            "DELETE FROM search_fts WHERE rowid IN \
         (SELECT section_id FROM search_sections WHERE node_id IN (SELECT value FROM json_each(?)))"
        ),
        sql!(
            "search_index.clear.delete_search_sections",
            "DELETE FROM search_sections WHERE node_id IN (SELECT value FROM json_each(?))"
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
