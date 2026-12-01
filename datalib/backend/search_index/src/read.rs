//! What a search reads: the messages one term matches, and every chunk's
//! vector with the messages it covers. Read-only, from files a step may
//! be writing; each read is one snapshot of each. A document's chunks
//! count only when they were cut from the rendering the keyword index
//! holds: their sections are numbered in it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::IndexKey;
use anyhow::{bail, Context, Result};
use datalib_sql::{sql, sql_id, Sql};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

/// How many hashes go into one statement's bound JSON array.
const BATCH: usize = 10_000;

pub struct Reader {
    index: SqlitePool,
    cache: Option<SqlitePool>,
}

/// Every document whose chunks were cut from the rendering the keyword
/// index holds, by uuid, each with the chunks a model has a vector for.
/// A document is built from its rendering and drawing (its
/// [`crate::IndexKey`], which the sections and the chunks follow from) and its chunks' vectors (each a
/// pure function of its chunk's hash), so a later read shares every
/// document whose rendering has not moved and that had no chunk waiting
/// for a vector, and builds only the rest, reading from the cache only
/// the vectors their earlier versions did not hold.
#[derive(Debug, Default, PartialEq)]
pub struct Held {
    pub dim: usize,
    pub docs: BTreeMap<String, Arc<HeldDoc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeldDoc {
    pub document_uuid: String,
    pub source_id: String,
    /// Each section's message uuid, by `seq`.
    pub sections: Vec<Option<String>>,
    /// Its chunks that have a vector.
    pub chunks: Vec<HeldChunk>,
    /// One unit vector per chunk, laid end to end, in half precision
    /// ([`crate::half`]): half the memory of the f32 the cache stores.
    pub vectors: Vec<u16>,
    key: IndexKey,
    /// Each chunk's hash, by its place in `chunks`.
    hashes: Vec<String>,
    /// The hashes of its chunks the cache had no vector for.
    missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldChunk {
    pub start: i64,
    pub end: i64,
    pub first_section: i64,
    pub last_section: i64,
}

impl HeldDoc {
    pub fn vector(&self, chunk: usize) -> &[u16] {
        let dim = self.vectors.len() / self.chunks.len();
        &self.vectors[chunk * dim..(chunk + 1) * dim]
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
        let from = usize::try_from(c.first_section).unwrap_or(0);
        let to = usize::try_from(c.last_section + 1).unwrap_or(0);
        self.sections
            .get(from..to.min(self.sections.len()))
            .unwrap_or_default()
    }
}

impl Held {
    /// The documents with at least one chunk embedded.
    pub fn embedded(&self) -> impl Iterator<Item = &HeldDoc> {
        self.docs
            .values()
            .map(Arc::as_ref)
            .filter(|d| !d.chunks.is_empty())
    }

    /// How many chunks have a vector.
    pub fn chunks(&self) -> usize {
        self.docs.values().map(|d| d.chunks.len()).sum()
    }

    /// Each embedded document's place in meaning: the mean of its chunks'
    /// unit vectors, scaled to unit length, laid end to end, with its id.
    pub fn document_vectors(&self) -> (Vec<String>, Vec<f32>) {
        let mut ids = Vec::new();
        let mut out = Vec::new();
        for doc in self.embedded() {
            let mut sum = vec![0f32; self.dim];
            for chunk in 0..doc.chunks.len() {
                for (s, x) in sum.iter_mut().zip(doc.vector(chunk)) {
                    *s += crate::half::to_f32(*x);
                }
            }
            if unit(&mut sum) {
                ids.push(doc.document_uuid.clone());
                out.extend(sum);
            }
        }
        (ids, out)
    }
}

const DOCUMENTS_OF_SOURCE: Sql = sql!(
    "search_index.read.list_documents_of_source",
    "SELECT document_uuid, text_hash_blake3, text_version FROM search_documents \
      WHERE source_id = ?"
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
        let cache = if cache.exists() {
            let pool = connect(cache).await?;
            if let Err(e) = crate::cache::require(cache, &pool).await {
                pool.close().await;
                index_pool.close().await;
                return Err(e);
            }
            Some(pool)
        } else {
            None
        };
        Ok(Some(Reader {
            index: index_pool,
            cache,
        }))
    }

    pub async fn close(self) {
        self.index.close().await;
        if let Some(cache) = self.cache {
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
        let filed = match &self.cache {
            Some(cache) => crate::chunked::read_filed(cache, asked).await?,
            None => BTreeMap::new(),
        };
        let mut hashes: Vec<&str> = filed
            .values()
            .flat_map(|(_, chunks)| chunks.iter().map(|c| c.hash.as_str()))
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        let have = self.vectors_held(model, &hashes).await?;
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

    /// Which of `hashes` the cache has a vector for under `model`.
    async fn vectors_held(&self, model: &str, hashes: &[&str]) -> Result<HashSet<String>> {
        let Some(cache) = &self.cache else {
            return Ok(HashSet::new());
        };
        let mut out = HashSet::with_capacity(hashes.len());
        for batch in hashes.chunks(BATCH) {
            let rows: Vec<String> = sql!(
                "search_index.read.list_held_vectors",
                "SELECT hash FROM vectors INDEXED BY vectors_keys WHERE model = ? \
                   AND hash IN (SELECT value FROM json_each(?))"
            )
            .query_scalar()
            .bind(model)
            .bind(serde_json::to_string(batch)?)
            .fetch_all(cache)
            .await
            .context("look up the cached vectors")?;
            out.extend(rows);
        }
        Ok(out)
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
        let started = std::time::Instant::now();
        let Some(cache) = &self.cache else {
            return Ok(Held::default());
        };
        // Nothing embedded yet is the usual state until a sync turns
        // embedding on.
        let width: Option<i64> = sql!(
            "search_index.read.read_vector_width",
            "SELECT length(vector) FROM vectors WHERE model = ? LIMIT 1"
        )
        .query_scalar()
        .bind(model)
        .fetch_optional(cache)
        .await
        .context("look for a cached vector")?;
        let Some(width) = width else {
            return Ok(Held::default());
        };
        let dim = usize::try_from(width / 4)?;
        if width <= 0 || width % 4 != 0 {
            bail!("a cached vector of {width} bytes, not whole f32s");
        }
        if before.is_some_and(|b| b.dim != 0 && b.dim != dim) {
            bail!(
                "cached vectors of {dim} dimensions, and {} held",
                before.map_or(0, |b| b.dim)
            );
        }
        let docs: Vec<DocRow> = sql!(
            "search_index.read.list_documents_with_ids",
            "SELECT doc_id, document_uuid, source_id, text_hash_blake3, text_version \
               FROM search_documents"
        )
        .query_as()
        .fetch_all(&self.index)
        .await
        .context("read the indexed documents")?;
        let cut = crate::chunked::read_cut(cache).await?;
        let unmoved = |row: &DocRow| {
            let d = before?.docs.get(&row.document_uuid)?;
            (d.source_id == row.source_id && d.key == row.key()).then_some(d)
        };
        let mut held = Held {
            dim,
            docs: BTreeMap::new(),
        };
        let mut build: Vec<(DocRow, Option<&Arc<HeldDoc>>)> = Vec::new();
        let mut waiting: Vec<(DocRow, &Arc<HeldDoc>)> = Vec::new();
        let mut listed = 0;
        for row in docs {
            if cut.get(&row.document_uuid) != Some(&row.key()) {
                continue;
            }
            listed += 1;
            match unmoved(&row) {
                Some(d) if d.missing.is_empty() => {
                    held.docs.insert(row.document_uuid, d.clone());
                }
                Some(d) => waiting.push((row, d)),
                None => {
                    let earlier = before.and_then(|b| b.docs.get(&row.document_uuid));
                    build.push((row, earlier));
                }
            }
        }
        let kept = held.docs.len();
        let asked: Vec<&str> = waiting
            .iter()
            .flat_map(|(_, d)| d.missing.iter().map(String::as_str))
            .collect();
        let arrived = self.vectors_held(model, &asked).await?;
        for (row, d) in waiting {
            if d.missing.iter().any(|h| arrived.contains(h)) {
                build.push((row, Some(d)));
            } else {
                held.docs.insert(row.document_uuid, d.clone());
            }
        }
        let built = build.len();
        let whole = built * 2 >= listed;
        for doc in self.build(cache, model, dim, &build, whole).await? {
            held.docs.insert(doc.document_uuid.clone(), Arc::new(doc));
        }
        tracing::info!(
            kept,
            built,
            whole,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "read the held vectors"
        );
        Ok(held)
    }

    /// `docs` as [`HeldDoc`]s: their sections from the index, their chunks
    /// from the cache, and each chunk's vector from the document's earlier
    /// version where it held one, else from the cache. For most of the
    /// library (`whole`) the cache's vectors are read in one pass in key
    /// order, which reads the file in order; for a few, by key.
    async fn build(
        &self,
        cache: &SqlitePool,
        model: &str,
        dim: usize,
        docs: &[(DocRow, Option<&Arc<HeldDoc>>)],
        whole: bool,
    ) -> Result<Vec<HeldDoc>> {
        let mut earlier: HashMap<&str, &[u16]> = HashMap::new();
        for d in docs.iter().filter_map(|(_, d)| *d) {
            for (chunk, hash) in d.hashes.iter().enumerate() {
                earlier.insert(hash.as_str(), d.vector(chunk));
            }
        }
        let rows: Vec<&DocRow> = docs.iter().map(|(row, _)| row).collect();
        let mut sections_of = self.sections_of(&rows, whole).await?;
        let mut filed = if whole {
            crate::chunked::read_filed(cache, None).await?
        } else {
            let uuids: Vec<String> = rows.iter().map(|r| r.document_uuid.clone()).collect();
            crate::chunked::read_filed(cache, Some(&uuids)).await?
        };
        let mut building: Vec<Building> = Vec::with_capacity(rows.len());
        let mut filed_of: Vec<Vec<crate::FiledChunk>> = Vec::with_capacity(rows.len());
        for row in rows {
            let Some((_, chunks)) = filed.remove(&row.document_uuid) else {
                continue;
            };
            let mut found = vec![Found::Not; chunks.len()];
            let mut vectors = vec![0u16; chunks.len() * dim];
            for (i, c) in chunks.iter().enumerate() {
                if let Some(v) = earlier.get(c.hash.as_str()).filter(|v| v.len() == dim) {
                    vectors[i * dim..(i + 1) * dim].copy_from_slice(v);
                    found[i] = Found::Unit;
                }
            }
            building.push(Building {
                doc: HeldDoc {
                    document_uuid: row.document_uuid.clone(),
                    source_id: row.source_id.clone(),
                    sections: sections_of.remove(&row.doc_id).unwrap_or_default(),
                    chunks: Vec::new(),
                    vectors,
                    key: row.key(),
                    hashes: Vec::new(),
                    missing: Vec::new(),
                },
                found,
            });
            filed_of.push(chunks);
        }
        drop(filed);
        let mut wanted: Vec<(&str, u32, u32)> = Vec::new();
        for (d, (b, chunks)) in building.iter().zip(&filed_of).enumerate() {
            for (c, chunk) in chunks.iter().enumerate() {
                if b.found[c] == Found::Not {
                    wanted.push((chunk.hash.as_str(), u32::try_from(d)?, u32::try_from(c)?));
                }
            }
        }
        wanted.sort_unstable();
        let mut places: Vec<(usize, usize, Found)> = Vec::new();
        let mut halves: Vec<u16> = Vec::new();
        let mut take = |hash: &str, blob: &[u8]| -> Result<()> {
            let from = wanted.partition_point(|(h, ..)| *h < hash);
            let to = from + wanted[from..].partition_point(|(h, ..)| *h == hash);
            if from == to {
                return Ok(());
            }
            if blob.len() != dim * 4 {
                bail!(
                    "cached vectors of {} and {} bytes under one model",
                    dim * 4,
                    blob.len()
                );
            }
            let mut v: Vec<f32> = blob
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| f32::from_le_bytes(*w))
                .collect();
            let found = if unit(&mut v) {
                Found::Unit
            } else {
                Found::Zero
            };
            halves.clear();
            halves.extend(v.iter().map(|x| crate::half::from_f32(*x)));
            for (_, d, c) in &wanted[from..to] {
                places.push((*d as usize, *c as usize, found));
            }
            for (d, c, found) in places.drain(..) {
                let b = &mut building[d];
                b.found[c] = found;
                b.doc.vectors[c * dim..(c + 1) * dim].copy_from_slice(&halves);
            }
            Ok(())
        };
        if whole {
            scan_vectors(cache, model, &mut take).await?;
        } else {
            let mut hashes: Vec<&str> = wanted.iter().map(|(h, ..)| *h).collect();
            hashes.dedup();
            vectors_by_key(cache, model, &hashes, &mut take).await?;
        }
        building
            .into_iter()
            .zip(filed_of)
            .map(|(b, filed)| b.finish(filed, dim))
            .collect()
    }

    /// Each of `docs`' sections' message uuids, by `seq`: for most of the
    /// index (`whole`) read in one pass, for a few by key.
    async fn sections_of(
        &self,
        docs: &[&DocRow],
        whole: bool,
    ) -> Result<HashMap<i64, Vec<Option<String>>>> {
        let ids: HashSet<i64> = docs.iter().map(|r| r.doc_id).collect();
        let mut out: HashMap<i64, Vec<Option<String>>> = HashMap::new();
        let mut add = |rows: Vec<(i64, Option<String>)>| {
            for (doc, uuid) in rows.into_iter().filter(|(doc, _)| ids.contains(doc)) {
                out.entry(doc).or_default().push(uuid);
            }
        };
        if whole {
            add(sql!(
                "search_index.read.list_all_sections",
                "SELECT doc_id, uuid FROM search_sections ORDER BY doc_id, seq"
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
                    "SELECT doc_id, uuid FROM search_sections \
                      WHERE doc_id IN (SELECT value FROM json_each(?)) ORDER BY doc_id, seq"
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

/// Whether a chunk's vector was found, and whether it points anywhere: a
/// vector of zeros is near no query and is held by no chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Not,
    Unit,
    Zero,
}

/// A document being built: a slot per filed chunk, filled as its vector
/// is found.
struct Building {
    doc: HeldDoc,
    found: Vec<Found>,
}

impl Building {
    /// The document with the chunks whose vector was found and points
    /// somewhere, in order; the others' hashes are what it waits for.
    fn finish(self, filed: Vec<crate::FiledChunk>, dim: usize) -> Result<HeldDoc> {
        let Building { mut doc, found } = self;
        let mut kept = 0;
        for (i, (crate::FiledChunk { chunk, hash }, found)) in
            filed.into_iter().zip(found).enumerate()
        {
            match found {
                Found::Not => doc.missing.push(hash),
                Found::Zero => {}
                Found::Unit => {
                    doc.vectors.copy_within(i * dim..(i + 1) * dim, kept * dim);
                    kept += 1;
                    doc.hashes.push(hash);
                    doc.chunks.push(HeldChunk {
                        start: i64::try_from(chunk.start)?,
                        end: i64::try_from(chunk.end)?,
                        first_section: i64::try_from(chunk.first_section)?,
                        last_section: i64::try_from(chunk.last_section)?,
                    });
                }
            }
        }
        doc.vectors.truncate(kept * dim);
        doc.vectors.shrink_to_fit();
        Ok(doc)
    }
}

/// How many rows one page of [`scan_vectors`] reads.
pub const SCAN_PAGE: i64 = 4_096;

/// One page of a model's vectors after a hash, in key order: a range of
/// the primary key, read leaf by leaf.
pub const SCAN_SQL: Sql = sql!(
    "search_index.read.page_vectors_of_model",
    "SELECT hash, vector FROM vectors WHERE model = ? AND hash > ? \
                             ORDER BY hash LIMIT ?"
);

/// Every vector the cache holds under `model`, handed to `take` in key
/// order a page at a time: one pass over the table's leaves, in the order
/// they lie in the file.
async fn scan_vectors(
    cache: &SqlitePool,
    model: &str,
    take: &mut impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut after = String::new();
    loop {
        let rows: Vec<(String, Vec<u8>)> = SCAN_SQL
            .query_as()
            .bind(model)
            .bind(&after)
            .bind(SCAN_PAGE)
            .fetch_all(cache)
            .await
            .context("read the cached vectors")?;
        let Some((last, _)) = rows.last() else {
            return Ok(());
        };
        after = last.clone();
        for (hash, blob) in &rows {
            take(hash, blob)?;
        }
    }
}

/// The vectors of `hashes` the cache holds under `model`, handed to
/// `take`.
async fn vectors_by_key(
    cache: &SqlitePool,
    model: &str,
    hashes: &[&str],
    take: &mut impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<()> {
    for batch in hashes.chunks(BATCH) {
        let rows: Vec<(String, Vec<u8>)> = sql!(
            "search_index.read.fetch_vectors_by_hash",
            "SELECT hash, vector FROM vectors WHERE model = ? \
               AND hash IN (SELECT value FROM json_each(?))"
        )
        .query_as()
        .bind(model)
        .bind(serde_json::to_string(batch)?)
        .fetch_all(cache)
        .await
        .context("read the cached vectors")?;
        for (hash, blob) in &rows {
            take(hash, blob)?;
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

/// Scales `v` to unit length; false for a vector of zeros, which no query
/// is near.
fn unit(v: &mut [f32]) -> bool {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return false;
    }
    v.iter_mut().for_each(|x| *x /= norm);
    true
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

/// What a search's filters keep: the documents they keep whole, and the
/// rows they keep of the rest, by uuid. A piece that is no message's (a
/// page's body) is its document's own row.
pub struct KeptRows<'a> {
    pub whole: Vec<&'a str>,
    pub messages: Vec<&'a str>,
}

/// [`KeptRows`] as each words statement binds it: whether there is a
/// filter, then the messages and the documents it keeps, each a JSON array.
type Bound = (bool, String, String);

fn bound(kept: Option<&KeptRows<'_>>) -> Result<Bound> {
    Ok(match kept {
        Some(k) => (
            true,
            serde_json::to_string(&k.messages)?,
            serde_json::to_string(&k.whole)?,
        ),
        None => (false, "[]".to_string(), "[]".to_string()),
    })
}

/// The condition on a `hit` row that keeps it, taking a [`Bound`]: no
/// filter, its row kept, or its document kept whole.
const KEEPS: &str =
    "(NOT ? OR COALESCE(hit.uuid, hit.document_uuid) IN (SELECT value FROM json_each(?)) \
     OR hit.document_uuid IN (SELECT value FROM json_each(?)))";

impl Reader {
    /// The documents whose best message `kept` keeps holds `query`, an FTS5
    /// query, of `sources` (all when `None`), best first by that message's
    /// BM25, at most `limit`, each with that message. Each document's best
    /// is taken before the cut (SQLite gives a bare column of the row
    /// `MAX` chose), so one long chat cannot fill it.
    pub async fn words(
        &self,
        query: &str,
        sources: Option<&[String]>,
        kept: Option<&KeptRows<'_>>,
        limit: usize,
    ) -> Result<Vec<MessageHit>> {
        let (filtered, messages, whole) = bound(kept)?;
        // Audited: `KEEPS` is a literal.
        let sql = Sql::dynamic(
            sql_id!("search_index.read.rank_documents_by_words"),
            format!(
                "WITH m AS MATERIALIZED ( \
                 SELECT rowid AS section_id, -bm25(search_fts, 2.0, 1.0) AS score \
                   FROM search_fts WHERE search_fts MATCH ?), \
             hit AS MATERIALIZED ( \
                 SELECT d.document_uuid, s.uuid, m.score \
                   FROM m JOIN search_sections s ON s.section_id = m.section_id \
                   JOIN search_documents d ON d.doc_id = s.doc_id \
                  WHERE NOT ? OR d.source_id IN (SELECT value FROM json_each(?))) \
             SELECT document_uuid, uuid, MAX(score) AS score FROM hit WHERE {KEEPS} \
              GROUP BY document_uuid ORDER BY score DESC, document_uuid LIMIT ?"
            ),
        );
        let rows: Vec<(String, Option<String>, f64)> = sql
            .query_as()
            .bind(query)
            .bind(sources.is_some())
            .bind(serde_json::to_string(&sources.unwrap_or_default())?)
            .bind(filtered)
            .bind(messages)
            .bind(whole)
            .bind(i64::try_from(limit)?)
            .fetch_all(&self.index)
            .await
            .with_context(|| format!("match {query:?} in the search index"))?;
        Ok(rows
            .into_iter()
            .map(|(document_uuid, uuid, score)| MessageHit {
                document_uuid,
                score,
                uuid,
            })
            .collect())
    }

    /// Pages (documents that are no conversation) holding every one of
    /// `terms`, each an FTS5 query, somewhere among the pieces `kept`
    /// keeps, of `sources` (all when `None`): a page's pieces are parts of
    /// one thing, where a conversation's messages are each said on their
    /// own. Best first by the sum of each term's best piece's BM25, at most
    /// `limit`, each landing on the piece holding the most of the terms, an
    /// item before the text above them.
    pub async fn page_words(
        &self,
        terms: &[String],
        sources: Option<&[String]>,
        kept: Option<&KeptRows<'_>>,
        limit: usize,
    ) -> Result<Vec<MessageHit>> {
        let kept = bound(kept)?;
        let mut pages: HashMap<i64, Page> = HashMap::new();
        for (i, term) in terms.iter().enumerate() {
            let candidates: Vec<i64> = pages.keys().copied().collect();
            let rows = self
                .term_pieces(
                    term,
                    sources,
                    &kept,
                    (i > 0).then_some(candidates.as_slice()),
                )
                .await?;
            let mut next: HashMap<i64, Page> = HashMap::new();
            for (doc_id, document_uuid, seq, uuid, score) in rows {
                let page = match pages.get(&doc_id) {
                    Some(held) if i > 0 => next.entry(doc_id).or_insert_with(|| held.clone()),
                    None if i == 0 => next.entry(doc_id).or_insert_with(|| Page {
                        document_uuid,
                        best: Vec::new(),
                        holds: HashMap::new(),
                    }),
                    _ => continue,
                };
                if page.best.len() == i {
                    page.best.push(score);
                } else if let Some(b) = page.best.get_mut(i) {
                    *b = b.max(score);
                }
                page.holds.entry(seq).or_insert((uuid, 0)).1 |= 1u64 << i.min(63);
            }
            pages = next;
            if pages.is_empty() {
                return Ok(Vec::new());
            }
        }
        let mut hits: Vec<MessageHit> = pages
            .into_values()
            .map(|p| {
                let landing = p
                    .holds
                    .iter()
                    .max_by_key(|(seq, (uuid, held))| {
                        (held.count_ones(), uuid.is_some(), std::cmp::Reverse(**seq))
                    })
                    .and_then(|(_, (uuid, _))| uuid.clone());
                MessageHit {
                    document_uuid: p.document_uuid,
                    score: p.best.iter().sum(),
                    uuid: landing,
                }
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.document_uuid.cmp(&b.document_uuid))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    /// The pieces of pages holding `term` that `kept` keeps: `(doc_id,
    /// document_uuid, seq, uuid, score)`, of `within` documents when given.
    async fn term_pieces(
        &self,
        term: &str,
        sources: Option<&[String]>,
        (filtered, messages, whole): &Bound,
        within: Option<&[i64]>,
    ) -> Result<Vec<(i64, String, i64, Option<String>, f64)>> {
        // Audited: `KEEPS` is a literal.
        let sql = Sql::dynamic(
            sql_id!("search_index.read.rank_pieces_holding_term"),
            format!(
                "WITH m AS MATERIALIZED ( \
                 SELECT rowid AS section_id, -bm25(search_fts, 2.0, 1.0) AS score \
                   FROM search_fts WHERE search_fts MATCH ?), \
             hit AS MATERIALIZED ( \
                 SELECT d.doc_id, d.document_uuid, s.seq, s.uuid, m.score \
                   FROM m JOIN search_sections s ON s.section_id = m.section_id \
                   JOIN search_documents d ON d.doc_id = s.doc_id \
                  WHERE d.conversation = 0 \
                    AND (NOT ? OR d.source_id IN (SELECT value FROM json_each(?))) \
                    AND (NOT ? OR d.doc_id IN (SELECT value FROM json_each(?)))) \
             SELECT doc_id, document_uuid, seq, uuid, score FROM hit WHERE {KEEPS}"
            ),
        );
        sql.query_as()
            .bind(term)
            .bind(sources.is_some())
            .bind(serde_json::to_string(&sources.unwrap_or_default())?)
            .bind(within.is_some())
            .bind(serde_json::to_string(&within.unwrap_or_default())?)
            .bind(filtered)
            .bind(messages)
            .bind(whole)
            .fetch_all(&self.index)
            .await
            .with_context(|| format!("match {term:?} in the search index's pages"))
    }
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
    fn doc(id: &str, vectors: &[f32]) -> (String, Arc<HeldDoc>) {
        let chunk = HeldChunk {
            start: 0,
            end: 1,
            first_section: 0,
            last_section: 0,
        };
        let doc = HeldDoc {
            document_uuid: id.into(),
            source_id: "s".into(),
            sections: Vec::new(),
            chunks: vec![chunk; vectors.len() / 2],
            vectors: vectors.iter().map(|x| crate::half::from_f32(*x)).collect(),
            key: IndexKey::default(),
            hashes: Vec::new(),
            missing: Vec::new(),
        };
        (id.to_string(), Arc::new(doc))
    }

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

    /// A document's place is the direction its chunks share, at unit
    /// length; one whose chunks cancel out has none and is left off, and
    /// so is one with no chunk embedded yet.
    #[test]
    fn a_document_is_the_mean_of_its_chunks() {
        let held = Held {
            dim: 2,
            docs: BTreeMap::from([
                doc("a", &[1.0, 0.0, 0.0, 1.0]),
                doc("b", &[0.0, 1.0]),
                doc("c", &[1.0, 0.0, -1.0, 0.0]),
                doc("d", &[]),
            ]),
        };
        let (ids, vectors) = held.document_vectors();
        assert_eq!(ids, ["a", "b"]);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!((vectors[0] - h).abs() < 1e-6 && (vectors[1] - h).abs() < 1e-6);
        assert_eq!(&vectors[2..], [0.0, 1.0]);
    }
}
