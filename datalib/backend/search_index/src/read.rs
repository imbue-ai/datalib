//! What a search reads: the messages one term matches, and every chunk's
//! vector with the messages it covers. Read-only, from files a step may
//! be writing; each read is one snapshot of each. A document's chunks
//! count only when they were cut from the rendering the keyword index
//! holds: a chunk names its node, and the node's sections are in it.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::vector_file::{self, GenerationGone, Mapped};
use crate::IndexKey;
use anyhow::{bail, Context, Result};
use datalib_sql::{sql, Sql};
use futures::TryStreamExt;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqlitePool, SqlitePoolOptions};

/// How many hashes go into one statement's bound JSON array.
const BATCH: usize = 10_000;

/// How many times a read starts again when a compaction replaced the
/// vectors file between reading its generation and opening it.
const TRIES: usize = 3;

pub struct Reader {
    index: SqlitePool,
    cache: Option<(SqlitePool, PathBuf)>,
}

/// Every document whose chunks were cut from the rendering the keyword
/// index holds, by uuid, each with the chunks a model has a vector for,
/// and the vectors file those chunks' slots are in, mapped. A document is
/// built from its rendering and drawing (its [`crate::IndexKey`], which
/// the sections and the chunks follow from) and its chunks' slots, which
/// stay put until the file is compacted into a new generation; so a later
/// read of the same generation shares every document whose rendering has
/// not moved and that had no chunk waiting for a vector, and builds only
/// the rest.
#[derive(Default)]
pub struct Held {
    pub dim: usize,
    pub docs: BTreeMap<String, Arc<HeldDoc>>,
    vectors: Option<Arc<Mapped>>,
    /// The documents with a chunk embedded, in uuid order.
    embedded: Vec<Arc<HeldDoc>>,
    /// Every embedded chunk, in the order of its slot: what a search
    /// walks, so that it reads the file front to back.
    order: Vec<Visit>,
}

/// One chunk of `embedded[doc]`, and the slot its vector is in.
#[derive(Debug, Clone, Copy)]
struct Visit {
    slot: u32,
    doc: u32,
    chunk: u32,
}

impl PartialEq for Held {
    fn eq(&self, other: &Held) -> bool {
        let at = |h: &Held| h.vectors.as_ref().map(|m| m.at);
        self.dim == other.dim && self.docs == other.docs && at(self) == at(other)
    }
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("dim", &self.dim)
            .field("vectors", &self.vectors)
            .field("docs", &self.docs)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeldDoc {
    pub document_uuid: String,
    pub source_id: String,
    /// Each node's uuid with its sections' message uuids, in order.
    pub nodes: Vec<NodeSections>,
    /// Its chunks that have a vector.
    pub chunks: Vec<HeldChunk>,
    /// The slot of each chunk's vector, by its place in `chunks`.
    slots: Vec<u32>,
    key: IndexKey,
    /// The hashes of its chunks the cache had no vector for.
    missing: Vec<String>,
}

/// A node's uuid and each of its sections' message uuid, in order.
pub type NodeSections = (String, Vec<Option<String>>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldChunk {
    /// Its node's place in [`HeldDoc::nodes`].
    pub node: u32,
    pub start: i64,
    pub end: i64,
    pub first_section: i64,
    pub last_section: i64,
}

/// A chunk a search found and where its text is: what the render store
/// draws again to quote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passage {
    /// The rendering and drawing it was cut from: its bytes are no place in
    /// any other.
    pub key: IndexKey,
    /// The node its bytes are counted from ([`crate::IndexNode`]).
    pub node: String,
    pub chunk: crate::chunk::Chunk,
}

/// A chunk a search found, as the document that holds it was read: a
/// pointer and a number, kept for every hit a search finds, and made a
/// [`Passage`] only for the rows a page quotes. It keeps that reading of
/// the document alive, which is the same one the next reading shares
/// unless the document changed.
#[derive(Clone)]
pub struct HeldPassage {
    doc: Arc<HeldDoc>,
    chunk: u32,
}

impl HeldPassage {
    /// Chunk `chunk` of `doc`, `None` for a picture, which covers no text.
    pub fn of(doc: &Arc<HeldDoc>, chunk: usize) -> Option<Self> {
        doc.chunks.get(chunk).filter(|c| c.start < c.end)?;
        Some(HeldPassage {
            doc: doc.clone(),
            chunk: u32::try_from(chunk).ok()?,
        })
    }

    pub fn passage(&self) -> Option<Passage> {
        self.doc.passage(self.chunk as usize)
    }
}

impl PartialEq for HeldPassage {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.doc, &other.doc) && self.chunk == other.chunk
    }
}

impl Eq for HeldPassage {}

impl std::fmt::Debug for HeldPassage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldPassage")
            .field("document_uuid", &self.doc.document_uuid)
            .field("chunk", &self.chunk)
            .finish()
    }
}

impl HeldDoc {
    /// Chunk `chunk` as a passage, `None` for a picture, which covers no
    /// text.
    pub fn passage(&self, chunk: usize) -> Option<Passage> {
        let c = self.chunks.get(chunk).filter(|c| c.start < c.end)?;
        let (node, _) = self.nodes.get(c.node as usize)?;
        Some(Passage {
            key: self.key.clone(),
            node: node.clone(),
            chunk: crate::chunk::Chunk {
                start: usize::try_from(c.start).ok()?,
                end: usize::try_from(c.end).ok()?,
                first_section: usize::try_from(c.first_section).ok()?,
                last_section: usize::try_from(c.last_section).ok()?,
            },
        })
    }

    /// The message uuids chunk `chunk` covers.
    pub fn covered(&self, chunk: usize) -> impl Iterator<Item = &str> {
        self.sections_of(chunk).iter().filter_map(Option::as_deref)
    }

    /// The row each section of `chunk` is: its message's, or for text
    /// that is no message's (a page's body), the document's own row.
    pub fn covered_rows(&self, chunk: usize) -> impl Iterator<Item = &str> {
        self.sections_of(chunk)
            .iter()
            .map(|uuid| uuid.as_deref().unwrap_or(&self.document_uuid))
    }

    fn sections_of(&self, chunk: usize) -> &[Option<String>] {
        let c = &self.chunks[chunk];
        let Some((_, sections)) = self.nodes.get(c.node as usize) else {
            return &[];
        };
        let from = usize::try_from(c.first_section).unwrap_or(0);
        let to = usize::try_from(c.last_section + 1).unwrap_or(0);
        sections
            .get(from..to.min(sections.len()))
            .unwrap_or_default()
    }

