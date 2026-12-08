//! The embedded chunks: for each text model and each document a source's
//! `embed` has cut for it, the rendering and drawing it cut (its
//! [`crate::IndexKey`]), and where each chunk falls with its prompt's
//! hash. A model counts its chunks in its own tokens and frames its own
//! prompts, so each model's chunks are its own. In the inference cache's
//! file, beside the vectors those hashes key, so rebuilding the keyword
//! index cuts nothing again. Its writers are the `embed` steps, one at a
//! time under the `embedder` lock, and the `unified_grid_and_search_index`
//! step's sweep, which never runs beside one.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use sqlx::sqlite::SqliteConnection;

use crate::chunk::Chunk;
use crate::{IndexKey, InferenceCache};
use datalib_sql::{sql, Sql};

/// The tables [`DDL`] makes, which a cache whose chunk shape moved drops.
pub(crate) const TABLES: &[&str] = &["search_chunked", "search_chunks"];

/// `UNIQUE (document_uuid, model)` serves a lookup by document alone, as
/// deleting a document from every model's chunks makes, and by both.
pub(crate) const DDL: [&str; 3] = [
    "CREATE TABLE IF NOT EXISTS search_chunked (
        doc_id INTEGER PRIMARY KEY,
        model TEXT NOT NULL,
        source_id TEXT NOT NULL,
        document_uuid TEXT NOT NULL,
        text_hash_blake3 TEXT NOT NULL,
        text_version INTEGER NOT NULL,
        UNIQUE (document_uuid, model)
    )",
    "CREATE INDEX IF NOT EXISTS search_chunked_by_source ON search_chunked (model, source_id)",
    SEARCH_CHUNKS_DDL,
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
    SEARCH_CHUNKS_DDL,
];

const SEARCH_CHUNKS_DDL: &str = "CREATE TABLE IF NOT EXISTS search_chunks (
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

pub(crate) const OWED_SQL: Sql = sql!(
    "search_index.chunks.list_unembedded_chunks",
    "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, \
        c.start_byte, c.end_byte, c.first_section, c.last_section, c.hash \
   FROM search_chunks c JOIN search_chunked d ON d.doc_id = c.doc_id \
  WHERE d.model = ?2 AND d.source_id = ?1 \
    AND NOT EXISTS (SELECT 1 FROM vectors v WHERE v.model = ?2 AND v.hash = c.hash) \
  ORDER BY d.document_uuid, c.seq"
);

/// One document's chunks as an `embed` cut them from the rendering and
/// drawing `key` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedDoc {
    pub source_id: String,
    pub document_uuid: String,
    pub key: IndexKey,
    pub chunks: Vec<FiledChunk>,
}

/// A chunk and the hash of the prompt it is embedded as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiledChunk {
    pub chunk: Chunk,
    pub hash: String,
}

impl ChunkedDoc {
    pub fn from_prompted(doc: &crate::IndexDoc, prompted: &[crate::chunk::Prompted]) -> ChunkedDoc {
        ChunkedDoc {
            source_id: doc.source_id.clone(),
            document_uuid: doc.document_uuid.clone(),
            key: doc.key.clone(),
            chunks: prompted
                .iter()
                .map(|p| FiledChunk {
                    chunk: p.chunk,
                    hash: p.hash.clone(),
                })
                .collect(),
        }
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

    /// Files `docs` as cut for `model`, each replacing what was filed for
    /// it under `model`, in one transaction.
    pub async fn file_chunks(&self, model: &str, docs: &[ChunkedDoc]) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for doc in docs {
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
            .fetch_one(&mut *tx)
            .await
            .context("file a cut document")?;
            sql!(
                "search_index.chunks.delete_chunks_of_document",
                "DELETE FROM search_chunks WHERE doc_id = ?"
            )
            .query()
            .bind(doc_id)
            .execute(&mut *tx)
            .await?;
            let rows: Vec<serde_json::Value> = doc
                .chunks
                .iter()
                .map(|f| {
                    let c = f.chunk;
                    serde_json::json!([c.start, c.end, c.first_section, c.last_section, f.hash])
                })
                .collect();
            sql!(
                "search_index.chunks.insert_chunks_of_document",
                "INSERT INTO search_chunks \
                 (doc_id, seq, start_byte, end_byte, first_section, last_section, hash) \
                 SELECT ?1, key, value ->> 0, value ->> 1, value ->> 2, value ->> 3, value ->> 4 \
                   FROM json_each(?2)"
            )
            .query()
            .bind(doc_id)
            .bind(serde_json::Value::Array(rows).to_string())
            .execute(&mut *tx)
            .await
            .context("file a document's chunks")?;
        }
        tx.commit().await.context("commit the cut documents")
    }

