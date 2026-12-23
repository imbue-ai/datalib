//! The embedded chunks: for each text model and each document a source's
//! `embed` has cut for it, the rendering and drawing it cut (its
//! [`crate::IndexKey`]), and where each chunk falls with its prompt's
//! hash. A model counts its chunks in its own tokens and frames its own
//! prompts, so each model's chunks are its own. In the inference cache's
//! file, beside the vectors those hashes key, so rebuilding the keyword
//! index cuts nothing again. Its writers are the `embed` steps, one at a
//! time under the `embedder` lock, and the `unified_grid_and_search_index`
//! step's sweep, which never runs beside one.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use sqlx::sqlite::SqliteConnection;

use crate::chunk::Chunk;
use crate::{IndexKey, InferenceCache};
use datalib_sql::{sql, Sql};

/// The tables [`DDL`] makes, which a cache whose chunk shape moved drops.
pub(crate) const TABLES: &[&str] = &[
    "search_chunked",
    "search_cut_nodes",
    "search_chunks",
    "search_discarded",
];

/// `UNIQUE (document_uuid, model)` serves a lookup by document alone, as
/// deleting a document from every model's chunks makes, and by both. A
/// document's chunks are filed node by node ([`crate::IndexNode`]), each
/// node under the hash it was cut from, so a node that did not change is
/// not cut again.
pub(crate) const DDL: [&str; 4] = [
    SEARCH_CHUNKED_DDL,
    "CREATE INDEX IF NOT EXISTS search_chunked_by_source ON search_chunked (model, source_id)",
    "CREATE TABLE IF NOT EXISTS search_cut_nodes (
        node_id INTEGER PRIMARY KEY,
        doc_id INTEGER NOT NULL,
        uuid TEXT NOT NULL,
        hash TEXT NOT NULL,
        UNIQUE (doc_id, uuid)
    )",
    "CREATE TABLE IF NOT EXISTS search_chunks (
        node_id INTEGER NOT NULL,
        seq INTEGER NOT NULL,
        start_byte INTEGER NOT NULL,
        end_byte INTEGER NOT NULL,
        first_section INTEGER NOT NULL,
        last_section INTEGER NOT NULL,
        hash TEXT NOT NULL,
        PRIMARY KEY (node_id, seq)
    ) WITHOUT ROWID",
];

/// How many filed chunks and images have been deleted or replaced since
/// the last whole sweep: at most this many vectors can have lost their
/// last name ([`InferenceCache::sweep`]).
pub(crate) const DISCARDED_DDL: &str = "CREATE TABLE IF NOT EXISTS search_discarded (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        n INTEGER NOT NULL
    )";

const SEARCH_CHUNKED_DDL: &str = "CREATE TABLE IF NOT EXISTS search_chunked (
        doc_id INTEGER PRIMARY KEY,
        model TEXT NOT NULL,
        source_id TEXT NOT NULL,
        document_uuid TEXT NOT NULL,
        text_hash_blake3 TEXT NOT NULL,
        text_version INTEGER NOT NULL,
        UNIQUE (document_uuid, model)
    )";

/// The chunk tables as builds that filed a document's chunks by their
/// place in the whole document made them: dropped and made again in
/// [`DDL`]'s shape ([`crate::cache::cut_by_node`]).
pub(crate) const DDL_BEFORE_NODES: [&str; 3] = [
    SEARCH_CHUNKED_DDL,
    "CREATE INDEX IF NOT EXISTS search_chunked_by_source ON search_chunked (model, source_id)",
    SEARCH_CHUNKS_DDL_BEFORE_NODES,
];

/// The chunk tables as builds that cut one model's chunks made them, with
/// no model named ([`crate::cache::key_by_model`]).
pub(crate) const DDL_BEFORE_KEYS: [&str; 3] = [
    "CREATE TABLE IF NOT EXISTS search_chunked (
        doc_id INTEGER PRIMARY KEY,
        source_id TEXT NOT NULL,
        document_uuid TEXT NOT NULL UNIQUE,
        text_hash_blake3 TEXT NOT NULL,
        text_version INTEGER NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS search_chunked_by_source ON search_chunked (source_id)",
    SEARCH_CHUNKS_DDL_BEFORE_NODES,
];

const SEARCH_CHUNKS_DDL_BEFORE_NODES: &str = "CREATE TABLE IF NOT EXISTS search_chunks (
        doc_id INTEGER NOT NULL,
        seq INTEGER NOT NULL,
        start_byte INTEGER NOT NULL,
        end_byte INTEGER NOT NULL,
        first_section INTEGER NOT NULL,
        last_section INTEGER NOT NULL,
        hash TEXT NOT NULL,
        PRIMARY KEY (doc_id, seq)
    ) WITHOUT ROWID";

/// How many documents one bound JSON array names.
const BATCH: usize = 5_000;

/// A sweep reads the whole cache once one filing in this many has been
/// discarded. A vector left until then costs its bytes and nothing else,
/// and its file is not rewritten until half of it is unnamed anyway.
const SWEEP_ONE_IN: i64 = 4;

/// A filed chunk's columns after its document's: its node, then where it
/// falls in the node and its hash. Every reader of filed chunks takes this
/// order, a document's nodes by uuid, so the order is the same however
/// the chunks came to be filed.
pub(crate) const OWED_SQL: Sql = sql!(
    "search_index.chunks.list_unembedded_chunks",
    "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, \
        n.uuid AS node, n.hash AS node_hash, c.start_byte, c.end_byte, c.first_section, c.last_section, c.hash \
   FROM search_chunks c JOIN search_cut_nodes n ON n.node_id = c.node_id \
   JOIN search_chunked d ON d.doc_id = n.doc_id \
  WHERE d.model = ?2 AND d.source_id = ?1 \
    AND NOT EXISTS (SELECT 1 FROM vectors v WHERE v.model = ?2 AND v.hash = c.hash) \
  ORDER BY d.document_uuid, n.uuid, c.seq"
);

