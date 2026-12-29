//! What a search reads: the messages one term matches, and every chunk's
//! vector with the messages it covers. Read-only, from files a step may
//! be writing; each read is one snapshot of each. A document's chunks
//! count only when they were cut from the rendering the keyword index
//! holds: a chunk names its node, and the node's sections are in it.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::bm25::{self, WordCounts};
use crate::vector_file::{self, GenerationGone, Mapped};
use crate::IndexKey;
use anyhow::{bail, Context, Result};
use datalib_sql::{sql, Sql};
use futures::TryStreamExt;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqlitePool, SqlitePoolOptions};

/// How many hashes go into one statement's bound JSON array.
const BATCH: usize = 10_000;

/// How many documents' pieces and chunks are read together to build them.
const BUILT_AT_ONCE: usize = 500;

/// How many times a read starts again when a compaction replaced the
/// vectors file between reading its generation and opening it.
const TRIES: usize = 3;

pub struct Reader {
    index: SqlitePool,
    cache: Option<(SqlitePool, PathBuf)>,
    /// The index's generation as it was opened, which `counts` are of.
    generation: i64,
    counts: WordCounts,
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
    /// The uuid of each of its pieces, in order; the document's own for
    /// text that is no message's.
    pub pieces: Uuids,
    /// Its chunks that have a vector.
    pub chunks: Vec<HeldChunk>,
    /// The slot of each chunk's vector, by its place in `chunks`.
    slots: Vec<u32>,
    key: IndexKey,
    /// The hashes of its chunks the cache had no vector for.
    missing: Vec<String>,
}

/// Uuids end to end in one string. A library holds over a million pieces,
/// and a `String` each doubles what their text takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Uuids {
    text: String,
    /// Where each ends in `text`.
    ends: Vec<u32>,
}

impl Uuids {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    pub fn get(&self, at: usize) -> Option<&str> {
        let end = *self.ends.get(at)? as usize;
        let start = match at.checked_sub(1) {
            Some(before) => self.ends[before] as usize,
            None => 0,
        };
        self.text.get(start..end)
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.range(0..self.len())
    }

    /// Those at the places in `at` there are.
    fn range(&self, at: std::ops::Range<usize>) -> impl Iterator<Item = &str> {
        at.map_while(|i| self.get(i))
    }

    fn push(&mut self, uuid: &str) -> Result<()> {
        self.text.push_str(uuid);
        self.ends.push(u32::try_from(self.text.len())?);
        Ok(())
    }