    /// Deletes the chunks every model has filed for these documents, and
    /// their rows in `search_chunked`.
    pub async fn delete_chunked(&self, document_uuids: &[String]) -> Result<()> {
        for batch in document_uuids.chunks(BATCH) {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let uuids = serde_json::to_string(batch)?;
            sql!(
                "search_index.chunks.delete_chunks_of_forgotten",
                "DELETE FROM search_chunks WHERE doc_id IN (SELECT doc_id FROM search_chunked \
                  WHERE document_uuid IN (SELECT value FROM json_each(?)))"
            )
            .query()
            .bind(&uuids)
            .execute(&mut *tx)
            .await?;
            sql!("search_index.chunks.delete_forgotten_documents", "DELETE FROM search_chunked WHERE document_uuid IN (SELECT value FROM json_each(?))").query()
            .bind(&uuids)
            .execute(&mut *tx)
            .await?;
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
    /// with its document and the rendering it was cut from, in document
    /// order.
    pub async fn owed_chunks(
        &self,
        model: &str,
        source_id: &str,
    ) -> Result<Vec<(String, IndexKey, FiledChunk)>> {
        type Row = (String, String, u32, i64, i64, i64, i64, String);
        let rows: Vec<Row> = OWED_SQL
            .query_as()
            .bind(source_id)
            .bind(model)
            .fetch_all(&self.pool)
            .await
            .context("read the chunks owed a vector")?;
        rows.into_iter()
            .map(
                |(uuid, text_hash_blake3, text_version, start, end, first, last, hash)| {
                    let key = IndexKey {
                        text_hash_blake3,
                        text_version,
                    };
                    Ok((uuid, key, filed(start, end, first, last, hash)?))
                },
            )
            .collect()
    }

    /// Deletes every vector, chunk, image and vectors file of a model not
    /// in `models`, and every vector of the others whose hash none of its
    /// model's filed chunks or images names, then compacts each kept
    /// model's vectors file when fewer than half its slots are still named
    /// ([`InferenceCache::compact`]). Returns how many vectors went. A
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
        let kept = serde_json::to_string(models)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for sql in [
            sql!(
                "search_index.chunks.delete_chunks_of_unkept_models",
                "DELETE FROM search_chunks WHERE doc_id IN (SELECT doc_id FROM search_chunked \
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
        let gone = SWEEP_SQL
            .query()
            .bind(&kept)
            .execute(&mut *tx)
            .await
            .context("sweep the vectors no chunk names")?
            .rows_affected();
        crate::vector_file::forget_others(&mut tx, models).await?;
        tx.commit().await.context("commit the sweep")?;
        crate::cache::remove_unnamed_files(&self.pool, &self.path).await?;
        for model in models {
            self.compact(model).await?;
        }
        Ok(gone)
    }
}

/// The vectors of a model not kept, and of a model with anything filed,
/// those no filed chunk or image of their model names. Their slots in the
/// vectors file go unused until it is compacted.
pub(crate) const SWEEP_SQL: Sql = sql!(
    "search_index.chunks.delete_unnamed_vectors",
    "DELETE FROM vectors WHERE model NOT IN (SELECT value FROM json_each(?1)) \
        OR ((model IN (SELECT model FROM search_chunked) \
             OR model IN (SELECT model FROM search_images)) \
            AND (model, hash) NOT IN (SELECT d.model, c.hash FROM search_chunks c \
                                        JOIN search_chunked d ON d.doc_id = c.doc_id) \
            AND (model, hash) NOT IN (SELECT model, hash FROM search_images \
                                       WHERE hash IS NOT NULL))"
);

pub(crate) fn filed(
    start: i64,
    end: i64,
    first: i64,
    last: i64,
    hash: String,
) -> Result<FiledChunk> {
    Ok(FiledChunk {
        chunk: Chunk {
            start: usize::try_from(start)?,
            end: usize::try_from(end)?,
            first_section: usize::try_from(first)?,
            last_section: usize::try_from(last)?,
        },
        hash,
    })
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
/// (key, its chunks in order)`, of `uuids` (every document when `None`).
pub(crate) async fn read_filed(
    cache: &mut SqliteConnection,
    model: &str,
    uuids: Option<&[String]>,
) -> Result<BTreeMap<String, (IndexKey, Vec<FiledChunk>)>> {
    let mut out: BTreeMap<String, (IndexKey, Vec<FiledChunk>)> = BTreeMap::new();
    type Row = (
        String,
        String,
        u32,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
    );
    let all = sql!(
        "search_index.chunks.read_all_filed_chunks",
        "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, \
                      c.start_byte, c.end_byte, c.first_section, c.last_section, c.hash \
                 FROM search_chunked d LEFT JOIN search_chunks c ON c.doc_id = d.doc_id \
                WHERE d.model = ? \
                ORDER BY d.doc_id, c.seq"
    );
    // From the asked uuids into the unique index: `NOT ? OR … IN (…)`
    // reads every cut document whatever is asked.
    let asked = sql!(
        "search_index.chunks.read_filed_chunks_of_documents",
        "SELECT d.document_uuid, d.text_hash_blake3, d.text_version, \
                      c.start_byte, c.end_byte, c.first_section, c.last_section, c.hash \
                 FROM json_each(?) j \
                 JOIN search_chunked d ON d.document_uuid = j.value AND d.model = ? \
                 LEFT JOIN search_chunks c ON c.doc_id = d.doc_id \
                ORDER BY d.doc_id, c.seq"
    );
    let mut add = |rows: Vec<Row>| -> Result<()> {
        for (uuid, text_hash_blake3, text_version, start, end, first, last, hash) in rows {
            let entry = out.entry(uuid).or_insert_with(|| {
                let key = IndexKey {
                    text_hash_blake3,
                    text_version,
                };
                (key, Vec::new())
            });
            if let (Some(s), Some(e), Some(f), Some(l), Some(h)) = (start, end, first, last, hash) {
                entry.1.push(filed(s, e, f, l, h)?);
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
            sections: sections
                .iter()
                .map(|(uuid, text)| IndexSection {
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
        ChunkedDoc::from_prompted(doc, &doc.prompted(&four_bytes_a_token).unwrap())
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
        let expected: Vec<(String, IndexKey, FiledChunk)> = filed_doc.chunks[1..]
            .iter()
            .map(|c| ("d1".to_string(), IndexKey::drawn_now("h1"), c.clone()))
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
        cache
            .put("old", &[("only old's".into(), vec![1.0])])
            .await
            .unwrap();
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