    /// The place in [`HeldDoc::nodes`] of node `uuid`, added with no
    /// sections when the keyword index does not hold it.
    fn node_at(&mut self, uuid: &str) -> Result<u32> {
        let at = match self.nodes.iter().position(|(u, _)| u == uuid) {
            Some(at) => at,
            None => {
                self.nodes.push((uuid.to_string(), Vec::new()));
                self.nodes.len() - 1
            }
        };
        Ok(u32::try_from(at)?)
    }
}

impl Held {
    fn new(dim: usize, docs: BTreeMap<String, Arc<HeldDoc>>, vectors: Arc<Mapped>) -> Held {
        let embedded: Vec<Arc<HeldDoc>> = docs
            .values()
            .filter(|d| !d.chunks.is_empty())
            .cloned()
            .collect();
        let mut order: Vec<Visit> =
            Vec::with_capacity(embedded.iter().map(|d| d.slots.len()).sum());
        for (doc, d) in embedded.iter().enumerate() {
            for (chunk, slot) in d.slots.iter().enumerate() {
                order.push(Visit {
                    slot: *slot,
                    doc: doc as u32,
                    chunk: chunk as u32,
                });
            }
        }
        order.sort_unstable_by_key(|v| (v.slot, v.doc, v.chunk));
        Held {
            dim,
            docs,
            vectors: Some(vectors),
            embedded,
            order,
        }
    }

    /// The documents with at least one chunk embedded.
    pub fn embedded(&self) -> impl Iterator<Item = &HeldDoc> {
        self.embedded.iter().map(Arc::as_ref)
    }

    /// How many chunks have a vector.
    pub fn chunks(&self) -> usize {
        self.order.len()
    }

    /// The vectors file's generation these slots are in.
    fn generation(&self) -> Option<i64> {
        self.vectors.as_ref().map(|m| m.at.generation)
    }

    fn values(&self) -> &[u16] {
        self.vectors.as_ref().map_or(&[], |m| m.values())
    }

    /// Chunk `chunk` of `doc`'s unit vector, in half precision
    /// ([`crate::half`]).
    pub fn vector(&self, doc: &HeldDoc, chunk: usize) -> &[u16] {
        let from = doc.slots[chunk] as usize * self.dim;
        &self.values()[from..from + self.dim]
    }

    /// Each embedded document's best chunk by its dot with `query`, with
    /// that dot, of the chunks `keep` keeps: `keep(doc)` is `None` to
    /// leave the document out, else a test of each of its chunks. The
    /// vectors are read in the order they lie in the file, once each, so
    /// a search reads the file front to back and the operating system's
    /// read-ahead serves it. Of a document's chunks that tie, the last
    /// wins.
    pub fn best_chunks<'a, F: Fn(usize) -> bool>(
        &'a self,
        query: &[f32],
        keep: impl Fn(&'a HeldDoc) -> Option<F>,
    ) -> Vec<(&'a Arc<HeldDoc>, f32, usize)> {
        let kept: Vec<Option<F>> = self.embedded.iter().map(|d| keep(d)).collect();
        let mut best: Vec<Option<(f32, u32)>> = vec![None; self.embedded.len()];
        let values = self.values();
        let dim = self.dim;
        let mut last: Option<(u32, f32)> = None;
        for v in &self.order {
            let Some(keeps) = &kept[v.doc as usize] else {
                continue;
            };
            if !keeps(v.chunk as usize) {
                continue;
            }
            let score = match last {
                Some((slot, score)) if slot == v.slot => score,
                _ => {
                    let from = v.slot as usize * dim;
                    let score = crate::half::dot(&values[from..from + dim], query);
                    last = Some((v.slot, score));
                    score
                }
            };
            let b = &mut best[v.doc as usize];
            let better = b.is_none_or(|(s, c)| {
                score.total_cmp(&s).then(v.chunk.cmp(&c)) == std::cmp::Ordering::Greater
            });
            if better {
                *b = Some((score, v.chunk));
            }
        }
        self.embedded
            .iter()
            .zip(best)
            .filter_map(|(d, b)| b.map(|(score, c)| (d, score, c as usize)))
            .collect()
    }

    /// Each embedded document's place in meaning: the mean of its chunks'
    /// unit vectors, scaled to unit length, laid end to end, with its id.
    pub fn document_vectors(&self) -> (Vec<String>, Vec<f32>) {
        let mut ids = Vec::new();
        let mut out = Vec::new();
        for doc in self.embedded() {
            let mut sum = vec![0f32; self.dim];
            for chunk in 0..doc.chunks.len() {
                for (s, x) in sum.iter_mut().zip(self.vector(doc, chunk)) {
                    *s += crate::half::to_f32(*x);
                }
            }
            if crate::half::unit(&mut sum) {
                ids.push(doc.document_uuid.clone());
                out.extend(sum);
            }
        }
        (ids, out)
    }
}

const DOCUMENTS_OF_SOURCE: Sql = sql!(
    "search_index.read.list_documents_of_source",
    "SELECT document_uuid, text_hash_blake3, text_version \
     FROM search_documents INDEXED BY search_documents_by_source WHERE source_id = ?"
);

/// What [`Reader::coverage_of`] reads: one source's documents, or every
/// one. Two statements, not `?1 IS NULL OR source_id = ?1`: that one
/// cannot use the index, and the holdings report asks once per source.
pub(crate) fn held_documents_sql(source_id: Option<&str>) -> Sql {
    match source_id {
        Some(_) => DOCUMENTS_OF_SOURCE,
        None => sql!(
            "search_index.read.list_every_document",
            "SELECT document_uuid, text_hash_blake3, text_version FROM search_documents"
        ),
    }
}