    /// `uuids`, in no more room than they take.
    fn of<'a>(uuids: impl Iterator<Item = &'a str>) -> Result<Uuids> {
        let mut out = Uuids::default();
        for uuid in uuids {
            out.push(uuid)?;
        }
        out.text.shrink_to_fit();
        out.ends.shrink_to_fit();
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldChunk {
    /// The place in [`HeldDoc::pieces`] of the piece its node starts at
    /// ([`crate::IndexNode`]); `None` for the document's own node, which
    /// starts at the first.
    pub node: Option<u32>,
    pub start: u32,
    pub end: u32,
    pub first_section: u32,
    pub last_section: u32,
}

/// A chunk a search found and where its text is: what the render store
/// draws again to quote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passage {
    /// The rendering and drawing it was cut from: its bytes are no place in
    /// any other. `None` where the reader checks the words it gets instead.
    pub key: Option<IndexKey>,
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
        let node = match c.node {
            Some(at) => self.pieces.get(at as usize)?,
            None => &self.document_uuid,
        };
        Some(Passage {
            key: Some(self.key.clone()),
            node: node.to_string(),
            chunk: crate::chunk::Chunk {
                start: c.start as usize,
                end: c.end as usize,
                first_section: c.first_section as usize,
                last_section: c.last_section as usize,
            },
        })
    }

    /// The message uuids chunk `chunk` covers.
    pub fn covered(&self, chunk: usize) -> impl Iterator<Item = &str> {
        self.covered_rows(chunk)
            .filter(|uuid| *uuid != self.document_uuid)
    }

    /// The row each section of `chunk` is: its message's, or for text
    /// that is no message's (a page's body), the document's own row.
    pub fn covered_rows(&self, chunk: usize) -> impl Iterator<Item = &str> {
        let c = &self.chunks[chunk];
        let start = c.node.map_or(0, |at| at as usize);
        let from = start + c.first_section as usize;
        let to = start + c.last_section as usize + 1;
        self.pieces.range(from..to)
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
        let generation = match started {
            Ok(Some(generation)) => generation,
            other => {
                index_pool.close().await;
                return other
                    .map(|_| None)
                    .context("read the search index's generation");
            }
        };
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
            generation,
            counts: WordCounts::default(),
        }))
    }

    /// Counting words into `counts`, and not again those counted there.
    pub fn counting_in(self, counts: &WordCounts) -> Reader {
        Reader {
            counts: counts.clone(),
            ..self
        }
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
            "SELECT 1 FROM search_documents INDEXED BY search_documents_by_source \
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

    /// The documents of `source_id` with a piece not marked embedded, each
    /// with the key it was filed with.
    pub async fn not_embedded(&self, source_id: &str) -> Result<BTreeMap<String, IndexKey>> {
        let rows: Vec<(String, String, u32)> = sql!(
            "search_index.read.list_documents_not_embedded",
            "SELECT d.document_uuid, d.text_hash_blake3, d.text_version \
               FROM search_documents d INDEXED BY search_documents_by_source \
              WHERE d.source_id = ? AND EXISTS (SELECT 1 FROM search_nodes n \
                    INDEXED BY search_nodes_not_embedded \
                    WHERE n.doc_id = d.doc_id AND n.embedded = 0 AND n.order_key IS NOT NULL)"
        )
        .query_as()
        .bind(source_id)
        .fetch_all(&self.index)
        .await
        .context("look for documents not embedded whole")?;
        Ok(rows.into_iter().map(keyed).collect())
    }

    /// The names `source_id` was drawn with.
    pub async fn names(&self, source_id: &str) -> Result<crate::Names> {
        crate::names_of(&self.index, source_id).await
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
            let held = held_in(&self.index, &mut tx, cache_path, model, before).await;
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
}

/// [`Reader::held_after`] in one snapshot of the cache.
async fn held_in(
    index: &SqlitePool,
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
    let cut = crate::chunked::read_cut(&mut *conn, model).await?;
    // One snapshot of the index: a document's pieces are read after it is
    // listed, and must be of the rendering listed. It ends before the long
    // read of the cache, since the index cannot check its log point past an
    // open one.
    let mut index = index.begin().await?;
    let docs: Vec<DocRow> = sql!(
        "search_index.read.list_documents_with_ids",
        "SELECT doc_id, document_uuid, source_id, text_hash_blake3, text_version \
           FROM search_documents"
    )
    .query_as()
    .fetch_all(&mut *index)
    .await
    .context("read the indexed documents")?;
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
    drop(cut);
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
    let build = with_pieces(&mut index, build).await?;
    index.rollback().await.context("let the index go")?;
    for doc in build_docs(&mut *conn, model, &mapped, build, whole).await? {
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

/// `rows` as [`HeldDoc`]s: their chunks and each chunk's slot from the
/// cache. The text rows of a large library come to several times what is
/// kept of them, so they are read for [`BUILT_AT_ONCE`] documents at a time
/// and let go. For most of the library (`whole`) the slots are read in one
/// pass in key order; for a few, by key.
async fn build_docs(
    conn: &mut SqliteConnection,
    model: &str,
    mapped: &Mapped,
    mut rows: Vec<(DocRow, Uuids)>,
    whole: bool,
) -> Result<Vec<HeldDoc>> {
    let mut building: Vec<Building> = Vec::with_capacity(rows.len());
    // About a chunk a piece.
    let mut wanted: Vec<Wanted> = Vec::with_capacity(rows.iter().map(|(_, p)| p.len()).sum());
    while !rows.is_empty() {
        let batch = rows.split_off(rows.len().saturating_sub(BUILT_AT_ONCE));
        let uuids: Vec<String> = batch.iter().map(|(r, _)| r.document_uuid.clone()).collect();
        let mut filed = crate::chunked::read_filed(&mut *conn, model, Some(&uuids)).await?;
        for (row, pieces) in batch {
            let Some((_, chunks)) = filed.remove(&row.document_uuid) else {
                continue;
            };
            let doc = u32::try_from(building.len())?;
            for (chunk, c) in chunks.iter().enumerate() {
                wanted.push(Wanted {
                    hash: hash_bytes(&c.hash)?,
                    doc,
                    chunk: u32::try_from(chunk)?,
                });
            }
            building.push(Building::new(row, pieces, chunks)?);
        }
    }
    drop(rows);
    wanted.sort_unstable();
    let committed = mapped.at.slots;
    let mut take = |hash: &str, slot: Option<i64>| -> Result<()> {
        let hash = hash_bytes(hash)?;
        let from = wanted.partition_point(|w| w.hash < hash);
        let to = from + wanted[from..].partition_point(|w| w.hash == hash);
        let found = match slot {
            None => Found::Zero,
            Some(s) if u64::try_from(s).is_ok_and(|s| s < committed) => Found::In(s as u32),
            Some(s) => {
                bail!("the inference cache names slot {s}, past the {committed} committed")
            }
        };
        for w in &wanted[from..to] {
            building[w.doc as usize].found[w.chunk as usize] = found;
        }
        Ok(())
    };
    if whole {
        scan_slots(&mut *conn, model, &mut take).await?;
    } else {
        let mut hashes: Vec<[u8; 32]> = wanted.iter().map(|w| w.hash).collect();
        hashes.dedup();
        slots_by_key(&mut *conn, model, &hashes, &mut take).await?;
    }
    for w in &wanted {
        let b = &mut building[w.doc as usize];
        if b.found[w.chunk as usize] == Found::Not {
            b.doc.missing.push(hash_hex(&w.hash));
        }
    }
    drop(wanted);
    Ok(building.into_iter().map(Building::finish).collect())
}

/// Each of `docs` with its pieces' uuids, read [`BUILT_AT_ONCE`] documents
/// at a time: a piece's order key is several times its uuid.
async fn with_pieces(
    index: &mut SqliteConnection,
    mut docs: Vec<DocRow>,
) -> Result<Vec<(DocRow, Uuids)>> {
    // The order the pieces are stored in.
    docs.sort_unstable_by_key(|r| r.doc_id);
    let mut out = Vec::with_capacity(docs.len());
    let mut docs = docs.into_iter().peekable();
    while docs.peek().is_some() {
        let batch: Vec<DocRow> = docs.by_ref().take(BUILT_AT_ONCE).collect();
        let mut pieces_of = pieces_of(&mut *index, &batch).await?;
        for row in batch {
            let pieces = pieces_of.remove(&row.doc_id).unwrap_or_default();
            out.push((row, pieces));
        }
    }
    Ok(out)
}

/// The uuid of each of `docs`' pieces, in order.
async fn pieces_of(index: &mut SqliteConnection, docs: &[DocRow]) -> Result<HashMap<i64, Uuids>> {
    let ids: Vec<i64> = docs.iter().map(|r| r.doc_id).collect();
    let rows: Vec<(i64, String, String)> = sql!(
        "search_index.read.list_pieces_of_documents",
        "SELECT doc_id, order_key, uuid FROM search_nodes \
          WHERE doc_id IN (SELECT value FROM json_each(?)) AND order_key IS NOT NULL"
    )
    .query_as()
    .bind(serde_json::to_string(&ids)?)
    .fetch_all(&mut *index)
    .await
    .context("read the indexed pieces")?;
    let mut out: HashMap<i64, Vec<(String, String)>> = HashMap::new();
    for (doc, order_key, uuid) in rows {
        out.entry(doc).or_default().push((order_key, uuid));
    }
    out.into_iter()
        .map(|(doc, mut pieces)| {
            pieces.sort_unstable();
            Ok((
                doc,
                Uuids::of(pieces.iter().map(|(_, uuid)| uuid.as_str()))?,
            ))
        })
        .collect()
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
                pieces: Uuids::default(),
                chunks: Vec::new(),
                slots: Vec::new(),
                key: IndexKey::default(),
                missing: Vec::new(),
            });
        let at = u32::try_from(doc.pieces.len())?;
        doc.pieces.push(&node_uuid)?;
        doc.chunks.push(HeldChunk {
            node: Some(at),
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

/// A filed chunk whose vector is looked for: chunk `chunk` of the
/// `doc`th document being built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Wanted {
    hash: [u8; 32],
    doc: u32,
    chunk: u32,
}

/// A chunk's hash as the bytes its hex spells, a quarter of what the
/// text takes held a million times over.
fn hash_bytes(hash: &str) -> Result<[u8; 32]> {
    let hash = blake3::Hash::from_hex(hash)
        .with_context(|| format!("a chunk's hash is not BLAKE3 in hex: {hash:?}"))?;
    Ok(*hash.as_bytes())
}

fn hash_hex(hash: &[u8; 32]) -> String {
    blake3::Hash::from_bytes(*hash).to_hex().to_string()
}

/// A document being built with every filed chunk in it, and what was
/// found of each.
struct Building {
    doc: HeldDoc,
    found: Vec<Found>,
}

impl Building {
    fn new(row: DocRow, pieces: Uuids, filed: Vec<crate::FiledChunk>) -> Result<Building> {
        // Where each node's first piece is.
        let mut at: HashMap<&str, u32> = HashMap::with_capacity(pieces.len());
        for (i, uuid) in pieces.iter().enumerate() {
            at.entry(uuid).or_insert(u32::try_from(i)?);
        }
        let mut chunks = Vec::with_capacity(filed.len());
        for crate::FiledChunk { node, chunk, .. } in &filed {
            let of_document = *node == row.document_uuid;
            let node = match at.get(node.as_str()) {
                _ if of_document => None,
                Some(at) => Some(*at),
                None => bail!(
                    "document {} has chunks of a piece {node} the index does not hold",
                    row.document_uuid
                ),
            };
            chunks.push(HeldChunk {
                node,
                start: u32::try_from(chunk.start)?,
                end: u32::try_from(chunk.end)?,
                first_section: u32::try_from(chunk.first_section)?,
                last_section: u32::try_from(chunk.last_section)?,
            });
        }
        Ok(Building {
            found: vec![Found::Not; chunks.len()],
            doc: HeldDoc {
                key: row.key(),
                document_uuid: row.document_uuid,
                source_id: row.source_id,
                pieces,
                chunks,
                slots: Vec::new(),
                missing: Vec::new(),
            },
        })
    }

    /// The document with only the chunks whose vector is in a slot.
    fn finish(self) -> HeldDoc {
        let Building { mut doc, found } = self;
        doc.slots = found
            .iter()
            .filter_map(|f| match f {
                Found::In(slot) => Some(*slot),
                Found::Not | Found::Zero => None,
            })
            .collect();
        let mut found = found.into_iter();
        doc.chunks
            .retain(|_| matches!(found.next(), Some(Found::In(_))));
        doc.chunks.shrink_to_fit();
        doc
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
    hashes: &[[u8; 32]],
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
        .bind(serde_json::to_string(
            &batch.iter().map(hash_hex).collect::<Vec<_>>(),
        )?)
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

/// A page being matched: each term's best piece score, `None` until the
/// term is found on it, which of the terms each piece holds, a bit per
/// term, and whether any piece holds one in its own words.
struct Page {
    document_uuid: String,
    own: bool,
    best: Vec<Option<f64>>,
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

/// A word a search asks for: an FTS5 phrase, quoted, or any of several
/// spellings of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term(Vec<String>);

impl From<String> for Term {
    fn from(phrase: String) -> Term {
        Term(vec![phrase])
    }
}

impl Term {
    pub fn any_of(phrases: Vec<String>) -> Term {
        Term(phrases)
    }

    /// The term as an FTS5 query.
    pub fn text(&self) -> String {
        match self.0.as_slice() {
            [one] => one.clone(),
            any => format!("({})", any.join(" OR ")),
        }
    }
}

/// Words as the FTS5 query a search asks of each of the index's rows, a
/// document's title or one of its pieces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordsQuery {
    pub text: String,
    /// Each phrase `text` names, in its order, as the query for the rows
    /// that hold it: what `bm25_counted` weighs the phrase by.
    pub(crate) phrases: Vec<String>,
}

impl WordsQuery {
    /// A row holding every one of `terms` in its own words or its context
    /// (its document's title and the names above it), and at least one of
    /// them in its own: a row
    /// found by its context alone is the place above it that the words
    /// name, which is found by its own title. One term is asked of the
    /// row's own words alone. `None` with no term. The first half names no
    /// columns: naming all three asks the same and takes twice as long.
    pub fn every(terms: &[Term]) -> Option<WordsQuery> {
        let texts: Vec<String> = terms.iter().map(Term::text).collect();
        let anywhere = terms.iter().flat_map(|t| t.0.iter().cloned());
        let own = terms
            .iter()
            .flat_map(|t| t.0.iter().map(|phrase| in_own(phrase)));
        match terms {
            [] => None,
            [_] => Some(WordsQuery {
                text: in_own(&format!("({})", texts[0])),
                phrases: own.collect(),
            }),
            _ => Some(WordsQuery {
                text: format!(
                    "({}) AND {}",
                    texts.join(" AND "),
                    in_own(&format!("({})", texts.join(" OR ")))
                ),
                phrases: anywhere.chain(own).collect(),
            }),
        }
    }

    /// A row holding `term`, in its own words or its context.
    pub(crate) fn with_context(term: &Term) -> WordsQuery {
        WordsQuery {
            text: term.text(),
            phrases: term.0.clone(),
        }
    }
}

/// `query`, asked of a row's title and body alone.
fn in_own(query: &str) -> String {
    format!("{{title body}} : {query}")
}

/// A document's title or one of its pieces that holds a [`WordsQuery`], of
/// those a search keeps.
struct Piece {
    doc_id: i64,
    document_uuid: String,
    node_id: i64,
    /// The row it is found on: its message, or `None` for the document's own.
    uuid: Option<String>,
    title: bool,
    /// Whether it holds one of the words itself, not only in its context.
    own: bool,
    score: f64,
}

impl Piece {
    /// A document opens on a piece that says the words, and only where
    /// none does on its title.
    fn opens_before(&self, other: &Piece) -> bool {
        (!self.title, self.score) > (!other.title, other.score)
    }
}

/// Whether the filters keep a match on `uuid` of `document`, or on its
/// title, which is every one of its rows': a subject is every email's in
/// the thread.
fn is_kept(kept: Option<&KeptDocuments>, document: &str, uuid: Option<&str>, title: bool) -> bool {
    let Some(kept) = kept else { return true };
    match kept.get(document) {
        None => false,
        Some(Kept::Whole) => true,
        Some(Kept::Sections(rows)) => title || rows.contains(uuid.unwrap_or(document)),
    }
}

/// Asking FTS5 whether one row holds a word costs what reading this many of
/// the rows in the word's list does: 70 against 0.2 microseconds, on a
/// library of 1.4 million rows.
const ROWS_READ_FOR_ONE_ASKED: i64 = 300;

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
    /// `terms` somewhere among the
    /// pieces `kept` keeps, of `sources` (all when `None`): a page's pieces
    /// are parts of one thing, where a conversation's messages are each
    /// said on their own. A term may be in the pieces' context, as long as
    /// one of them is in the page's own words ([`WordsQuery::every`]).
    /// The terms are looked for rarest first, each only in the pages the
    /// ones before it left. Best first by the sum of each term's best
    /// piece's BM25, each landing on the piece holding the most of the
    /// terms, an item before the text above them.
    pub async fn page_words(
        &self,
        terms: &[Term],
        sources: Option<&[String]>,
        kept: Option<&KeptDocuments>,
    ) -> Result<Vec<MessageHit>> {
        let mut pages: HashMap<i64, Page> = HashMap::new();
        for (nth, i) in self.rarest_first(terms).await?.into_iter().enumerate() {
            let term = WordsQuery::with_context(&terms[i]);
            let candidates: Vec<i64> = pages.keys().copied().collect();
            let among = match nth {
                0 => Among::Pages,
                _ => Among::ThesePages(&candidates),
            };
            self.each_piece(&term, sources, kept, among, |piece| {
                let page = pages.entry(piece.doc_id).or_insert_with(|| Page {
                    document_uuid: piece.document_uuid,
                    own: false,
                    best: vec![None; terms.len()],
                    holds: HashMap::new(),
                });
                let best = page.best[i].get_or_insert(piece.score);
                *best = best.max(piece.score);
                page.own |= piece.own;
                page.holds.entry(piece.node_id).or_insert((piece.uuid, 0)).1 |= 1u64 << i.min(63);
            })
            .await?;
            pages.retain(|_, page| page.best[i].is_some());
            if pages.is_empty() {
                return Ok(Vec::new());
            }
        }
        let hits = pages
            .into_values()
            .filter(|page| page.own)
            .map(|p| {
                let landing = p
                    .holds
                    .iter()
                    .max_by_key(|(node, (uuid, held))| {
                        (held.count_ones(), uuid.is_some(), std::cmp::Reverse(**node))
                    })
                    .and_then(|(_, (uuid, _))| uuid.clone());
                MessageHit {
                    document_uuid: p.document_uuid,
                    score: p.best.iter().flatten().sum(),
                    uuid: landing,
                }
            })
            .collect();
        Ok(best_first(hits))
    }

    /// The places in `terms` of each term, the one the fewest rows hold
    /// first: it leaves few pages, and a common word is then looked for in
    /// those alone.
    async fn rarest_first(&self, terms: &[Term]) -> Result<Vec<usize>> {
        let mut held: Vec<(i64, usize)> = Vec::with_capacity(terms.len());
        for (i, term) in terms.iter().enumerate() {
            let rows = self
                .rows_matching(&WordsQuery::with_context(term).text)
                .await?;
            held.push((rows, i));
        }
        held.sort_unstable();
        Ok(held.into_iter().map(|(_, i)| i).collect())
    }

    /// How many of the index's rows match `query`. Reading the whole list
    /// of a common word's rows takes tens of milliseconds, so it is read
    /// once for each generation of the index.
    async fn rows_matching(&self, query: &str) -> Result<i64> {
        if let Some(rows) = self.counts.get(self.generation, query) {
            return Ok(rows);
        }
        let rows = sql!(
            "search_index.read.count_rows_matching",
            "SELECT count(*) FROM search_fts WHERE search_fts MATCH ?"
        )
        .query_scalar()
        .bind(query)
        .fetch_one(&self.index)
        .await
        .with_context(|| format!("count the rows matching {query}"))?;
        self.counts.put(self.generation, query, rows);
        Ok(rows)
    }

    /// Whether to ask FTS5 of each piece of `pages` in turn whether it
    /// matches `query`, instead of reading every row that does.
    async fn few_enough_to_ask(&self, query: &WordsQuery, pages: &str) -> Result<bool> {
        let pieces: i64 = sql!(
            "search_index.read.count_nodes_of_documents",
            "SELECT count(*) FROM search_nodes \
              WHERE doc_id IN (SELECT value FROM json_each(?))"
        )
        .query_scalar()
        .bind(pages)
        .fetch_one(&self.index)
        .await
        .context("count the pages' pieces")?;
        Ok(pieces * ROWS_READ_FOR_ONE_ASKED < self.rows_matching(&query.text).await?)
    }

    /// Hands `each` every piece holding `query` that `kept` keeps. What is
    /// kept is looked up here, not bound: a wide date range keeps a million
    /// rows, and SQLite took twenty seconds to read their ids as JSON. A
    /// document's pieces come as one row: a common word is in half a million
    /// pieces, and handing those over one at a time took twice as long as
    /// finding them. Scoring a match costs ten times finding it, and looking
    /// up its node more again, so among a few pages the rest are dropped
    /// before either.
    async fn each_piece(
        &self,
        query: &WordsQuery,
        sources: Option<&[String]>,
        kept: Option<&KeptDocuments>,
        among: Among<'_>,
        mut each: impl FnMut(Piece),
    ) -> Result<()> {
        let mut counts = Vec::with_capacity(query.phrases.len());
        for phrase in &query.phrases {
            counts.push(self.rows_matching(phrase).await?);
        }
        let counts = serde_json::to_string(&counts)?;
        let found = match among {
            Among::Every | Among::Pages => sql!(
                "search_index.read.list_matches_by_document",
                "WITH m AS MATERIALIZED ( \
                     SELECT rowid AS node_id, in_own_words(search_fts) AS own, \
                            -bm25_counted(search_fts, ?5, 2.0, 1.0, 0.3) AS score \
                       FROM search_fts WHERE search_fts MATCH ?1) \
                 SELECT d.doc_id, d.document_uuid, \
                        json_group_array(json_array(n.node_id, nullif(n.uuid, d.document_uuid), \
                                                    n.order_key IS NULL, m.own, m.score)) \
                   FROM m JOIN search_nodes n ON n.node_id = m.node_id \
                   JOIN search_documents d ON d.doc_id = n.doc_id \
                  WHERE (NOT ?2 OR d.source_id IN (SELECT value FROM json_each(?3))) \
                    AND (NOT ?4 OR d.conversation = 0) \
                  GROUP BY d.doc_id"
            )
            .query_as::<(i64, String, String)>()
            .bind(&query.text)
            .bind(sources.is_some())
            .bind(serde_json::to_string(&sources.unwrap_or_default())?)
            .bind(matches!(among, Among::Pages))
            .bind(counts),
            // The pages were found in `sources`.
            Among::ThesePages(ids) => {
                let ids = serde_json::to_string(ids)?;
                match self.few_enough_to_ask(query, &ids).await? {
                    true => sql!(
                        "search_index.read.find_matches_in_documents",
                        "WITH m AS MATERIALIZED ( \
                             SELECT rowid AS node_id, in_own_words(search_fts) AS own, \
                                    -bm25_counted(search_fts, ?3, 2.0, 1.0, 0.3) AS score \
                               FROM search_fts WHERE search_fts MATCH ?1 AND rowid IN ( \
                                 SELECT node_id FROM search_nodes \
                                  WHERE doc_id IN (SELECT value FROM json_each(?2)))) \
                         SELECT d.doc_id, d.document_uuid, \
                                json_group_array(json_array(n.node_id, nullif(n.uuid, d.document_uuid), \
                                                            n.order_key IS NULL, m.own, m.score)) \
                           FROM m JOIN search_nodes n ON n.node_id = m.node_id \
                           JOIN search_documents d ON d.doc_id = n.doc_id \
                          GROUP BY d.doc_id"
                    ),
                    // The `+` keeps FTS5 from being asked once per row id.
                    false => sql!(
                        "search_index.read.list_matches_in_documents",
                        "WITH m AS MATERIALIZED ( \
                             SELECT rowid AS node_id, in_own_words(search_fts) AS own, \
                                    -bm25_counted(search_fts, ?3, 2.0, 1.0, 0.3) AS score \
                               FROM search_fts WHERE search_fts MATCH ?1 AND +rowid IN ( \
                                 SELECT node_id FROM search_nodes \
                                  WHERE doc_id IN (SELECT value FROM json_each(?2)))) \
                         SELECT d.doc_id, d.document_uuid, \
                                json_group_array(json_array(n.node_id, nullif(n.uuid, d.document_uuid), \
                                                            n.order_key IS NULL, m.own, m.score)) \
                           FROM m JOIN search_nodes n ON n.node_id = m.node_id \
                           JOIN search_documents d ON d.doc_id = n.doc_id \
                          GROUP BY d.doc_id"
                    ),
                }
                .query_as::<(i64, String, String)>()
                .bind(&query.text)
                .bind(ids)
                .bind(counts)
            }
        };
        let mut rows = found.fetch(&self.index);
        while let Some((doc_id, document_uuid, pieces)) = rows
            .try_next()
            .await
            .with_context(|| format!("match {query:?} in the search index"))?
        {
            let pieces: Vec<(i64, Option<String>, u8, u8, f64)> =
                serde_json::from_str(&pieces).context("read a document's matches")?;
            for (node_id, uuid, title, own, score) in pieces {
                let title = title == 1;
                if is_kept(kept, &document_uuid, uuid.as_deref(), title) {
                    each(Piece {
                        doc_id,
                        document_uuid: document_uuid.clone(),
                        node_id,
                        uuid,
                        title,
                        own: own == 1,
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

/// Opens a file to read, scoring words with `bm25_counted`.
pub(crate) async fn connect(path: &Path) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(datalib_runtime::plain_sqlite::uri(path))
        .read_only(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .after_connect(|conn, _| Box::pin(bm25::register(conn)))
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