/// One document's chunks as an `embed` cut them from the rendering and
/// drawing `key` names: every node it has now, and the chunks of the
/// nodes cut now. A node not cut now keeps the chunks filed for it, which
/// were cut from the same hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedDoc {
    pub source_id: String,
    pub document_uuid: String,
    pub key: IndexKey,
    /// Each of its nodes, `(uuid, hash)`, in order.
    pub nodes: Vec<(String, String)>,
    /// The uuids of the nodes cut now.
    pub cut: Vec<String>,
    /// The chunks of the nodes cut now, in order.
    pub chunks: Vec<FiledChunk>,
}

/// A chunk, the node it falls in and the hash of the prompt it is
/// embedded as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiledChunk {
    pub node: String,
    pub chunk: Chunk,
    pub hash: String,
}

impl ChunkedDoc {
    /// `doc` with every node cut by `ends`.
    pub fn cut(doc: &crate::IndexDoc, ends: crate::chunk::TokenEnds) -> Result<ChunkedDoc> {
        Self::cut_changed(doc, &HashMap::new(), ends)
    }

    /// `doc` with the nodes cut whose hash `filed` (`node uuid → hash`,
    /// what is filed for it now) does not hold: an appended message is
    /// one node cut, however long its thread.
    pub fn cut_changed(
        doc: &crate::IndexDoc,
        filed: &HashMap<String, String>,
        ends: crate::chunk::TokenEnds,
    ) -> Result<ChunkedDoc> {
        let mut out = ChunkedDoc {
            source_id: doc.source_id.clone(),
            document_uuid: doc.document_uuid.clone(),
            key: doc.key.clone(),
            nodes: Vec::new(),
            cut: Vec::new(),
            chunks: Vec::new(),
        };
        for node in doc.nodes() {
            let hash = node.hash();
            if filed.get(node.uuid) != Some(&hash) {
                out.chunks
                    .extend(node.prompted(ends)?.into_iter().map(|p| FiledChunk {
                        node: node.uuid.to_string(),
                        chunk: p.chunk,
                        hash: p.hash,
                    }));
                out.cut.push(node.uuid.to_string());
            }
            out.nodes.push((node.uuid.to_string(), hash));
        }
        Ok(out)
    }
}

impl InferenceCache {
    /// `document_uuid → key` for every document of `source_id` that has
    /// been cut for `model`.
    pub async fn chunked(
        &self,
        model: &str,
        source_id: &str,
    ) -> Result<BTreeMap<String, IndexKey>> {
        let rows: Vec<(String, String, u32)> = sql!(
            "search_index.chunks.list_cut_documents_of_source",
            "SELECT document_uuid, text_hash_blake3, text_version FROM search_chunked \
              WHERE model = ? AND source_id = ?"
        )
        .query_as()
        .bind(model)
        .bind(source_id)
        .fetch_all(&self.pool)
        .await
        .context("read the documents cut into chunks")?;
        Ok(rows.into_iter().map(keyed).collect())
    }

    /// `document_uuid → (node uuid → hash)`: what is filed for each of
    /// these documents' nodes under `model`.
    pub async fn cut_nodes(
        &self,
        model: &str,
        document_uuids: &[String],
    ) -> Result<HashMap<String, HashMap<String, String>>> {
        let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
        for batch in document_uuids.chunks(BATCH) {
            let rows: Vec<(String, String, String)> = sql!(
                "search_index.chunks.list_cut_nodes_of_documents",
                "SELECT d.document_uuid, n.uuid, n.hash FROM json_each(?) j \
                   JOIN search_chunked d INDEXED BY sqlite_autoindex_search_chunked_1 \
                     ON d.document_uuid = j.value AND d.model = ? \
                   JOIN search_cut_nodes n ON n.doc_id = d.doc_id"
            )
            .query_as()
            .bind(serde_json::to_string(batch)?)
            .bind(model)
            .fetch_all(&self.pool)
            .await
            .context("read the nodes cut into chunks")?;
            for (document, node, hash) in rows {
                out.entry(document).or_default().insert(node, hash);
            }
        }
        Ok(out)
    }