impl Reader {
    /// `None` until a keyword pass has started the index: no file, or no
    /// generation in it. Its tables are a part of the grid index's file,
    /// whose shape the caller checks (`search_index::open` in the grid's
    /// crate).
    /// A missing cache reads as one holding no vectors; one in another
    /// shape than this build's is refused, naming what brings it there.
    pub async fn open(index: &Path, cache: &Path) -> Result<Option<Reader>> {
        if !index.exists() {
            return Ok(None);
        }
        let index_pool = connect(index).await?;
        let started: Result<Option<i64>, sqlx::Error> = sql!(
            "search_index.read.find_generation_on_open",
            "SELECT generation FROM search_state WHERE id = 1"
        )
        .query_scalar()
        .fetch_optional(&index_pool)
        .await;
        match started {
            Ok(Some(_)) => {}
            other => {
                index_pool.close().await;
                return other
                    .map(|_| None)
                    .context("read the search index's generation");
            }
        }
        let cache_pool = if cache.exists() {
            let pool = connect(cache).await?;
            if let Err(e) = crate::cache::require(cache, &pool).await {
                pool.close().await;
                index_pool.close().await;
                return Err(e);
            }
            Some((pool, cache.to_path_buf()))
        } else {
            None
        };
        Ok(Some(Reader {
            index: index_pool,
            cache: cache_pool,
        }))
    }

    pub async fn close(self) {
        self.index.close().await;
        if let Some((cache, _)) = self.cache {
            cache.close().await;
        }
    }

    /// Whether any of `source_id`'s documents was drawn by another
    /// version of the drawing or the chunking than this build's: what the
    /// index step's `--prepare` run checks at each start, since a new
    /// version alone moves nothing the keyword pass reads.
    pub async fn drawn_by_another_version(&self, source_id: &str) -> Result<bool> {
        let other: Option<i64> = sql!(
            "search_index.read.find_doc_of_other_version",
            "SELECT 1 FROM search_documents \
              WHERE source_id = ?1 AND text_version != ?2 LIMIT 1"
        )
        .query_scalar()
        .bind(source_id)
        .bind(crate::text::INDEX_TEXT_VERSION)
        .fetch_optional(&self.index)
        .await
        .context("look for documents drawn by another version")?;
        Ok(other.is_some())
    }

    /// `document_uuid → key` for every document of `source_id` the keyword
    /// index holds: what its `embed` cuts into chunks.
    pub async fn documents_of(&self, source_id: &str) -> Result<BTreeMap<String, IndexKey>> {
        let rows: Vec<KeyRow> = DOCUMENTS_OF_SOURCE
            .query_as()
            .bind(source_id)
            .fetch_all(&self.index)
            .await
            .context("read the indexed documents")?;
        Ok(rows.into_iter().map(keyed).collect())
    }

    /// The documents of `source_id` with a node not marked embedded.
    pub async fn not_embedded(&self, source_id: &str) -> Result<Vec<String>> {
        sql!(
            "search_index.read.list_documents_not_embedded",
            "SELECT d.document_uuid \
               FROM search_documents d INDEXED BY search_documents_by_source \
              WHERE d.source_id = ? AND EXISTS (SELECT 1 FROM search_nodes n \
                    INDEXED BY search_nodes_not_embedded \
                    WHERE n.doc_id = d.doc_id AND n.embedded = 0)"
        )
        .query_scalar()
        .bind(source_id)
        .fetch_all(&self.index)
        .await
        .context("look for documents not embedded whole")
    }

    /// Whether `source_id`'s last keyword pass finished: until it does,
    /// a document the index lacks may be one the pass has not reached.
    pub async fn pass_finished(&self, source_id: &str) -> Result<bool> {
        let row: Option<i64> = sql!(
            "search_index.read.find_finished_pass",
            "SELECT 1 FROM search_sources WHERE source_id = ?"
        )
        .query_scalar()
        .bind(source_id)
        .fetch_optional(&self.index)
        .await
        .context("read whether the source's keyword pass finished")?;
        Ok(row.is_some())
    }

    /// How many documents the index holds, embedded or not.
    pub async fn documents(&self) -> Result<usize> {
        let n: i64 = sql!(
            "search_index.read.count_documents",
            "SELECT count(*) FROM search_documents"
        )
        .query_scalar()
        .fetch_one(&self.index)
        .await
        .context("count the indexed documents")?;
        Ok(usize::try_from(n)?)
    }

    /// Of `uuids`, the ones the index holds, each with whether it is
    /// embedded: cut from the rendering the index holds, and every one of
    /// its chunks with a vector under `model`.
    pub async fn states(&self, model: &str, uuids: &[String]) -> Result<HashMap<String, bool>> {
        let mut held: Vec<(String, IndexKey)> = Vec::new();
        for batch in uuids.chunks(BATCH) {
            let rows: Vec<KeyRow> = sql!(
                "search_index.read.read_document_hashes",
                "SELECT document_uuid, text_hash_blake3, text_version FROM search_documents \
                  WHERE document_uuid IN (SELECT value FROM json_each(?))"
            )
            .query_as()
            .bind(serde_json::to_string(batch)?)
            .fetch_all(&self.index)
            .await
            .context("read the documents")?;
            held.extend(rows.into_iter().map(keyed));
        }
        let asked: Vec<String> = held.iter().map(|(uuid, _)| uuid.clone()).collect();
        self.embedded(model, held, Some(&asked)).await
    }

    /// How many documents the index holds, and of them how many are
    /// embedded under `model` ([`Reader::states`]).
    pub async fn coverage(&self, model: &str) -> Result<(u64, u64)> {
        self.coverage_of(model, None).await
    }

    /// [`Reader::coverage`] of one source's documents, or every one.
    pub async fn coverage_of(&self, model: &str, source_id: Option<&str>) -> Result<(u64, u64)> {
        let mut query = held_documents_sql(source_id).query_as();
        if let Some(source_id) = source_id {
            query = query.bind(source_id);
        }
        let held: Vec<(String, IndexKey)> = query
            .fetch_all(&self.index)
            .await
            .context("read the documents")?
            .into_iter()
            .map(keyed)
            .collect();
        let documents = held.len() as u64;
        let embedded = match source_id {
            None => self.embedded(model, held, None).await?,
            Some(_) => {
                let asked: Vec<String> = held.iter().map(|(uuid, _)| uuid.clone()).collect();
                self.embedded(model, held, Some(&asked)).await?
            }
        };
        Ok((
            documents,
            embedded.values().filter(|ok| **ok).count() as u64,
        ))
    }

