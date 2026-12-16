//! Words and Meaning read from the search index (`datalib_search_index`,
//! its tables in the grid index's file): hits for landing, the other
//! terms and fusion to work on. A hit names its document; its path is
//! left for the page that shows it to look up.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use datalib_runtime::layout;
use datalib_search_index::{Held, HeldDoc, Kept, KeptDocuments, MessageHit, Reader};

use crate::hits::index_state::IndexStamp;
use crate::hits::lex;
use crate::hits::mapping::Place;
use crate::hits::vectors::dot_and_norm;
use crate::hits::{SearchHit, WordsTier};

/// A ranked document and its hit.
pub type DocumentHit = (String, SearchHit);

/// The search index, once its tables in the grid index's file are in this
/// build's shape (`grid_index::keywords_readable`), whatever the grid's own
/// tables are doing: the one way anything outside the index step reads it.
pub async fn open(root: &Path) -> Result<Option<Reader>> {
    let index = layout::grid_index_db(root);
    if !datalib_etl_render::grid_index::keywords_readable(&index).await? {
        return Ok(None);
    }
    Reader::open(&index, &layout::inference_cache_db(root)).await
}

/// The documents `words` find, of `sources`, within the rows `kept` keeps,
/// best first, at most `limit`, each placed at its message: those saying
/// the words in the order typed, then those with a message holding every
/// word, then pages holding them between their pieces (a page's heading and
/// its rows are parts of one thing, where a conversation's messages are
/// each said on their own). BM25 alone ranks a place that says the sentence
/// below short ones that merely hold each word. `None` when no step has
/// written the index.
pub async fn word_hits(
    root: &Path,
    words: &str,
    sources: Option<&[String]>,
    kept: Option<&KeptDocuments>,
    limit: usize,
) -> Result<Option<Vec<DocumentHit>>> {
    let Some(all) = lex::fts5_query(words) else {
        return Ok(Some(Vec::new()));
    };
    let Some(reader) = open(root).await? else {
        return Ok(None);
    };
    let found = async {
        let mut hits: Vec<DocumentHit> = Vec::new();
        let phrase = lex::fts5_phrase_query(words);
        let queries = phrase
            .iter()
            .map(|q| (q, WordsTier::Phrase))
            .chain([(&all, WordsTier::Message)]);
        for (query, tier) in queries {
            let found = reader.words(query, sources, kept, limit).await?;
            append_below(&mut hits, found, tier);
        }
        if let Some(terms) = lex::fts5_page_terms(words) {
            let found = reader.page_words(&terms, sources, kept, limit).await?;
            append_below(&mut hits, found, WordsTier::Page);
        }
        hits.truncate(limit);
        anyhow::Ok(hits)
    }
    .await;
    reader.close().await;
    found.map(Some)
}

/// `found`, a later query's hits, after `hits`: each document once, and no
/// later hit scored above one before it, so sorting by score keeps the
/// order the queries ranked them in.
fn append_below(hits: &mut Vec<DocumentHit>, found: Vec<MessageHit>, tier: WordsTier) {
    let seen: HashSet<String> = hits.iter().map(|(d, _)| d.clone()).collect();
    let floor = hits.last().map(|(_, h)| h.score);
    hits.extend(
        found
            .into_iter()
            .filter(|h| !seen.contains(&h.document_uuid))
            .map(|h| {
                let score = floor.map_or(h.score, |f| h.score.min(f));
                let place = Place::Item { uuid: h.uuid };
                let hit = SearchHit {
                    words: Some(tier),
                    ..hit(score, place)
                };
                (h.document_uuid, hit)
            }),
    );
}

fn hit(score: f64, place: Place) -> SearchHit {
    SearchHit {
        score,
        snippet: String::new(),
        place: Some(place),
        passage: None,
        words: None,
    }
}