    /// Of these documents' nodes, each `(uuid, hash)` cut for `model` whose
    /// every chunk has a vector.
    pub async fn embedded_nodes(
        &self,
        model: &str,
        document_uuids: &[String],
    ) -> Result<HashSet<(String, String)>> {
        let mut out = HashSet::new();
        for batch in document_uuids.chunks(BATCH) {
            let rows: Vec<(String, String)> = sql!(
                "search_index.chunks.list_embedded_nodes_of_documents",
                "SELECT n.uuid, n.hash FROM json_each(?1) j \
                   JOIN search_chunked d INDEXED BY sqlite_autoindex_search_chunked_1 \
                     ON d.document_uuid = j.value AND d.model = ?2 \
                   JOIN search_cut_nodes n ON n.doc_id = d.doc_id \
                  WHERE NOT EXISTS (SELECT 1 FROM search_chunks c WHERE c.node_id = n.node_id \
                    AND NOT EXISTS (SELECT 1 FROM vectors v WHERE v.model = ?2 AND v.hash = c.hash))"
            )
            .query_as()
            .bind(serde_json::to_string(batch)?)
            .bind(model)
            .fetch_all(&self.pool)
            .await
            .context("read the nodes embedded whole")?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// Files `docs` as cut for `model`, in one transaction: each node cut
    /// now replaces what was filed for it, a node the document no longer
    /// has goes, and the others are left as they are.
    pub async fn file_chunks(&self, model: &str, docs: &[ChunkedDoc]) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for doc in docs {
            file_one(&mut tx, model, doc)
                .await
                .with_context(|| format!("file document {}'s chunks", doc.document_uuid))?;
        }
        tx.commit().await.context("commit the cut documents")
    }

    /// Deletes the chunks every model has filed for these documents, and
    /// their rows in `search_chunked`.
    pub async fn delete_chunked(&self, document_uuids: &[String]) -> Result<()> {
        for batch in document_uuids.chunks(BATCH) {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let uuids = serde_json::to_string(batch)?;
            let chunks = sql!(
                "search_index.chunks.delete_chunks_of_forgotten",
                "DELETE FROM search_chunks WHERE node_id IN ( \
                   SELECT n.node_id FROM search_chunked d \
                     JOIN search_cut_nodes n ON n.doc_id = d.doc_id \
                    WHERE d.document_uuid IN (SELECT value FROM json_each(?)))"
            )
            .query()
            .bind(&uuids)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            discarded(&mut tx, chunks).await?;
            for sql in [
                sql!(
                    "search_index.chunks.delete_nodes_of_forgotten",
                    "DELETE FROM search_cut_nodes WHERE doc_id IN (SELECT doc_id FROM search_chunked \
                      WHERE document_uuid IN (SELECT value FROM json_each(?)))"
                ),
                sql!(
                    "search_index.chunks.delete_forgotten_documents",
                    "DELETE FROM search_chunked WHERE document_uuid IN (SELECT value FROM json_each(?))"
                ),
            ] {
                sql.query().bind(&uuids).execute(&mut *tx).await?;
            }
            tx.commit().await.context("commit the deleted documents")?;
        }
        Ok(())
    }

    /// Deletes the filed chunks of every source but `sources`: one taken out
    /// of the config or out of search. Returns how many went.
    pub async fn keep_chunked_sources(&self, sources: &[String]) -> Result<usize> {
        let gone: Vec<String> = sql!(
            "search_index.chunks.list_cut_of_dropped_sources",
            "SELECT document_uuid FROM search_chunked \
              WHERE source_id NOT IN (SELECT value FROM json_each(?))"
        )
        .query_scalar()
        .bind(serde_json::to_string(sources)?)
        .fetch_all(&self.pool)
        .await?;
        self.delete_chunked(&gone).await?;
        Ok(gone.len())
    }

    /// Each filed chunk of `source_id` that `model` has no vector for,
    /// with its document, the rendering it was cut from and the hash of
    /// its node, in document order and node by node.
    pub async fn owed_chunks(&self, model: &str, source_id: &str) -> Result<Vec<OwedChunk>> {
        let rows: Vec<FiledRow> = OWED_SQL
            .query_as()
            .bind(source_id)
            .bind(model)
            .fetch_all(&self.pool)
            .await
            .context("read the chunks owed a vector")?;
        rows.into_iter()
            .map(|row| {
                let (document_uuid, key, node_hash, chunk) = row.read()?;
                Ok(OwedChunk {
                    document_uuid,
                    key,
                    node_hash,
                    chunk,
                })
            })
            .collect()
    }

    /// Deletes every vector, chunk, image and vectors file of a model not
    /// in `models`. Then, once enough filings have been discarded to be
    /// worth reading the whole cache for ([`SWEEP_ONE_IN`]), every vector
    /// of the others whose hash none of its model's filed chunks or images
    /// names, and compacts each kept model's vectors file when fewer than
    /// half its slots are still named ([`InferenceCache::compact`]).
    /// Returns how many vectors went. A
    /// model with nothing filed keeps every vector, and until anything is
    /// filed, so does every model: a cache this build has not filled
    /// chunks or images into yet would otherwise lose all its vectors.
    pub async fn sweep(&self, models: &[String]) -> Result<u64> {
        let any: Option<i64> = sql!(
            "search_index.chunks.find_any_filed",
            "SELECT 1 FROM search_chunked UNION ALL SELECT 1 FROM search_images LIMIT 1"
        )
        .query_scalar()
        .fetch_optional(&self.pool)
        .await?;
        if any.is_none() {
            let held: i64 = sql!(
                "search_index.chunks.count_vectors",
                "SELECT count(*) FROM vectors"
            )
            .query_scalar()
            .fetch_one(&self.pool)
            .await?;
            if held > 0 {
                tracing::warn!(
                    vectors = held,
                    "no document is cut into chunks and no image filed yet; \
                     the sweep keeps every vector"
                );
            }
            return Ok(0);
        }
        let dropped = self.drop_other_models(models).await?;
        Ok(dropped + self.sweep_unnamed(models).await?)
    }

    async fn drop_other_models(&self, models: &[String]) -> Result<u64> {
        let kept = serde_json::to_string(models)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let other: Option<String> = sql!(
            "search_index.chunks.find_unkept_model",
            "SELECT model FROM (SELECT model FROM vector_file \
               UNION SELECT DISTINCT model FROM search_chunked INDEXED BY search_chunked_by_source \
               UNION SELECT DISTINCT model FROM search_images INDEXED BY search_images_by_source) \
              WHERE model NOT IN (SELECT value FROM json_each(?)) LIMIT 1"
        )
        .query_scalar()
        .bind(&kept)
        .fetch_optional(&mut *tx)
        .await
        .context("look for a model no longer kept")?;
        if other.is_none() {
            tx.rollback().await?;
            return Ok(0);
        }
        for sql in [
            sql!(
                "search_index.chunks.delete_chunks_of_unkept_models",
                "DELETE FROM search_chunks WHERE node_id IN ( \
                   SELECT n.node_id FROM search_chunked d \
                     JOIN search_cut_nodes n ON n.doc_id = d.doc_id \
                    WHERE d.model NOT IN (SELECT value FROM json_each(?)))"
            ),
            sql!(
                "search_index.chunks.delete_nodes_of_unkept_models",
                "DELETE FROM search_cut_nodes WHERE doc_id IN (SELECT doc_id FROM search_chunked \
                  WHERE model NOT IN (SELECT value FROM json_each(?)))"
            ),
            sql!(
                "search_index.chunks.delete_cut_of_unkept_models",
                "DELETE FROM search_chunked WHERE model NOT IN (SELECT value FROM json_each(?))"
            ),
            sql!(
                "search_index.chunks.delete_images_of_unkept_models",
                "DELETE FROM search_images WHERE model NOT IN (SELECT value FROM json_each(?))"
            ),
        ] {
            sql.query().bind(&kept).execute(&mut *tx).await?;
        }
        let gone = sql!(
            "search_index.chunks.delete_vectors_of_unkept_models",
            "DELETE FROM vectors WHERE model NOT IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(&kept)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        crate::vector_file::forget_others(&mut tx, models).await?;
        tx.commit()
            .await
            .context("commit the models no longer kept")?;
        crate::cache::remove_unnamed_files(&self.pool, &self.path).await?;
        Ok(gone)
    }

    async fn sweep_unnamed(&self, models: &[String]) -> Result<u64> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let (discarded, slots): (i64, i64) = sql!(
            "search_index.chunks.read_discarded",
            "SELECT coalesce((SELECT n FROM search_discarded), 0), \
                    (SELECT coalesce(sum(committed_slots), 0) FROM vector_file)"
        )
        .query_as()
        .fetch_one(&mut *tx)
        .await
        .context("read how much was discarded since the last sweep")?;
        if discarded == 0 || discarded * SWEEP_ONE_IN < slots {
            tx.rollback().await?;
            return Ok(0);
        }
        let gone = SWEEP_SQL
            .query()
            .execute(&mut *tx)
            .await
            .context("sweep the vectors no chunk names")?
            .rows_affected();
        sql!(
            "search_index.chunks.forget_discarded",
            "DELETE FROM search_discarded"
        )
        .query()
        .execute(&mut *tx)
        .await?;
        tx.commit().await.context("commit the sweep")?;
        for model in models {
            self.compact(model).await?;
        }
        Ok(gone)
    }
}

/// Notes that `n` filings were deleted or replaced, in the transaction
/// that did it.
pub(crate) async fn discarded(conn: &mut SqliteConnection, n: u64) -> Result<()> {
    if n == 0 {
        return Ok(());
    }
    sql!(
        "search_index.chunks.count_discarded",
        "INSERT INTO search_discarded (id, n) VALUES (1, ?) \
         ON CONFLICT (id) DO UPDATE SET n = n + excluded.n"
    )
    .query()
    .bind(i64::try_from(n)?)
    .execute(&mut *conn)
    .await
    .context("count what was discarded")?;
    Ok(())
}

/// The vectors of a model with anything filed that no filed chunk or
/// image of their model names. Their slots in the
/// vectors file go unused until it is compacted. It lists the unnamed with
/// `EXCEPT` because `(a, b) NOT IN (…)` reads the whole list again, looking
/// for a NULL, for every pair the list does not hold.
pub(crate) const SWEEP_SQL: Sql = sql!(
    "search_index.chunks.delete_unnamed_vectors",
    "DELETE FROM vectors WHERE (model, hash) IN ( \
             SELECT model, hash FROM vectors \
              WHERE model IN (SELECT model FROM search_chunked) \
                 OR model IN (SELECT model FROM search_images) \
             EXCEPT SELECT d.model, c.hash FROM search_chunks c \
                      JOIN search_cut_nodes n ON n.node_id = c.node_id \
                      JOIN search_chunked d ON d.doc_id = n.doc_id \
             EXCEPT SELECT model, hash FROM search_images WHERE hash IS NOT NULL)"
);

/// A chunk owed a vector ([`InferenceCache::owed_chunks`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedChunk {
    pub document_uuid: String,
    /// The rendering and drawing its document was cut from.
    pub key: IndexKey,
    /// The hash of the node it was cut from ([`crate::IndexNode::hash`]).
    pub node_hash: String,
    pub chunk: FiledChunk,
}