    /// Whether each of `held`, `(document_uuid, key)`, is embedded;
    /// `asked` narrows what is read of the cache.
    async fn embedded(
        &self,
        model: &str,
        held: Vec<(String, IndexKey)>,
        asked: Option<&[String]>,
    ) -> Result<HashMap<String, bool>> {
        let (filed, have) = match &self.cache {
            Some((cache, _)) => {
                let mut conn = cache.acquire().await?;
                let filed = crate::chunked::read_filed(&mut conn, model, asked).await?;
                let mut hashes: Vec<&str> = filed
                    .values()
                    .flat_map(|(_, chunks)| chunks.iter().map(|c| c.hash.as_str()))
                    .collect();
                hashes.sort_unstable();
                hashes.dedup();
                let have = vectors_held(&mut conn, model, &hashes).await?;
                (filed, have)
            }
            None => (BTreeMap::new(), HashSet::new()),
        };
        Ok(held
            .into_iter()
            .map(|(uuid, key)| {
                let embedded = filed.get(&uuid).is_some_and(|(cut_from, chunks)| {
                    *cut_from == key && chunks.iter().all(|c| have.contains(c.hash.as_str()))
                });
                (uuid, embedded)
            })
            .collect())
    }

    /// Raised by every write that changes what the index holds.
    pub async fn generation(&self) -> Result<i64> {
        sql!(
            "search_index.read.read_generation",
            "SELECT generation FROM search_state WHERE id = 1"
        )
        .query_scalar()
        .fetch_one(&self.index)
        .await
        .context("read the search index's generation")
    }

    /// Every chunk `model` has a vector for, with its document. A chunk the
    /// cache has no vector for yet is left out: it has not been embedded.
    pub async fn held(&self, model: &str) -> Result<Held> {
        self.held_after(model, None).await
    }

    /// [`Reader::held`], sharing each document of `before`, read earlier
    /// under `model`, that nothing it was built from has moved for
    /// ([`Held`]), and reading the others.
    pub async fn held_after(&self, model: &str, before: Option<&Held>) -> Result<Held> {
        let Some((cache, cache_path)) = &self.cache else {
            return Ok(Held::default());
        };
        let mut tries = 0;
        loop {
            // One snapshot of the cache: the slots a read uses and the
            // committed part of the file it maps are of one commit.
            let mut tx = cache.begin().await?;
            let held = self.held_in(&mut tx, cache_path, model, before).await;
            tx.rollback().await.ok();
            match held {
                Err(e) if e.downcast_ref::<GenerationGone>().is_some() && tries + 1 < TRIES => {
                    tries += 1;
                }
                held => return held,
            }
        }
    }

    /// Every picture `model` has a vector for, as [`Held`]: each document
    /// with a picture embedded, one chunk a picture, the chunk covering
    /// the picture's own row. A search scores them as it scores chunks.
    pub async fn held_images(&self, model: &str) -> Result<Held> {
        let Some((cache, cache_path)) = &self.cache else {
            return Ok(Held::default());
        };
        let mut tries = 0;
        loop {
            let mut tx = cache.begin().await?;
            let held = held_images_in(&mut tx, cache_path, model).await;
            tx.rollback().await.ok();
            match held {
                Err(e) if e.downcast_ref::<GenerationGone>().is_some() && tries + 1 < TRIES => {
                    tries += 1;
                }
                held => return held,
            }
        }
    }