/// Every embedded chunk, read once and kept across searches. Before a
/// search uses it, it is read again if what it was read from has moved:
/// the search index's generation, which every write that changes its
/// documents raises, or the inference cache's file, which only its
/// writers touch. That reads only the documents that changed ([`Held`]).
/// The grid index's file moves at every write of the grid, which shares
/// it, so its stamp alone only says when the generation is worth
/// reading.
#[derive(Default)]
pub struct HeldVectors {
    held: tokio::sync::Mutex<Option<Holding>>,
}

/// What is held, and what it was read from.
struct Holding {
    stamps: Stamps,
    generation: i64,
    vectors: Arc<Held>,
    /// The embedded pictures, under the image model: read again whenever
    /// the cache's file moves, since nothing in the index names them.
    images: Arc<Held>,
}

/// The two things held: the text's chunks, and the pictures.
struct Current {
    vectors: Arc<Held>,
    images: Arc<Held>,
}

type Stamps = (IndexStamp, IndexStamp);

/// When the file the index is in and the cache last changed on disk.
pub fn stamps(root: &Path) -> Stamps {
    (
        IndexStamp::of(&layout::grid_index_db(root)),
        IndexStamp::of(&layout::inference_cache_db(root)),
    )
}

impl HeldVectors {
    /// How many chunks are held.
    pub async fn held(&self) -> usize {
        self.held
            .lock()
            .await
            .as_ref()
            .map_or(0, |h| h.vectors.chunks())
    }

    /// The text's chunks held, read again first if what they were read
    /// from moved. `None` when no step has written the index.
    pub async fn current(&self, root: &Path) -> Result<Option<Arc<Held>>> {
        Ok(self.both(root).await?.map(|c| c.vectors))
    }

    /// The pictures held, as [`HeldVectors::current`].
    pub async fn current_images(&self, root: &Path) -> Result<Option<Arc<Held>>> {
        Ok(self.both(root).await?.map(|c| c.images))
    }

    async fn both(&self, root: &Path) -> Result<Option<Current>> {
        let mut held = self.held.lock().await;
        let now = stamps(root);
        let current = |h: &Holding| Current {
            vectors: h.vectors.clone(),
            images: h.images.clone(),
        };
        if let Some(h) = held.as_ref().filter(|h| h.stamps == now) {
            return Ok(Some(current(h)));
        }
        let Some(reader) = open(root).await? else {
            *held = None;
            return Ok(None);
        };
        let read = async {
            let generation = reader.generation().await?;
            let was = held.as_ref().map(|h| (&h.stamps, h.generation));
            let reread = reread(was, &now, generation);
            if reread == Reread::Nothing {
                let h = held
                    .as_mut()
                    .context("nothing to read again of nothing held")?;
                h.stamps = now;
                return Ok(current(h));
            }
            let before = held.as_ref().map(|h| h.vectors.as_ref());
            let vectors = Arc::new(
                reader
                    .held_after(&datalib_search_index::model_key(), before)
                    .await?,
            );
            let images = match (reread, held.as_ref()) {
                (Reread::Chunks, Some(h)) => h.images.clone(),
                _ => Arc::new(
                    reader
                        .held_images(&datalib_search_index::image_key())
                        .await?,
                ),
            };
            let h = Holding {
                stamps: now,
                generation,
                vectors,
                images,
            };
            let out = current(&h);
            *held = Some(h);
            anyhow::Ok(out)
        }
        .await;
        reader.close().await;
        read.map(Some)
    }

    /// The `limit` documents nearest `query` by cosine, each at its nearest
    /// chunk, of `sources` (all when `None`) and of what `among` keeps of
    /// each (all when `None`). `None` when no step has written the index.
    pub async fn nearest(
        &self,
        root: &Path,
        query: &[f32],
        sources: Option<&[String]>,
        among: Option<&KeptDocuments>,
        limit: usize,
    ) -> Result<Option<Vec<DocumentHit>>> {
        let Some(held) = self.current(root).await? else {
            return Ok(None);
        };
        nearest_in(&held, query, sources, among, limit).map(Some)
    }

