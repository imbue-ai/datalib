//! `GET /doc/{document_uuid}/quote`: the words a search result quoted, read
//! again from where they are. A result names the place ([`QuotedAt`]) and
//! not the words, so opening it at its quote copies nothing of a document
//! into an address, a saved tab or a log.

use std::collections::HashMap;
use std::path::Path as FsPath;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_schema::datalib_nodes::preview;
use datalib_search_index::chunk::Chunk;
use datalib_search_index::{Names, Passage};
use datalib_unified_grid_and_search_index::hits::past_opening;
use datalib_unified_grid_and_search_index::repo::DocumentStore;
use datalib_unified_grid_and_search_index::search::{ChunkAt, QuotedAt};
use serde::{Deserialize, Serialize};

use super::{results::Quoted, stored_text, Index};

/// Enough of a hash to tell a quote from what an edit left in its place.
const HASH_CHARS: usize = 16;

fn hash_of(words: &str) -> String {
    blake3::hash(words.as_bytes()).to_hex()[..HASH_CHARS].to_string()
}

/// The quote of `text` from byte `from`, and its place where that is past
/// the row's opening: always when `text` itself starts `below` it. `text` is
/// what `node` says, or its `chunk`.
pub fn quoted(text: &str, from: usize, node: &str, chunk: Option<Chunk>, below: bool) -> Quoted {
    let words = preview(&text[from..]);
    let inside = below || past_opening(text, from);
    let at = inside.then(|| place(&words, from, node, chunk)).flatten();
    Quoted {
        words,
        at: at.map(Box::new),
    }
}

/// `None` for a place past the 4 GB a [`QuotedAt`] counts to.
fn place(words: &str, from: usize, node: &str, chunk: Option<Chunk>) -> Option<QuotedAt> {
    let count = |n: usize| u32::try_from(n).ok();
    let chunk = match chunk {
        None => None,
        Some(c) => Some(ChunkAt {
            start: count(c.start)?,
            end: count(c.end)?,
            first_section: count(c.first_section)?,
            last_section: count(c.last_section)?,
        }),
    };
    Some(QuotedAt {
        node: node.to_string(),
        chunk,
        from: count(from)?,
        hash: hash_of(words),
    })
}

/// The words at `at` in `document`, or `None` when they are not the ones
/// that were quoted: the document has changed, or no longer holds them.
fn words_at(
    root: &FsPath,
    kept_in: &HashMap<String, DocumentStore>,
    names: HashMap<String, Names>,
    document: &str,
    at: &QuotedAt,
) -> anyhow::Result<Option<String>> {
    let passage = at.chunk.map(|c| Passage {
        key: None,
        node: at.node.clone(),
        chunk: Chunk {
            start: c.start as usize,
            end: c.end as usize,
            first_section: c.first_section as usize,
            last_section: c.last_section as usize,
        },
    });
    let wanted = stored_text::Wanted {
        item: passage.is_none().then(|| at.node.clone()),
        passage,
    };
    let wanted = [(document.to_string(), wanted)];
    let mut texts = stored_text::quoted_texts(root, kept_in, names, &wanted)?;
    let says = texts.remove(document).unwrap_or_default();
    let text = says.item.or(says.chunk).unwrap_or_default();
    let words = text.get(at.from as usize..).map(preview);
    Ok(words.filter(|words| hash_of(words) == at.hash))
}

#[derive(Debug, Deserialize)]
pub struct QuoteParams {
    /// A row's `quoted_at`, as JSON.
    pub at: String,
}

#[derive(Debug, Serialize)]
pub struct QuoteResponse {
    pub words: Option<String>,
}

pub async fn handler(
    State(s): State<Index>,
    Path(document): Path<String>,
    Query(p): Query<QuoteParams>,
) -> Result<Json<QuoteResponse>, StatusCode> {
    let at: QuotedAt = serde_json::from_str(&p.at).map_err(|_| StatusCode::BAD_REQUEST)?;
    let failed = |e: &dyn std::fmt::Display| {
        tracing::error!(document = %document, error = %e, "could not read a quote");
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let kept_in = s
        .repo
        .document_stores(std::slice::from_ref(&document))
        .await;
    let kept_in = kept_in.map_err(|e| failed(&e))?;
    let Some(kept) = kept_in.get(&document) else {
        return Err(StatusCode::NOT_FOUND);
    };
    let sources = [kept.source_id.as_str()].into();
    let names = s.repo.indexed_names(&sources).await;
    let names = names.map_err(|e| failed(&e))?;
    let (root, of) = (s.root.clone(), document.clone());
    let read = move || words_at(&root, &kept_in, names, &of, &at);
    let words = tokio::task::spawn_blocking(datalib_sql_work::with_count(read))
        .await
        .map_err(|e| failed(&e))?
        .map_err(|e| failed(&format!("{e:#}")))?;
    Ok(Json(QuoteResponse { words }))
}