    async fn held_in(
        &self,
        conn: &mut SqliteConnection,
        cache_path: &Path,
        model: &str,
        before: Option<&Held>,
    ) -> Result<Held> {
        let started = std::time::Instant::now();
        // Nothing embedded yet is the usual state until a sync turns
        // embedding on.
        let any: Option<i64> = sql!(
            "search_index.read.find_a_held_vector",
            "SELECT 1 FROM vectors WHERE model = ? AND slot IS NOT NULL LIMIT 1"
        )
        .query_scalar()
        .bind(model)
        .fetch_optional(&mut *conn)
        .await
        .context("look for a cached vector")?;
        let at = vector_file::read(&mut *conn, model).await?;
        let (Some(_), Some(at)) = (any, at) else {
            return Ok(Held::default());
        };
        let dim = at.dim;
        if before.is_some_and(|b| b.dim != 0 && b.dim != dim) {
            bail!(
                "cached vectors of {dim} dimensions, and {} held",
                before.map_or(0, |b| b.dim)
            );
        }
        // A document's slots are in its generation of the file alone.
        let before = before.filter(|b| b.generation() == Some(at.generation));
        let mapped = Arc::new(Mapped::open(cache_path, model, &at)?);
        let docs: Vec<DocRow> = sql!(
            "search_index.read.list_documents_with_ids",
            "SELECT doc_id, document_uuid, source_id, text_hash_blake3, text_version \
               FROM search_documents"
        )
        .query_as()
        .fetch_all(&self.index)
        .await
        .context("read the indexed documents")?;
        let cut = crate::chunked::read_cut(&mut *conn, model).await?;
        let unmoved = |row: &DocRow| {
            let d = before?.docs.get(&row.document_uuid)?;
            (d.source_id == row.source_id && d.key == row.key()).then_some(d)
        };
        let mut held: BTreeMap<String, Arc<HeldDoc>> = BTreeMap::new();
        let mut build: Vec<DocRow> = Vec::new();
        let mut waiting: Vec<(DocRow, &Arc<HeldDoc>)> = Vec::new();
        let mut listed = 0;
        for row in docs {
            if cut.get(&row.document_uuid) != Some(&row.key()) {
                continue;
            }
            listed += 1;
            match unmoved(&row) {
                Some(d) if d.missing.is_empty() => {
                    held.insert(row.document_uuid, d.clone());
                }
                Some(d) => waiting.push((row, d)),
                None => build.push(row),
            }
        }
        let kept = held.len();
        let asked: Vec<&str> = waiting
            .iter()
            .flat_map(|(_, d)| d.missing.iter().map(String::as_str))
            .collect();
        let arrived = vectors_held(&mut *conn, model, &asked).await?;
        for (row, d) in waiting {
            if d.missing.iter().any(|h| arrived.contains(h)) {
                build.push(row);
            } else {
                held.insert(row.document_uuid, d.clone());
            }
        }
        let built = build.len();
        let whole = built * 2 >= listed;
        for doc in self
            .build(&mut *conn, model, &mapped, &build, whole)
            .await?
        {
            held.insert(doc.document_uuid.clone(), Arc::new(doc));
        }
        let held = Held::new(dim, held, mapped);
        tracing::info!(
            kept,
            built,
            whole,
            generation = at.generation,
            chunks = held.chunks(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "read the held vectors"
        );
        Ok(held)
    }

    /// `docs` as [`HeldDoc`]s: their sections from the index, their chunks
    /// and each chunk's slot from the cache. For most of the library
    /// (`whole`) the slots are read in one pass in key order; for a few,
    /// by key.
    async fn build(
        &self,
        conn: &mut SqliteConnection,
        model: &str,
        mapped: &Mapped,
        rows: &[DocRow],
        whole: bool,
    ) -> Result<Vec<HeldDoc>> {
        let refs: Vec<&DocRow> = rows.iter().collect();
        let mut sections_of = self.sections_of(&refs, whole).await?;
        let mut filed = if whole {
            crate::chunked::read_filed(&mut *conn, model, None).await?
        } else {
            let uuids: Vec<String> = rows.iter().map(|r| r.document_uuid.clone()).collect();
            crate::chunked::read_filed(&mut *conn, model, Some(&uuids)).await?
        };
        let mut building: Vec<Building> = Vec::with_capacity(rows.len());
        let mut filed_of: Vec<Vec<crate::FiledChunk>> = Vec::with_capacity(rows.len());
        for row in rows {
            let Some((_, chunks)) = filed.remove(&row.document_uuid) else {
                continue;
            };
            building.push(Building {
                doc: HeldDoc {
                    document_uuid: row.document_uuid.clone(),
                    source_id: row.source_id.clone(),
                    nodes: sections_of.remove(&row.doc_id).unwrap_or_default(),
                    chunks: Vec::new(),
                    slots: Vec::new(),
                    key: row.key(),
                    missing: Vec::new(),
                },
                found: vec![Found::Not; chunks.len()],
            });
            filed_of.push(chunks);
        }
        drop(filed);
        let mut wanted: Vec<(&str, u32, u32)> = Vec::new();
        for (d, chunks) in filed_of.iter().enumerate() {
            for (c, chunk) in chunks.iter().enumerate() {
                wanted.push((chunk.hash.as_str(), u32::try_from(d)?, u32::try_from(c)?));
            }
        }
        wanted.sort_unstable();
        let committed = mapped.at.slots;
        let mut take = |hash: &str, slot: Option<i64>| -> Result<()> {
            let from = wanted.partition_point(|(h, ..)| *h < hash);
            let to = from + wanted[from..].partition_point(|(h, ..)| *h == hash);
            let found = match slot {
                None => Found::Zero,
                Some(s) if u64::try_from(s).is_ok_and(|s| s < committed) => Found::In(s as u32),
                Some(s) => {
                    bail!("the inference cache names slot {s}, past the {committed} committed")
                }
            };
            for (_, d, c) in &wanted[from..to] {
                building[*d as usize].found[*c as usize] = found;
            }
            Ok(())
        };
        if whole {
            scan_slots(&mut *conn, model, &mut take).await?;
        } else {
            let mut hashes: Vec<&str> = wanted.iter().map(|(h, ..)| *h).collect();
            hashes.dedup();
            slots_by_key(&mut *conn, model, &hashes, &mut take).await?;
        }
        building
            .into_iter()
            .zip(filed_of)
            .map(|(b, filed)| b.finish(filed))
            .collect()
    }

    /// Each of `docs`' nodes with its sections' message uuids, nodes by
    /// uuid and sections in order: for most of the index (`whole`) read in
    /// one pass, for a few by key.
    async fn sections_of(
        &self,
        docs: &[&DocRow],
        whole: bool,
    ) -> Result<HashMap<i64, Vec<NodeSections>>> {
        let ids: HashSet<i64> = docs.iter().map(|r| r.doc_id).collect();
        let mut out: HashMap<i64, Vec<NodeSections>> = HashMap::new();
        let mut add = |rows: Vec<(i64, String, Option<String>)>| {
            for (doc, node, uuid) in rows.into_iter().filter(|(doc, ..)| ids.contains(doc)) {
                let nodes = out.entry(doc).or_default();
                match nodes.last_mut() {
                    Some((last, sections)) if *last == node => sections.push(uuid),
                    _ => nodes.push((node, vec![uuid])),
                }
            }
        };
        if whole {
            add(sql!(
                "search_index.read.list_all_sections",
                "SELECT n.doc_id, n.uuid, s.uuid FROM search_nodes n \
                   JOIN search_sections s ON s.node_id = n.node_id \
                  ORDER BY n.doc_id, n.uuid, s.part"
            )
            .query_as()
            .fetch_all(&self.index)
            .await
            .context("read the indexed sections")?);
        } else {
            let ids: Vec<i64> = ids.iter().copied().collect();
            for batch in ids.chunks(BATCH) {
                add(sql!(
                    "search_index.read.list_sections_of_documents",
                    "SELECT n.doc_id, n.uuid, s.uuid FROM search_nodes n \
                       JOIN search_sections s ON s.node_id = n.node_id \
                      WHERE n.doc_id IN (SELECT value FROM json_each(?)) \
                      ORDER BY n.doc_id, n.uuid, s.part"
                )
                .query_as()
                .bind(serde_json::to_string(batch)?)
                .fetch_all(&self.index)
                .await
                .context("read the indexed sections")?);
            }
        }
        Ok(out)
    }
}

/// [`Reader::held_images`] in one snapshot of the cache.
async fn held_images_in(
    conn: &mut SqliteConnection,
    cache_path: &Path,
    model: &str,
) -> Result<Held> {
    let Some(at) = vector_file::read(&mut *conn, model).await? else {
        return Ok(Held::default());
    };
    let rows: Vec<(String, String, String, i64)> = sql!(
        "search_index.read.list_embedded_images",
        "SELECT i.document_uuid, i.source_id, i.node_uuid, v.slot \
           FROM search_images i JOIN vectors v ON v.model = i.model AND v.hash = i.hash \
          WHERE i.model = ? AND v.slot IS NOT NULL \
          ORDER BY i.document_uuid, i.node_uuid"
    )
    .query_as()
    .bind(model)
    .fetch_all(&mut *conn)
    .await
    .context("read the embedded images")?;
    let committed = at.slots;
    let mut docs: BTreeMap<String, HeldDoc> = BTreeMap::new();
    for (document_uuid, source_id, node_uuid, slot) in rows {
        let slot = match u32::try_from(slot) {
            Ok(s) if u64::from(s) < committed => s,
            _ => bail!("the inference cache names slot {slot}, past the {committed} committed"),
        };
        let doc = docs
            .entry(document_uuid.clone())
            .or_insert_with(|| HeldDoc {
                document_uuid,
                source_id,
                nodes: Vec::new(),
                chunks: Vec::new(),
                slots: Vec::new(),
                key: IndexKey::default(),
                missing: Vec::new(),
            });
        let at = u32::try_from(doc.nodes.len())?;
        doc.nodes.push((node_uuid.clone(), vec![Some(node_uuid)]));
        doc.chunks.push(HeldChunk {
            node: at,
            start: 0,
            end: 0,
            first_section: 0,
            last_section: 0,
        });
        doc.slots.push(slot);
    }
    if docs.is_empty() {
        return Ok(Held::default());
    }
    let mapped = Arc::new(Mapped::open(cache_path, model, &at)?);
    let docs = docs.into_iter().map(|(k, d)| (k, Arc::new(d))).collect();
    Ok(Held::new(at.dim, docs, mapped))
}

/// Whether a chunk's vector was found, and where: a vector of zeros is
/// near no query and is held in no slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Not,
    In(u32),
    Zero,
}

