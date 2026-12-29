//! A document's markdown as its source's render store spells it, or a page
//! of it, and what a search quotes of it, at the commit of that store the
//! grid index read,
//! so the text matches the rows the grid shows: what the viewer and a
//! search's quotes read. Read-only: opening a document never writes.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl_render::indexed_markdown::{DocumentPage, IndexedMarkdownStore, PageAsk};
use datalib_etl_render::layout::Node;
use datalib_search_index::{Names, Passage};
use datalib_unified_grid_and_search_index::hits::Quote;
use datalib_unified_grid_and_search_index::repo::DocumentStore;

/// One document as its reader is sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spelled {
    pub nodes: Vec<Node>,
}

/// Each document `where_kept` names, spelled from its store, each source's
/// store opened once at the commit the grid index read. A document its
/// store no longer holds there is left out; a store that will not open is
/// an error for the whole batch, since every document of it would be.
pub fn spell(
    root: &Path,
    where_kept: &HashMap<String, DocumentStore>,
) -> Result<HashMap<String, Spelled>> {
    let mut by_store: BTreeMap<&DocumentStore, Vec<&str>> = BTreeMap::new();
    for (document, kept) in where_kept {
        by_store.entry(kept).or_default().push(document.as_str());
    }
    let mut out = HashMap::with_capacity(where_kept.len());
    for (kept, documents) in by_store {
        let source_id = &kept.source_id;
        let Some(store) = open_where_indexed(root, kept)? else {
            continue;
        };
        let read = documents.iter().try_for_each(|&document| {
            if let Some(nodes) = store.document(document)? {
                out.insert(document.to_string(), Spelled { nodes });
            }
            anyhow::Ok(())
        });
        store.close();
        read.with_context(|| format!("read documents from {source_id}'s render store"))?;
    }
    Ok(out)
}

/// What is wanted of each document, as plain words, by document. Each
/// source's store is opened once, at the commit the grid index read, and
/// drawn with the `names` it was indexed with. Text its store does not
/// hold is left out.
pub fn quoted_texts(
    root: &Path,
    where_kept: &HashMap<String, DocumentStore>,
    mut names: HashMap<String, Names>,
    wanted: &[(String, Wanted)],
) -> Result<HashMap<String, Says>> {
    let mut by_store: BTreeMap<&DocumentStore, Vec<&(String, Wanted)>> = BTreeMap::new();
    for quote in wanted {
        if let Some(kept) = where_kept.get(&quote.0) {
            by_store.entry(kept).or_default().push(quote);
        }
    }
    let mut out = HashMap::with_capacity(wanted.len());
    for (kept, quotes) in by_store {
        let source_id = &kept.source_id;
        let Some(store) = open_where_indexed(root, kept)? else {
            continue;
        };
        let store = store.drawn_with(names.remove(source_id).unwrap_or_default());
        let read = quoted_in(&store, &quotes);
        store.close();
        out.extend(read.with_context(|| format!("read quotes from {source_id}'s render store"))?);
    }
    Ok(out)
}

/// The texts a quote is made of: all that an item says, a chunk, or both.
pub struct Wanted {
    pub item: Option<String>,
    pub passage: Option<Passage>,
}

impl Wanted {
    pub fn by(quote: &Quote) -> Self {
        Self {
            item: quote.item().map(String::from),
            passage: quote.passage(),
        }
    }
}

/// What a store says for a [`Wanted`].
#[derive(Default)]
pub struct Says {
    pub item: Option<String>,
    pub chunk: Option<String>,
}

fn quoted_in(
    store: &IndexedMarkdownStore,
    quotes: &[&(String, Wanted)],
) -> Result<HashMap<String, Says>> {
    let (mut documents, mut items, mut passages) = (Vec::new(), Vec::new(), Vec::new());
    for (document, wanted) in quotes {
        if let Some(item) = &wanted.item {
            documents.push(document.clone());
            items.push(item.clone());
        }
        let passage = wanted.passage.clone();
        passages.extend(passage.map(|passage| (document.clone(), passage)));
    }
    let mut out: HashMap<String, Says> = HashMap::new();
    if !passages.is_empty() {
        for (document, chunk) in store.passages(&passages)? {
            out.entry(document).or_default().chunk = Some(chunk);
        }
    }
    if !items.is_empty() {
        let says: HashMap<String, String> =
            store.item_texts(&documents, &items)?.into_iter().collect();
        for (document, item) in documents.into_iter().zip(items) {
            if let Some(item) = says.get(&item) {
                out.entry(document).or_default().item = Some(item.clone());
            }
        }
    }
    Ok(out)
}

/// A page of `document` (`IndexedMarkdownStore::document_page`), from its
/// store at the commit the grid index read. `None` when the index names no
/// store for it, or that store does not hold it there.
pub fn page(
    root: &Path,
    where_kept: &HashMap<String, DocumentStore>,
    document: &str,
    ask: PageAsk,
    limit: usize,
) -> Result<Option<DocumentPage>> {
    let Some(kept) = where_kept.get(document) else {
        return Ok(None);
    };
    let Some(store) = open_where_indexed(root, kept)? else {
        return Ok(None);
    };
    let read = store.document_page(document, ask, limit);
    store.close();
    read.with_context(|| format!("read a page of {document}"))
}

fn open_where_indexed(root: &Path, kept: &DocumentStore) -> Result<Option<IndexedMarkdownStore>> {
    let rendered = datalib_etl::layout::render_markdown_root(root, &kept.source_id);
    IndexedMarkdownStore::open_at_index_cursor(&rendered, &kept.commit, kept.tree.as_deref())
        .with_context(|| format!("open {}'s render store at {}", kept.source_id, kept.commit))
}