    /// [`HeldVectors::nearest`] over the pictures: each document at its
    /// nearest picture, placed at that picture's row.
    pub async fn nearest_images(
        &self,
        root: &Path,
        query: &[f32],
        sources: Option<&[String]>,
        among: Option<&KeptDocuments>,
        limit: usize,
    ) -> Result<Option<Vec<DocumentHit>>> {
        let Some(held) = self.current_images(root).await? else {
            return Ok(None);
        };
        nearest_in(&held, query, sources, among, limit).map(Some)
    }
}

/// What a search reads again of what is held, once the index's file has
/// moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reread {
    /// Nothing changed that is held: the grid's own tables moved.
    Nothing,
    /// The documents changed: their chunks are read again.
    Chunks,
    /// The cache's file moved, which is all that says a picture was
    /// embedded: the chunks and the pictures.
    ChunksAndPictures,
}

/// What to read again, from what is held (its stamps and the index's
/// generation when it was read), the stamps now and the generation now.
fn reread<S: PartialEq>(held: Option<(&(S, S), i64)>, now: &(S, S), generation: i64) -> Reread {
    match held {
        None => Reread::ChunksAndPictures,
        Some((stamps, _)) if stamps.1 != now.1 => Reread::ChunksAndPictures,
        Some((_, was)) if was == generation => Reread::Nothing,
        Some(_) => Reread::Chunks,
    }
}

/// The `limit` documents of `held` nearest `query`, as
/// [`HeldVectors::nearest`] says.
fn nearest_in(
    held: &Held,
    query: &[f32],
    sources: Option<&[String]>,
    among: Option<&KeptDocuments>,
    limit: usize,
) -> Result<Vec<DocumentHit>> {
    if held.chunks() == 0 {
        return Ok(Vec::new());
    }
    if query.len() != held.dim {
        bail!(
            "the query's embedding has {} dimensions and the index's {}",
            query.len(),
            held.dim
        );
    }
    let (_, norm2) = dot_and_norm(query, query);
    if norm2 == 0.0 || !norm2.is_finite() {
        bail!("the query's embedding is all zeros");
    }
    let norm = norm2.sqrt();
    let sources: Option<HashSet<&str>> = sources.map(|s| s.iter().map(String::as_str).collect());
    let mut ranked: Vec<(&HeldDoc, f32, usize)> = held.best_chunks(query, |d| {
        if sources
            .as_ref()
            .is_some_and(|s| !s.contains(d.source_id.as_str()))
        {
            return None;
        }
        let kept = match among {
            None => None,
            Some(a) => match a.get(&d.document_uuid)? {
                Kept::Whole => None,
                Kept::Sections(s) => Some(s),
            },
        };
        Some(move |c: usize| kept.is_none_or(|k| d.covered_rows(c).any(|u| k.contains(u))))
    });
    for (_, score, _) in &mut ranked {
        *score /= norm;
    }
    ranked.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| a.0.document_uuid.cmp(&b.0.document_uuid))
    });
    ranked.truncate(limit);
    Ok(ranked
        .into_iter()
        .map(|(doc, score, c)| {
            let place = Place::Item {
                uuid: doc.covered(c).next().map(str::to_string),
            };
            let hit = SearchHit {
                passage: doc.passage(c),
                ..hit(f64::from(score), place)
            };
            (doc.document_uuid.clone(), hit)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guards the refresh: a write to the grid's own tables reads nothing
    /// again, a new generation re-reads the chunks and keeps the
    /// pictures, and only the cache's file moving re-reads the pictures.
    #[test]
    fn a_search_reads_again_only_what_moved() {
        let held = (1, 10);
        let cases = [
            (None, (1, 10), 5, Reread::ChunksAndPictures),
            (Some((&held, 5)), (2, 10), 5, Reread::Nothing),
            (Some((&held, 5)), (2, 10), 6, Reread::Chunks),
            (Some((&held, 5)), (2, 11), 5, Reread::ChunksAndPictures),
            (Some((&held, 5)), (2, 11), 6, Reread::ChunksAndPictures),
        ];
        for (was, now, generation, want) in cases {
            assert_eq!(
                reread(was, &now, generation),
                want,
                "{was:?} {now:?} {generation}"
            );
        }
    }
}