/// A document being built: what was found of each filed chunk.
struct Building {
    doc: HeldDoc,
    found: Vec<Found>,
}

impl Building {
    /// The document with the chunks whose vector was found in a slot, in
    /// order; the others' hashes are what it waits for.
    fn finish(self, filed: Vec<crate::FiledChunk>) -> Result<HeldDoc> {
        let Building { mut doc, found } = self;
        for (crate::FiledChunk { node, chunk, hash }, found) in filed.into_iter().zip(found) {
            match found {
                Found::Not => doc.missing.push(hash),
                Found::Zero => {}
                Found::In(slot) => {
                    doc.slots.push(slot);
                    let node = doc.node_at(&node)?;
                    doc.chunks.push(HeldChunk {
                        node,
                        start: i64::try_from(chunk.start)?,
                        end: i64::try_from(chunk.end)?,
                        first_section: i64::try_from(chunk.first_section)?,
                        last_section: i64::try_from(chunk.last_section)?,
                    });
                }
            }
        }
        doc.slots.shrink_to_fit();
        doc.chunks.shrink_to_fit();
        Ok(doc)
    }
}

/// Which of `hashes` the cache has a vector for under `model`.
async fn vectors_held(
    conn: &mut SqliteConnection,
    model: &str,
    hashes: &[&str],
) -> Result<HashSet<String>> {
    let mut out = HashSet::with_capacity(hashes.len());
    for batch in hashes.chunks(BATCH) {
        let rows: Vec<String> = sql!(
            "search_index.read.list_held_vectors",
            "SELECT hash FROM vectors WHERE model = ? \
               AND hash IN (SELECT value FROM json_each(?))"
        )
        .query_scalar()
        .bind(model)
        .bind(serde_json::to_string(batch)?)
        .fetch_all(&mut *conn)
        .await
        .context("look up the cached vectors")?;
        out.extend(rows);
    }
    Ok(out)
}

/// How many rows one page of [`scan_slots`] reads.
pub const SCAN_PAGE: i64 = 16_384;

/// One page of a model's slots after a hash, in key order: a range of
/// the primary key, read leaf by leaf.
pub const SCAN_SQL: Sql = sql!(
    "search_index.read.page_slots_of_model",
    "SELECT hash, slot FROM vectors WHERE model = ? AND hash > ? \
                             ORDER BY hash LIMIT ?"
);

/// Every slot the cache names under `model`, handed to `take` in key
/// order a page at a time: one pass over the table's leaves.
async fn scan_slots(
    conn: &mut SqliteConnection,
    model: &str,
    take: &mut impl FnMut(&str, Option<i64>) -> Result<()>,
) -> Result<()> {
    let mut after = String::new();
    loop {
        let rows: Vec<(String, Option<i64>)> = SCAN_SQL
            .query_as()
            .bind(model)
            .bind(&after)
            .bind(SCAN_PAGE)
            .fetch_all(&mut *conn)
            .await
            .context("read the cached slots")?;
        let Some((last, _)) = rows.last() else {
            return Ok(());
        };
        after = last.clone();
        for (hash, slot) in &rows {
            take(hash, *slot)?;
        }
    }
}

/// The slots of `hashes` the cache names under `model`, handed to `take`.
async fn slots_by_key(
    conn: &mut SqliteConnection,
    model: &str,
    hashes: &[&str],
    take: &mut impl FnMut(&str, Option<i64>) -> Result<()>,
) -> Result<()> {
    for batch in hashes.chunks(BATCH) {
        let rows: Vec<(String, Option<i64>)> = sql!(
            "search_index.read.fetch_slots_by_hash",
            "SELECT hash, slot FROM vectors WHERE model = ? \
               AND hash IN (SELECT value FROM json_each(?))"
        )
        .query_as()
        .bind(model)
        .bind(serde_json::to_string(batch)?)
        .fetch_all(&mut *conn)
        .await
        .context("read the cached slots")?;
        for (hash, slot) in &rows {
            take(hash, *slot)?;
        }
    }
    Ok(())
}

/// A document the keyword index holds, as a reader builds it.
#[derive(Debug, Clone, sqlx::FromRow)]
struct DocRow {
    doc_id: i64,
    document_uuid: String,
    source_id: String,
    text_hash_blake3: String,
    text_version: u32,
}

impl DocRow {
    fn key(&self) -> IndexKey {
        IndexKey {
            text_hash_blake3: self.text_hash_blake3.clone(),
            text_version: self.text_version,
        }
    }
}

/// `(document_uuid, text_hash_blake3, text_version)`.
type KeyRow = (String, String, u32);

/// A [`KeyRow`] as the uuid and its key.
fn keyed((uuid, text_hash_blake3, text_version): KeyRow) -> (String, IndexKey) {
    (
        uuid,
        IndexKey {
            text_hash_blake3,
            text_version,
        },
    )
}

/// A page being matched: each term's best piece score so far, and which
/// of the terms each piece holds, a bit per term.
#[derive(Clone)]
struct Page {
    document_uuid: String,
    best: Vec<f64>,
    holds: HashMap<i64, (Option<String>, u64)>,
}

/// A document a words search found, at its best message.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageHit {
    pub document_uuid: String,
    pub score: f64,
    /// The item the message is, `None` for a piece that is no item's.
    pub uuid: Option<String>,
}