/// A filed chunk with its document and node, as [`OWED_SQL`] and the
/// readers of filed chunks select it.
#[derive(sqlx::FromRow)]
pub(crate) struct FiledRow {
    document_uuid: String,
    text_hash_blake3: String,
    text_version: u32,
    node: String,
    node_hash: String,
    start_byte: i64,
    end_byte: i64,
    first_section: i64,
    last_section: i64,
    hash: String,
}

impl FiledRow {
    /// `(document_uuid, key, node hash, chunk)`.
    fn read(self) -> Result<(String, IndexKey, String, FiledChunk)> {
        let chunk = FiledChunk {
            node: self.node,
            chunk: Chunk {
                start: usize::try_from(self.start_byte)?,
                end: usize::try_from(self.end_byte)?,
                first_section: usize::try_from(self.first_section)?,
                last_section: usize::try_from(self.last_section)?,
            },
            hash: self.hash,
        };
        let key = IndexKey {
            text_hash_blake3: self.text_hash_blake3,
            text_version: self.text_version,
        };
        Ok((self.document_uuid, key, self.node_hash, chunk))
    }
}

/// Files one cut document in `conn`'s transaction ([`InferenceCache::file_chunks`]).
async fn file_one(conn: &mut SqliteConnection, model: &str, doc: &ChunkedDoc) -> Result<()> {
    let doc_id: i64 = sql!(
        "search_index.chunks.upsert_cut_document",
        "INSERT INTO search_chunked \
         (source_id, document_uuid, text_hash_blake3, text_version, model) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (document_uuid, model) DO UPDATE \
           SET source_id = excluded.source_id, \
               text_hash_blake3 = excluded.text_hash_blake3, \
               text_version = excluded.text_version \
         RETURNING doc_id"
    )
    .query_scalar()
    .bind(&doc.source_id)
    .bind(&doc.document_uuid)
    .bind(&doc.key.text_hash_blake3)
    .bind(doc.key.text_version)
    .bind(model)
    .fetch_one(&mut *conn)
    .await
    .context("file a cut document")?;
    let held: Vec<(i64, String, String)> = sql!(
        "search_index.chunks.list_cut_nodes_of_document",
        "SELECT node_id, uuid, hash FROM search_cut_nodes WHERE doc_id = ?"
    )
    .query_as()
    .bind(doc_id)
    .fetch_all(&mut *conn)
    .await?;
    let now: HashMap<&str, &str> = doc
        .nodes
        .iter()
        .map(|(uuid, hash)| (uuid.as_str(), hash.as_str()))
        .collect();
    let cut: std::collections::HashSet<&str> = doc.cut.iter().map(String::as_str).collect();
    let mut gone: Vec<i64> = Vec::new();
    let mut kept: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (node_id, uuid, hash) in &held {
        match now.get(uuid.as_str()) {
            Some(_) if cut.contains(uuid.as_str()) => gone.push(*node_id),
            Some(h) if h == hash => {
                kept.insert(uuid.as_str());
            }
            Some(_) => anyhow::bail!("node {uuid} is filed under another hash and was not cut"),
            None => gone.push(*node_id),
        }
    }
    if let Some((uuid, _)) = doc
        .nodes
        .iter()
        .find(|(uuid, _)| !cut.contains(uuid.as_str()) && !kept.contains(uuid.as_str()))
    {
        anyhow::bail!("node {uuid} was neither cut nor filed");
    }
    let gone = serde_json::to_string(&gone)?;
    let chunks = sql!(
        "search_index.chunks.delete_chunks_of_nodes",
        "DELETE FROM search_chunks WHERE node_id IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(&gone)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    discarded(conn, chunks).await?;
    sql!(
        "search_index.chunks.delete_cut_nodes",
        "DELETE FROM search_cut_nodes WHERE node_id IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(&gone)
    .execute(&mut *conn)
    .await?;
    if doc.cut.is_empty() {
        return Ok(());
    }
    let nodes: Vec<serde_json::Value> = doc
        .cut
        .iter()
        .map(|uuid| serde_json::json!([uuid, now.get(uuid.as_str()).copied().unwrap_or_default()]))
        .collect();
    let ids: HashMap<String, i64> = sql!(
        "search_index.chunks.insert_cut_nodes",
        "INSERT INTO search_cut_nodes (doc_id, uuid, hash) \
         SELECT ?1, value ->> 0, value ->> 1 FROM json_each(?2) \
         RETURNING uuid, node_id"
    )
    .query_as::<(String, i64)>()
    .bind(doc_id)
    .bind(serde_json::Value::Array(nodes).to_string())
    .fetch_all(&mut *conn)
    .await
    .context("file the cut nodes")?
    .into_iter()
    .collect();
    let mut seq: HashMap<i64, usize> = HashMap::new();
    let mut rows: Vec<serde_json::Value> = Vec::with_capacity(doc.chunks.len());
    for f in &doc.chunks {
        let node_id = *ids
            .get(&f.node)
            .with_context(|| format!("a chunk of node {}, which was not cut", f.node))?;
        let at = seq.entry(node_id).or_default();
        let c = f.chunk;
        rows.push(serde_json::json!([
            node_id,
            *at,
            c.start,
            c.end,
            c.first_section,
            c.last_section,
            f.hash
        ]));
        *at += 1;
    }
    sql!(
        "search_index.chunks.insert_chunks_of_nodes",
        "INSERT INTO search_chunks \
         (node_id, seq, start_byte, end_byte, first_section, last_section, hash) \
         SELECT value ->> 0, value ->> 1, value ->> 2, value ->> 3, value ->> 4, value ->> 5, \
                value ->> 6 \
           FROM json_each(?)"
    )
    .query()
    .bind(serde_json::Value::Array(rows).to_string())
    .execute(&mut *conn)
    .await
    .context("file the nodes' chunks")?;
    Ok(())
}

/// `document_uuid → key` of every document cut into chunks for `model`:
/// the rendering and drawing each was cut from.
pub(crate) async fn read_cut(
    cache: &mut SqliteConnection,
    model: &str,
) -> Result<HashMap<String, IndexKey>> {
    let rows: Vec<(String, String, u32)> = sql!(
        "search_index.chunks.list_cut_documents",
        "SELECT document_uuid, text_hash_blake3, text_version FROM search_chunked \
          WHERE model = ?"
    )
    .query_as()
    .bind(model)
    .fetch_all(&mut *cache)
    .await
    .context("read the cut documents")?;
    Ok(rows.into_iter().map(keyed).collect())
}

/// A `(document_uuid, text_hash_blake3, text_version)` row as the uuid and
/// its key.
fn keyed((uuid, text_hash_blake3, text_version): (String, String, u32)) -> (String, IndexKey) {
    (
        uuid,
        IndexKey {
            text_hash_blake3,
            text_version,
        },
    )
}

/// What a reader finds filed in the cache for `model`: `document_uuid →
/// (key, its chunks)`, each document's nodes by uuid and each node's
/// chunks in order, of `uuids` (every document when `None`). A document
/// cut with no chunk is listed with none.
pub(crate) async fn read_filed(
    cache: &mut SqliteConnection,
    model: &str,
    uuids: Option<&[String]>,
) -> Result<BTreeMap<String, (IndexKey, Vec<FiledChunk>)>> {
    let mut out: BTreeMap<String, (IndexKey, Vec<FiledChunk>)> = BTreeMap::new();
    let all = sql!(
        "search_index.chunks.read_all_filed_chunks",
        "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, \
                n.uuid AS node, n.hash AS node_hash, c.start_byte, c.end_byte, \
                c.first_section, c.last_section, c.hash \
           FROM search_chunked d \
           LEFT JOIN search_cut_nodes n ON n.doc_id = d.doc_id \
           LEFT JOIN search_chunks c ON c.node_id = n.node_id \
          WHERE d.model = ? \
          ORDER BY d.doc_id, n.uuid, c.seq"
    );
    // From the asked uuids into the unique index: `NOT ? OR … IN (…)`
    // reads every cut document whatever is asked.
    let asked = sql!(
        "search_index.chunks.read_filed_chunks_of_documents",
        "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, \
                n.uuid AS node, n.hash AS node_hash, c.start_byte, c.end_byte, \
                c.first_section, c.last_section, c.hash \
           FROM json_each(?) j \
           JOIN search_chunked d INDEXED BY sqlite_autoindex_search_chunked_1 \
             ON d.document_uuid = j.value AND d.model = ? \
           LEFT JOIN search_cut_nodes n ON n.doc_id = d.doc_id \
           LEFT JOIN search_chunks c ON c.node_id = n.node_id \
          ORDER BY d.doc_id, n.uuid, c.seq"
    );
    let mut add = |rows: Vec<MaybeFiledRow>| -> Result<()> {
        for row in rows {
            let entry = out.entry(row.document_uuid.clone()).or_insert_with(|| {
                let key = IndexKey {
                    text_hash_blake3: row.text_hash_blake3.clone(),
                    text_version: row.text_version,
                };
                (key, Vec::new())
            });
            if let Some(row) = row.filed() {
                entry.1.push(row.read()?.3);
            }
        }
        Ok(())
    };
    match uuids {
        None => add(all
            .query_as()
            .bind(model)
            .fetch_all(&mut *cache)
            .await
            .context("read the filed chunks")?)?,
        Some(uuids) => {
            for batch in uuids.chunks(BATCH) {
                add(asked
                    .query_as()
                    .bind(serde_json::to_string(batch)?)
                    .bind(model)
                    .fetch_all(&mut *cache)
                    .await
                    .context("read the filed chunks")?)?;
            }
        }
    }
    Ok(out)
}

/// A row of [`read_filed`]: a document, and one of its chunks unless it
/// has none.
#[derive(sqlx::FromRow)]
struct MaybeFiledRow {
    document_uuid: String,
    text_hash_blake3: String,
    text_version: u32,
    node: Option<String>,
    node_hash: Option<String>,
    start_byte: Option<i64>,
    end_byte: Option<i64>,
    first_section: Option<i64>,
    last_section: Option<i64>,
    hash: Option<String>,
}

impl MaybeFiledRow {
    fn filed(self) -> Option<FiledRow> {
        Some(FiledRow {
            document_uuid: self.document_uuid,
            text_hash_blake3: self.text_hash_blake3,
            text_version: self.text_version,
            node: self.node?,
            node_hash: self.node_hash?,
            start_byte: self.start_byte?,
            end_byte: self.end_byte?,
            first_section: self.first_section?,
            last_section: self.last_section?,
            hash: self.hash?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::{chunk_hash, four_bytes_a_token};
    use crate::{IndexDoc, IndexSection};

    use datalib_sql::test_sql;
    const MODEL: &str = "gemma";

    fn doc(source: &str, uuid: &str, hash: &str, sections: &[(Option<&str>, &str)]) -> IndexDoc {
        IndexDoc {
            source_id: source.into(),
            document_uuid: uuid.into(),
            key: IndexKey::drawn_now(hash),
            title: "Planning".into(),
            head: None,
            context: String::new(),
            sections: sections
                .iter()
                .map(|(uuid, text)| IndexSection {
                    parts: Vec::new(),
                    uuid: uuid.map(str::to_string),
                    text: text.to_string(),
                    lead: None,
                })
                .collect(),
        }
    }

    fn thread(hash: &str) -> IndexDoc {
        doc(
            "mail",
            "d1",
            hash,
            &[
                (None, "# Planning\n"),
                (Some("m1"), "lunch on friday\n"),
                (Some("m2"), "dinner on saturday\n"),
            ],
        )
    }

    fn cut(doc: &IndexDoc) -> ChunkedDoc {
        ChunkedDoc::cut(doc, &four_bytes_a_token).unwrap()
    }

    async fn open() -> (tempfile::TempDir, InferenceCache) {
        let dir = tempfile::tempdir().unwrap();
        let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
            .await
            .unwrap();
        (dir, cache)
    }

    async fn filed(cache: &InferenceCache) -> BTreeMap<String, (IndexKey, Vec<FiledChunk>)> {
        read_filed(&mut cache.pool.acquire().await.unwrap(), MODEL, None)
            .await
            .unwrap()
    }

    fn hashes(doc: &ChunkedDoc) -> Vec<String> {
        doc.chunks.iter().map(|c| c.hash.clone()).collect()
    }

    /// A filed document's chunks are byte spans of it, read back as they
    /// were cut; filing it again from a new rendering replaces them.
    #[tokio::test]
    async fn a_document_is_filed_as_cut_and_refiling_replaces_it() {
        let (_dir, cache) = open().await;
        let first = cut(&thread("h1"));
        cache
            .file_chunks(MODEL, std::slice::from_ref(&first))
            .await
            .unwrap();
        assert_eq!(
            filed(&cache).await,
            BTreeMap::from([(
                "d1".into(),
                (IndexKey::drawn_now("h1"), first.chunks.clone())
            )])
        );
        let changed = cut(&doc(
            "mail",
            "d1",
            "h2",
            &[(Some("m3"), "dinner on sunday")],
        ));
        cache
            .file_chunks(MODEL, std::slice::from_ref(&changed))
            .await
            .unwrap();
        assert_eq!(
            cache.chunked(MODEL, "mail").await.unwrap(),
            BTreeMap::from([("d1".to_string(), IndexKey::drawn_now("h2"))])
        );
        assert_eq!(
            filed(&cache).await["d1"].1,
            [FiledChunk {
                node: "d1".into(),
                chunk: Chunk {
                    start: 0,
                    end: 16,
                    first_section: 0,
                    last_section: 0
                },
                hash: chunk_hash("Planning", "dinner on sunday"),
            }]
        );
    }

    /// A document with no text is filed with no chunks, so it is known to
    /// be cut rather than owed.
    #[tokio::test]
    async fn a_document_with_no_text_is_filed_with_no_chunks() {
        let (_dir, cache) = open().await;
        cache
            .file_chunks(MODEL, &[cut(&doc("mail", "d2", "h1", &[]))])
            .await
            .unwrap();
        assert_eq!(
            filed(&cache).await,
            BTreeMap::from([("d2".into(), (IndexKey::drawn_now("h1"), Vec::new()))])
        );
    }

    /// A thread that grows by a message keeps the hashes of the chunks
    /// before it, so their cached vectors are found again.
    #[tokio::test]
    async fn a_grown_thread_keeps_its_earlier_chunks() {
        let message = |i: usize| format!("message {i}: {}\n", "words ".repeat(100));
        let sections: Vec<(Option<String>, String)> = (0..12)
            .map(|i| (Some(format!("m{i}")), message(i)))
            .collect();
        let as_doc = |n: usize, hash: &str| {
            let refs: Vec<(Option<&str>, &str)> = sections[..n]
                .iter()
                .map(|(u, t)| (u.as_deref(), t.as_str()))
                .collect();
            cut(&doc("mail", "d1", hash, &refs))
        };
        let (before, after) = (hashes(&as_doc(11, "h1")), hashes(&as_doc(12, "h2")));
        assert!(before.len() >= 2, "{before:?}");
        assert_eq!(before[..before.len() - 1], after[..before.len() - 1]);
        assert_ne!(before.last(), after.get(before.len() - 1));
    }

    /// The chunks owed a vector are the filed ones the model has none for,
    /// each with the rendering it was cut from.
    #[tokio::test]
    async fn the_chunks_owed_are_the_filed_ones_with_no_vector() {
        let (_dir, cache) = open().await;
        let long = doc(
            "mail",
            "d1",
            "h1",
            &[(Some("m1"), &"one ".repeat(1200)), (Some("m2"), "two\n")],
        );
        let filed_doc = cut(&long);
        assert!(filed_doc.chunks.len() >= 2, "{:?}", filed_doc.chunks);
        cache
            .file_chunks(MODEL, std::slice::from_ref(&filed_doc))
            .await
            .unwrap();
        cache
            .put(MODEL, &[(filed_doc.chunks[0].hash.clone(), vec![1.0])])
            .await
            .unwrap();
        let owed = cache.owed_chunks(MODEL, "mail").await.unwrap();
        let expected: Vec<OwedChunk> = filed_doc.chunks[1..]
            .iter()
            .map(|c| OwedChunk {
                document_uuid: "d1".to_string(),
                key: IndexKey::drawn_now("h1"),
                node_hash: long
                    .nodes()
                    .into_iter()
                    .find(|n| n.uuid == c.node)
                    .unwrap()
                    .hash(),
                chunk: c.clone(),
            })
            .collect();
        assert_eq!(owed, expected);
        assert!(cache.owed_chunks(MODEL, "chat").await.unwrap().is_empty());
        assert!(
            cache
                .owed_chunks("another-model", "mail")
                .await
                .unwrap()
                .is_empty(),
            "chunks are owed only to the model they were cut for"
        );
    }

    /// A sweep keeps the model's vectors a filed chunk names and nothing
    /// else; a source no longer searched takes its chunks with it.
    #[tokio::test]
    async fn a_sweep_keeps_the_models_named_vectors_and_nothing_else() {
        let (_dir, cache) = open().await;
        let mail = cut(&thread("h1"));
        let chat = cut(&doc("chat", "c1", "h9", &[(Some("x"), "hello there")]));
        cache
            .file_chunks(MODEL, &[mail.clone(), chat.clone()])
            .await
            .unwrap();
        let named = mail.chunks[0].hash.clone();
        let chats = chat.chunks[0].hash.clone();
        cache
            .put(
                MODEL,
                &[
                    (named.clone(), vec![1.0]),
                    (chats.clone(), vec![2.0]),
                    ("stale".into(), vec![3.0]),
                ],
            )
            .await
            .unwrap();
        cache
            .put("old", &[(named.clone(), vec![4.0])])
            .await
            .unwrap();
        assert_eq!(
            cache
                .keep_chunked_sources(&["mail".to_string()])
                .await
                .unwrap(),
            1
        );
        assert!(cache.chunked(MODEL, "chat").await.unwrap().is_empty());
        assert_eq!(cache.sweep(&[MODEL.to_string()]).await.unwrap(), 3);
        let kept = cache
            .get(MODEL, std::slice::from_ref(&named))
            .await
            .unwrap();
        assert_eq!(kept[&named], [1.0], "moved to the compacted file");
        assert_eq!(
            cache
                .missing(MODEL, std::slice::from_ref(&chats))
                .await
                .unwrap(),
            [chats]
        );
        assert_eq!(
            cache
                .missing("old", std::slice::from_ref(&named))
                .await
                .unwrap(),
            [named]
        );
    }

    /// A sweep keeps every model on its list, each by the chunks filed
    /// for it alone; a model off the list loses its vectors, its chunks
    /// and its vectors file.
    #[tokio::test]
    async fn a_sweep_keeps_each_listed_model_by_its_own_chunks() {
        let (dir, cache) = open().await;
        let path = dir.path().join("cache.sqlite");
        let doc = cut(&thread("h1"));
        let named = doc.chunks[0].hash.clone();
        for model in [MODEL, "old", "gone"] {
            cache
                .file_chunks(model, std::slice::from_ref(&doc))
                .await
                .unwrap();
            cache
                .put(model, &[(named.clone(), vec![1.0])])
                .await
                .unwrap();
        }
        let forgotten = cut(&doc_of("mail", "d8", "h8", "deleted since"));
        cache
            .file_chunks("old", std::slice::from_ref(&forgotten))
            .await
            .unwrap();
        cache
            .put("old", &[(forgotten.chunks[0].hash.clone(), vec![1.0])])
            .await
            .unwrap();
        cache.delete_chunked(&["d8".to_string()]).await.unwrap();
        cache
            .file_chunks(MODEL, &[cut(&doc_of("mail", "d9", "h9", "new's alone"))])
            .await
            .unwrap();
        let theirs = cut(&doc_of("mail", "d9", "h9", "new's alone")).chunks[0]
            .hash
            .clone();
        cache
            .put("old", &[(theirs.clone(), vec![1.0])])
            .await
            .unwrap();
        let kept = [MODEL.to_string(), "old".to_string()];
        assert_eq!(cache.sweep(&kept).await.unwrap(), 3);
        for model in [MODEL, "old"] {
            assert!(cache
                .missing(model, std::slice::from_ref(&named))
                .await
                .unwrap()
                .is_empty());
            assert_eq!(
                cache.chunked(model, "mail").await.unwrap().len(),
                1 + usize::from(model == MODEL)
            );
        }
        assert_eq!(
            cache
                .missing("old", std::slice::from_ref(&theirs))
                .await
                .unwrap(),
            [theirs],
            "named by another model's chunk alone"
        );
        assert!(cache.chunked("gone", "mail").await.unwrap().is_empty());
        assert!(!crate::vector_file::path(&path, "gone", 1).exists());
        assert!(
            crate::vector_file::path(&path, "old", 2).exists(),
            "compacted, a third of its slots named"
        );
    }

    /// A sweep reads the whole cache, minutes of it over a few syncs of a
    /// large library, so a vector that lost its last name waits until a
    /// quarter as much as the cache holds has been discarded.
    #[tokio::test]
    async fn a_sweep_waits_until_a_quarter_is_discarded() {
        let (_dir, cache) = open().await;
        let docs: Vec<ChunkedDoc> = (0..8)
            .map(|i| cut(&doc_of("mail", &format!("d{i}"), "h", &format!("note {i}"))))
            .collect();
        let hashes: Vec<String> = docs.iter().map(|d| d.chunks[0].hash.clone()).collect();
        cache.file_chunks(MODEL, &docs).await.unwrap();
        let vectors: Vec<(String, Vec<f32>)> =
            hashes.iter().map(|h| (h.clone(), vec![1.0])).collect();
        cache.put(MODEL, &vectors).await.unwrap();
        let kept = [MODEL.to_string()];

        cache
            .file_chunks(MODEL, &[cut(&doc_of("mail", "d0", "h2", "note 0, edited"))])
            .await
            .unwrap();
        assert_eq!(cache.sweep(&kept).await.unwrap(), 0, "one of eight");
        assert!(cache.missing(MODEL, &hashes).await.unwrap().is_empty());

        cache.delete_chunked(&["d1".to_string()]).await.unwrap();
        assert_eq!(cache.sweep(&kept).await.unwrap(), 2, "two of eight");
        assert_eq!(cache.missing(MODEL, &hashes).await.unwrap(), hashes[..2]);

        cache.delete_chunked(&["d2".to_string()]).await.unwrap();
        assert_eq!(
            cache.sweep(&kept).await.unwrap(),
            0,
            "counted again from nothing"
        );
    }

    fn doc_of(source: &str, uuid: &str, hash: &str, text: &str) -> IndexDoc {
        doc(source, uuid, hash, &[(Some("m"), text)])
    }

    /// Before any document is filed, a sweep deletes nothing: a cache this
    /// build has not filled chunks into yet would lose every vector.
    #[tokio::test]
    async fn a_sweep_before_any_chunk_is_filed_keeps_every_vector() {
        let (_dir, cache) = open().await;
        cache.put(MODEL, &[("a".into(), vec![1.0])]).await.unwrap();
        assert_eq!(cache.sweep(&[MODEL.to_string()]).await.unwrap(), 0);
        assert!(cache
            .missing(MODEL, &["a".into()])
            .await
            .unwrap()
            .is_empty());
    }

    /// A cache whose tables an older build wrote in another shape is
    /// emptied, vectors with chunks; one whose indexes alone moved keeps
    /// every vector and gets them.
    #[tokio::test]
    async fn only_a_change_of_tables_empties_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let held = |cache: InferenceCache| async move {
            let missing = cache.missing(MODEL, &["a".into()]).await.unwrap();
            cache.close().await;
            missing.is_empty()
        };
        let cache = InferenceCache::open(&path).await.unwrap();
        cache.put(MODEL, &[("a".into(), vec![1.0])]).await.unwrap();
        cache
            .file_chunks(MODEL, &[cut(&thread("h1"))])
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'fewer' WHERE key = 'index_hash'")
            .query()
            .execute(&cache.pool)
            .await
            .unwrap();
        cache.close().await;
        assert!(held(InferenceCache::open(&path).await.unwrap()).await);

        let cache = InferenceCache::open(&path).await.unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'older' WHERE key = 'schema_hash'")
            .query()
            .execute(&cache.pool)
            .await
            .unwrap();
        cache.close().await;
        let cache = InferenceCache::open(&path).await.unwrap();
        assert!(
            cache.chunked(MODEL, "mail").await.unwrap().is_empty(),
            "emptied"
        );
        assert!(!held(cache).await, "its vectors with it");
    }
}