/// What a search's filters keep of one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// The document's own row and no other: all of it.
    Whole,
    /// Only these rows, by uuid. A piece that is no message's (a page's
    /// body) is the document's own row.
    Sections(HashSet<String>),
}

/// What a search's filters keep, by document: one not here is left out.
pub type KeptDocuments = HashMap<String, Kept>;

/// Words as the two FTS5 queries each statement asks: in a piece's own
/// words, and in its document's own row's, which are the title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordsQuery {
    pub anywhere: String,
    pub title: String,
}

impl WordsQuery {
    /// A piece holding every one of `terms`, each an FTS5 phrase or group
    /// as typed, in its title, its body or its context (its document's
    /// title and the names above it), and at least one of them in its own
    /// title or body: a piece found by its context alone is the place
    /// above it that the words name, which is found by its own title.
    /// One term is asked of the piece's own words alone. `None` with no
    /// term.
    pub fn every(terms: &[String]) -> Option<WordsQuery> {
        let ask = |own: &str, with_context: &str| match terms {
            [] => None,
            [one] => Some(format!("{{{own}}} : ({one})")),
            _ => Some(format!(
                "{{{with_context}}} : ({}) AND {{{own}}} : ({})",
                terms.join(" AND "),
                terms.join(" OR ")
            )),
        };
        Some(WordsQuery {
            anywhere: ask("title body", "title body context")?,
            title: ask("title", "title context")?,
        })
    }

    /// One term of a page's, which may be in any of its pieces' context;
    /// [`WordsQuery::any_own`] then asks that one of the page's terms is
    /// in its own words.
    fn with_context(term: &str) -> WordsQuery {
        WordsQuery {
            anywhere: format!("{{title body context}} : ({term})"),
            title: format!("{{title context}} : ({term})"),
        }
    }

    /// A piece holding any of `terms` in its own title or body.
    fn any_own(terms: &[String]) -> WordsQuery {
        let any = terms.join(" OR ");
        WordsQuery {
            anywhere: format!("{{title body}} : ({any})"),
            title: format!("{{title}} : ({any})"),
        }
    }
}

/// A piece holding a [`WordsQuery`], of those a search keeps.
struct Piece {
    doc_id: i64,
    document_uuid: String,
    section_id: i64,
    /// The row it is found on: its message, or `None` for the document's own.
    uuid: Option<String>,
    /// The document's title says it, for the rows kept of it.
    titled: bool,
    score: f64,
}

impl Piece {
    /// A document opens on a message that says the words, and only where
    /// none does on what its title says them for.
    fn opens_before(&self, other: &Piece) -> bool {
        (!self.titled, self.score) > (!other.titled, other.score)
    }
}

/// The row a match is kept on, `None` when the filters drop it. The index
/// files a title with its document's first message, so a match by the title
/// alone (`titled`) is the document's where that message is dropped: a
/// subject is every email's in the thread.
fn kept_on(
    kept: Option<&KeptDocuments>,
    document: &str,
    uuid: Option<String>,
    titled: bool,
) -> Option<Option<String>> {
    let rows = match kept.map(|k| k.get(document)) {
        Some(None) => return None,
        None | Some(Some(Kept::Whole)) => return (!titled).then_some(uuid),
        Some(Some(Kept::Sections(rows))) => rows,
    };
    let here = rows.contains(uuid.as_deref().unwrap_or(document));
    match titled {
        false => here.then_some(uuid),
        true => (!here).then_some(None),
    }
}

/// Which documents a statement looks for words in.
#[derive(Clone, Copy)]
enum Among<'a> {
    Every,
    /// The pages: documents that are no conversation.
    Pages,
    /// These pages, by `doc_id`.
    ThesePages(&'a [i64]),
}

impl Reader {
    /// The documents whose best message `kept` keeps holds `query`,
    /// of `sources` (all when `None`), best first by that message's
    /// BM25, each with that message. Every one of them: a list cut to its
    /// best would lose the newest, once sorted by date.
    pub async fn words(
        &self,
        query: &WordsQuery,
        sources: Option<&[String]>,
        kept: Option<&KeptDocuments>,
    ) -> Result<Vec<MessageHit>> {
        let mut best: HashMap<i64, Piece> = HashMap::new();
        self.each_piece(query, sources, kept, Among::Every, |piece| {
            match best.entry(piece.doc_id) {
                Entry::Occupied(mut held) => {
                    let score = held.get().score.max(piece.score);
                    if piece.opens_before(held.get()) {
                        held.insert(piece);
                    }
                    held.get_mut().score = score;
                }
                Entry::Vacant(free) => {
                    free.insert(piece);
                }
            }
        })
        .await?;
        let hits = best.into_values().map(|p| MessageHit {
            document_uuid: p.document_uuid,
            score: p.score,
            uuid: p.uuid,
        });
        Ok(best_first(hits.collect()))
    }

    /// Pages (documents that are no conversation) holding every one of
    /// `terms`, each an FTS5 phrase or group as typed, somewhere among the
    /// pieces `kept` keeps, of `sources` (all when `None`): a page's pieces
    /// are parts of one thing, where a conversation's messages are each
    /// said on their own. A term may be in the pieces' context, as long as
    /// one of them is in the page's own words ([`WordsQuery::every`]).
    /// Best first by the sum of each term's best piece's BM25, each landing
    /// on the piece holding the most of the terms, an item before the text
    /// above them.
    pub async fn page_words(
        &self,
        terms: &[String],
        sources: Option<&[String]>,
        kept: Option<&KeptDocuments>,
    ) -> Result<Vec<MessageHit>> {
        let mut pages: HashMap<i64, Page> = HashMap::new();
        for (i, term) in terms.iter().enumerate() {
            let term = WordsQuery::with_context(term);
            let candidates: Vec<i64> = pages.keys().copied().collect();
            let among = match i {
                0 => Among::Pages,
                _ => Among::ThesePages(&candidates),
            };
            let mut next: HashMap<i64, Page> = HashMap::new();
            self.each_piece(&term, sources, kept, among, |piece| {
                let page = match pages.get(&piece.doc_id) {
                    Some(held) if i > 0 => next.entry(piece.doc_id).or_insert_with(|| held.clone()),
                    None if i == 0 => next.entry(piece.doc_id).or_insert_with(|| Page {
                        document_uuid: piece.document_uuid,
                        best: Vec::new(),
                        holds: HashMap::new(),
                    }),
                    _ => return,
                };
                if page.best.len() == i {
                    page.best.push(piece.score);
                } else if let Some(b) = page.best.get_mut(i) {
                    *b = b.max(piece.score);
                }
                page.holds
                    .entry(piece.section_id)
                    .or_insert((piece.uuid, 0))
                    .1 |= 1u64 << i.min(63);
            })
            .await?;
            pages = next;
            if pages.is_empty() {
                return Ok(Vec::new());
            }
        }
        let candidates: Vec<i64> = pages.keys().copied().collect();
        let mut own: HashSet<i64> = HashSet::new();
        let among = Among::ThesePages(&candidates);
        self.each_piece(&WordsQuery::any_own(terms), sources, kept, among, |piece| {
            own.insert(piece.doc_id);
        })
        .await?;
        pages.retain(|doc_id, _| own.contains(doc_id));
        let hits = pages
            .into_values()
            .map(|p| {
                let landing = p
                    .holds
                    .iter()
                    .max_by_key(|(section, (uuid, held))| {
                        (
                            held.count_ones(),
                            uuid.is_some(),
                            std::cmp::Reverse(**section),
                        )
                    })
                    .and_then(|(_, (uuid, _))| uuid.clone());
                MessageHit {
                    document_uuid: p.document_uuid,
                    score: p.best.iter().sum(),
                    uuid: landing,
                }
            })
            .collect();
        Ok(best_first(hits))
    }

    /// Hands `each` every piece holding `query` that `kept` keeps. What is
    /// kept is looked up here, not bound: a wide date range keeps a million
    /// rows, and SQLite took twenty seconds to read their ids as JSON. A
    /// document's pieces come as one row: a common word is in half a million
    /// pieces, and handing those over one at a time took twice as long as
    /// finding them.
    async fn each_piece(
        &self,
        query: &WordsQuery,
        sources: Option<&[String]>,
        kept: Option<&KeptDocuments>,
        among: Among<'_>,
        mut each: impl FnMut(Piece),
    ) -> Result<()> {
        let these = match among {
            Among::ThesePages(ids) => Some(ids),
            Among::Every | Among::Pages => None,
        };
        let mut rows = sql!(
            "search_index.read.list_matches_by_document",
            "WITH m AS MATERIALIZED ( \
                 SELECT rowid AS section_id, 0 AS titled, -bm25(search_fts, 2.0, 1.0, 0.3) AS score \
                   FROM search_fts WHERE search_fts MATCH ?1 \
                 UNION ALL \
                 SELECT rowid, 1, -bm25(search_fts, 2.0, 1.0, 0.3) \
                   FROM search_fts WHERE ?3 AND search_fts MATCH ?2) \
             SELECT d.doc_id, d.document_uuid, \
                    json_group_array(json_array(s.section_id, s.uuid, m.titled, m.score)) \
               FROM m JOIN search_sections s ON s.section_id = m.section_id \
               JOIN search_nodes n ON n.node_id = s.node_id \
               JOIN search_documents d ON d.doc_id = n.doc_id \
              WHERE (NOT ?4 OR d.source_id IN (SELECT value FROM json_each(?5))) \
                AND (NOT ?6 OR d.conversation = 0) \
                AND (NOT ?7 OR d.doc_id IN (SELECT value FROM json_each(?8))) \
              GROUP BY d.doc_id"
        )
        .query_as::<(i64, String, String)>()
        .bind(&query.anywhere)
        .bind(&query.title)
        .bind(kept.is_some())
        .bind(sources.is_some())
        .bind(serde_json::to_string(&sources.unwrap_or_default())?)
        .bind(!matches!(among, Among::Every))
        .bind(these.is_some())
        .bind(serde_json::to_string(&these.unwrap_or_default())?)
        .fetch(&self.index);
        while let Some((doc_id, document_uuid, pieces)) = rows
            .try_next()
            .await
            .with_context(|| format!("match {query:?} in the search index"))?
        {
            let pieces: Vec<(i64, Option<String>, u8, f64)> =
                serde_json::from_str(&pieces).context("read a document's matches")?;
            for (section_id, uuid, titled, score) in pieces {
                if let Some(uuid) = kept_on(kept, &document_uuid, uuid, titled == 1) {
                    each(Piece {
                        doc_id,
                        document_uuid: document_uuid.clone(),
                        section_id,
                        uuid,
                        titled: titled == 1,
                        score,
                    });
                }
            }
        }
        Ok(())
    }
}

fn best_first(mut hits: Vec<MessageHit>) -> Vec<MessageHit> {
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.document_uuid.cmp(&b.document_uuid))
    });
    hits
}

pub(crate) async fn connect(path: &Path) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(datalib_runtime::plain_sqlite::uri(path))
        .read_only(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await
        .with_context(|| format!("open {} to read", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::test_sql;

    async fn set(path: &Path, key: &str, value: &str) {
        let pool = connect_writable(path).await;
        test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = ?")
            .query()
            .bind(value)
            .bind(key)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    async fn connect_writable(path: &Path) -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap()
    }

    /// A reader opens the cache only in this build's shape: before the
    /// index is started there is nothing to read, and a cache in another
    /// shape is refused, naming what to run, where it was read around (a
    /// missing table read as none, a missing index left to the planner).
    #[tokio::test]
    async fn a_reader_refuses_a_cache_in_another_shape() {
        let dir = tempfile::tempdir().unwrap();
        let (index, cache) = (
            dir.path().join("db.sqlite"),
            dir.path().join("cache.sqlite"),
        );
        assert!(Reader::open(&index, &cache).await.unwrap().is_none());
        crate::store::Index::open(&index)
            .await
            .unwrap()
            .close()
            .await;
        crate::cache::InferenceCache::open(&cache)
            .await
            .unwrap()
            .close()
            .await;
        Reader::open(&index, &cache)
            .await
            .unwrap()
            .expect("written")
            .close()
            .await;

        set(&cache, "index_hash", "fewer").await;
        let e = Reader::open(&index, &cache).await.err().expect("refused");
        let refused = datalib_store_meta::other_shape(&e).expect("for its shape");
        assert_eq!(refused.step.as_deref(), Some(crate::cache::CACHE_STEP));
        crate::cache::InferenceCache::open(&cache)
            .await
            .unwrap()
            .close()
            .await;
        assert!(
            Reader::open(&index, &cache).await.is_ok(),
            "its writer makes the index"
        );
    }
}
