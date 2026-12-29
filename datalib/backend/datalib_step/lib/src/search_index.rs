//! The search index (datalib/backend/search_index/README.md): what the
//! `unified_grid_and_search_index` step's keyword pass and sweep, and
//! each source's `embed`, do with it. The keyword pass needs no model.
//! An `embed` cuts each document the keyword index holds into chunks and
//! files them beside the vectors, then embeds the chunks with none; it
//! opens the tokenizer only when a document needs cutting, and the model
//! only when a chunk needs a vector.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::modal::{self, Route, What};
use crate::modal_run::{self, Job, Modal};
use anyhow::{anyhow, Context, Result};
use datalib_embedder::{Device, Embedder};
use datalib_etl::progress::{Progress, RunBar};
use datalib_etl::stop::StopFlag;
use datalib_etl_render::grid_index;
use datalib_etl_render::indexed_markdown::{self, Changed, Changes, IndexedMarkdownStore};
use datalib_runtime::layout;
#[cfg(test)]
use datalib_search_index::text::{self, Piece};
use datalib_search_index::{
    ChangedNodes, ChunkedDoc, FiledChunk, Index, IndexDoc, IndexKey, InferenceCache, Names,
    OwedChunk, ReadAt,
};
use sqlx::SqlitePool;

/// Documents read and indexed together, one transaction each.
const DOCUMENT_BATCH: usize = 200;
/// Chunks embedded between two writes to the cache, and two checks for a stop.
const CHUNK_BATCH: usize = 32;

/// The model's tokenizer as the chunker counts with it: where each of a
/// text's tokens ends ([`datalib_search_index::chunk::TokenEnds`]).
pub(crate) type Cutter = Box<dyn Fn(&str) -> Result<Vec<usize>> + Send + Sync>;

/// What a keyword pass or an embed did, for its log line.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Done {
    pub(crate) put: usize,
    pub(crate) removed: usize,
    /// Documents an embed cut into chunks, new or changed since it last did.
    pub(crate) cut: usize,
    /// Chunks the cache had no vector for when the embed began.
    pub(crate) owed: usize,
    pub(crate) embedded: usize,
    /// Documents whose file and render store disagree, so they are left for
    /// the next pass: the render is mid-write, or the file was touched.
    pub(crate) left_for_next_pass: usize,
    /// Chunks longer than the model's context, cut to fit before they were
    /// embedded: dense text, code or encoded data, whose tail is lost.
    pub(crate) truncated: usize,
    /// The text the model read, and how long it took: the embed's speed.
    pub(crate) prompt_bytes: usize,
    pub(crate) embed_time: Duration,
}

impl Done {
    fn add(&mut self, batch: &Embedded) {
        self.embedded += batch.vectors.len();
        self.truncated += batch.truncated;
        self.prompt_bytes += batch.prompt_bytes;
        self.embed_time += batch.took;
    }

    /// Chunks and kilobytes of prompt text a second of the model's time,
    /// or `None` before it has embedded anything.
    pub(crate) fn rate(&self) -> Option<(f64, f64)> {
        let secs = self.embed_time.as_secs_f64();
        (self.embedded > 0 && secs > 0.0).then(|| {
            (
                self.embedded as f64 / secs,
                self.prompt_bytes as f64 / 1000.0 / secs,
            )
        })
    }
}

/// One batch's vectors, and what it cost the model.
struct Embedded {
    vectors: Vec<(String, Vec<f32>)>,
    truncated: usize,
    prompt_bytes: usize,
    took: Duration,
}

/// What the index calls whoever a source's records name by handle alone.
#[derive(Debug, Clone, Default)]
pub(crate) enum Naming {
    /// Nothing: it holds what the record says.
    #[default]
    Nobody,
    /// What the source's own card calls them.
    BySource,
    /// What the contact a person linked them to is called, else their card.
    ByContact(Names),
}

impl Naming {
    fn names(&self, store: &IndexedMarkdownStore) -> Result<Names> {
        Ok(match self {
            Naming::Nobody => Names::default(),
            Naming::BySource => store.names_on_cards()?,
            Naming::ByContact(contacts) => store.names_on_cards()?.or_as(contacts),
        })
    }
}

/// `IndexedMarkdownStore::index_docs` off the runtime, opening the store at
/// its head and drawing with the `names` the index has.
async fn draw_batch(
    root: &Path,
    group: &str,
    names: &Names,
    uuids: Vec<String>,
) -> Result<Vec<IndexDoc>> {
    let render_root = datalib_etl::layout::render_markdown_root(root, group);
    let group = group.to_string();
    let names = names.clone();
    off_the_runtime(move || {
        let Some(store) = IndexedMarkdownStore::open_for_reading(&render_root, None)? else {
            return Ok(Vec::new());
        };
        let store = store.drawn_with(names);
        let out = store.index_docs(&group, &uuids);
        store.close();
        out
    })
    .await
}

/// A source's render store, as a keyword pass finds it.
enum Rendered {
    /// A source in the config whose render has not run yet has no file; it
    /// is read as a store with nothing in it, like the grid pass does.
    NotYet,
    /// At the commit the grid index copied its rows from, so the words
    /// indexed are those rows', and what the index says is under a node
    /// is what this store says.
    Store(Arc<IndexedMarkdownStore>),
    /// Another build's, which its source's next render rewrites.
    InAnotherShape(anyhow::Error),
    /// The grid pass could not copy it.
    NotCopied,
}

async fn open_rendered(
    root: &Path,
    group: &str,
    naming: &Naming,
    grid: &SqlitePool,
) -> Result<Rendered> {
    let render_root = datalib_etl::layout::render_markdown_root(root, group);
    if !indexed_markdown::path_for(&render_root).is_file() {
        return Ok(Rendered::NotYet);
    }
    let Some(cursor) = grid_index::load_source_cursors(grid).await?.remove(group) else {
        return Ok(Rendered::NotCopied);
    };
    let naming = naming.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let Some(store) = IndexedMarkdownStore::open_at_index_cursor(
            &render_root,
            &cursor.commit,
            cursor.tree.as_deref(),
        )?
        else {
            return Ok(None);
        };
        match naming.names(&store) {
            Ok(names) => Ok(Some(store.drawn_with(names))),
            Err(e) => {
                store.close();
                Err(e)
            }
        }
    })
    .await
    .context("render store open panicked")?;
    match opened {
        Ok(store) => Ok(store.map_or(Rendered::NotYet, |s| Rendered::Store(Arc::new(s)))),
        Err(e) if datalib_store_meta::other_shape(&e).is_some() => Ok(Rendered::InAnotherShape(e)),
        Err(e) => Err(e),
    }
}

async fn close_rendered(store: Arc<IndexedMarkdownStore>) -> Result<()> {
    let Some(store) = Arc::into_inner(store) else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || store.close())
        .await
        .context("render store close panicked")
}

/// Empties the keyword index when the passes over `searched` would
/// rewrite all of it, as after a change of the index text's version:
/// clearing each batch's old rows out of FTS5 took longer than writing
/// the new ones. Until its pass has run, a source is found by neither its
/// words nor its meaning. A source whose render store no pass can read yet
/// would stay that way, so while there is one nothing is emptied. Whether
/// it emptied the index.
pub(crate) async fn empty_if_all_owed(root: &Path, searched: &[String]) -> Result<bool> {
    let path = layout::grid_index_db(root);
    let Some(grid) = grid_index::open_for_reading(&path).await? else {
        return Ok(false);
    };
    let index = match Index::open(&path).await {
        Ok(index) => index,
        Err(e) => {
            grid.close().await;
            return Err(e);
        }
    };
    let out = async {
        if !index.every_document_drawn_otherwise().await? {
            return Ok(false);
        }
        for source in searched {
            match open_rendered(root, source, &Naming::Nobody, &grid).await? {
                Rendered::NotYet => {}
                Rendered::Store(store) => close_rendered(store).await?,
                Rendered::InAnotherShape(_) | Rendered::NotCopied => return Ok(false),
            }
        }
        index.empty().await?;
        Ok(true)
    }
    .await;
    index.close().await;
    grid.close().await;
    out
}

/// One source's documents in the search index, brought in line with its
/// render store: the `unified_grid_and_search_index` step's keyword pass,
/// once per searched source, after the grid pass. The store is read at the
/// commit the grid pass copied for the whole pass, and a source whose
/// store and text version are where its last finished pass left them is
/// not read at all, unless `naming` calls someone by another name than it
/// did. A source not rendered yet has no store, and nothing of it is
/// indexed.
pub(crate) async fn update_keywords(
    root: &Path,
    group: &str,
    naming: &Naming,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let Some(grid) = grid_index::open_for_reading(&layout::grid_index_db(root)).await? else {
        return Ok(Done::default());
    };
    let out = update_keywords_beside(&grid, root, group, naming, progress, stop).await;
    grid.close().await;
    out
}

async fn update_keywords_beside(
    grid: &SqlitePool,
    root: &Path,
    group: &str,
    naming: &Naming,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let store = match open_rendered(root, group, naming, grid).await? {
        Rendered::NotYet => None,
        Rendered::Store(store) => Some(store),
        // The grid pass files it as the source's problem, saying what
        // to run; the search keeps the source as it had it until then.
        Rendered::InAnotherShape(e) => {
            tracing::debug!(group, error = %format!("{e:#}"), "left as the search had it");
            return Ok(Done::default());
        }
        Rendered::NotCopied => {
            tracing::debug!(group, "not in the grid index; left as the search had it");
            return Ok(Done::default());
        }
    };
    let index = Index::open(&layout::grid_index_db(root)).await;
    let out = match index {
        Ok(index) => {
            let out = keyword_pass(&index, grid, group, store.clone(), progress, stop).await;
            index.close().await;
            out
        }
        Err(e) => Err(e),
    };
    if let Some(store) = store {
        close_rendered(store).await?;
    }
    out
}

/// Where a pass over `store` reads: its commit and that commit's tree,
/// and the text version every document is drawn with. `None` with no
/// store to read.
fn read_at(store: Option<&IndexedMarkdownStore>) -> Result<Option<ReadAt>> {
    let Some((store, pin)) = store.and_then(|s| Some((s, s.pin()?))) else {
        return Ok(None);
    };
    let commit = pin.commit().to_string();
    Ok(Some(ReadAt {
        tree: Some(store.tree_of(&commit)?),
        commit,
        text_version: datalib_search_index::text::INDEX_TEXT_VERSION,
    }))
}

/// What a source's keyword pass has to do to the index.
#[derive(Default)]
struct Work {
    /// Documents to file whole: new, or something every one of their rows
    /// says changed.
    whole: Vec<String>,
    /// Documents of which only these pieces changed.
    changed: Vec<ChangedNodes>,
    remove: Vec<String>,
}

/// Everything the index holds of `group` that is not what `store` says,
/// found by reading both whole.
async fn owed_of_all(
    index: &Index,
    store: Option<&Arc<IndexedMarkdownStore>>,
    group: &str,
) -> Result<Work> {
    let rendered = match store {
        None => BTreeMap::new(),
        Some(store) => {
            let store = Arc::clone(store);
            off_the_runtime(move || store.index_keys()).await?
        }
    };
    let owed = datalib_search_index::owed(&rendered, &index.indexed(group).await?);
    Ok(Work {
        whole: owed.put,
        remove: owed.remove,
        ..Work::default()
    })
}

/// The same, of what the store's change list names: each piece that
/// changed, and each document under a node whose name or place its own
/// words are found by ([`grid_index::nodes_under`]).
async fn owed_since(
    index: &Index,
    store: &Arc<IndexedMarkdownStore>,
    grid: &SqlitePool,
    group: &str,
    changed: &Changed,
) -> Result<Work> {
    let mut touched = changed.documents_touched();
    touched.extend(grid_index::nodes_under(grid, &changed.look_under()).await?);
    let touched: Vec<String> = touched.into_iter().collect();
    let held = index.indexed_in(group, &touched).await?;
    let frames = {
        let (store, source) = (Arc::clone(store), group.to_string());
        off_the_runtime(move || store.index_frames(&source, &touched)).await?
    };
    let mut pieces: HashMap<&str, Vec<String>> = HashMap::new();
    for (uuid, change) in &changed.nodes {
        for document in &change.documents {
            pieces.entry(document).or_default().push(uuid.clone());
        }
    }
    let rendered: HashSet<&str> = frames.iter().map(|d| d.document_uuid.as_str()).collect();
    let mut work = Work {
        remove: held
            .keys()
            .filter(|uuid| !rendered.contains(uuid.as_str()))
            .cloned()
            .collect(),
        ..Work::default()
    };
    for doc in frames {
        match held.get(&doc.document_uuid) {
            Some((key, _)) if *key == doc.key => {}
            Some((_, frame)) if *frame == doc.frame() => {
                let uuids = pieces.remove(doc.document_uuid.as_str());
                work.changed.push(ChangedNodes {
                    uuids: uuids.unwrap_or_default(),
                    doc,
                });
            }
            _ => work.whole.push(doc.document_uuid),
        }
    }
    Ok(work)
}

async fn off_the_runtime<T: Send + 'static>(
    read: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(read)
        .await
        .context("render store read panicked")?
}

async fn keyword_pass(
    index: &Index,
    grid: &SqlitePool,
    group: &str,
    store: Option<Arc<IndexedMarkdownStore>>,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let mut done = Done::default();
    let reading = match &store {
        None => None,
        Some(store) => {
            let store = Arc::clone(store);
            off_the_runtime(move || read_at(Some(&store))).await?
        }
    };
    let last = index.read_at(group).await?;
    let names = store.as_ref().map(|s| s.index_names().clone());
    let names = names.unwrap_or_default();
    let named_as_before = index.names(group).await? == names;
    if reading.is_some() && last == reading && named_as_before {
        return Ok(done);
    }
    // From the commit the last finished pass read, when it drew the text
    // as this build does, with the same names. Any document may name
    // someone, so another name is every document's to look at; one whose
    // chunks come out the same keeps their vectors.
    let since = last.filter(|at| {
        named_as_before && at.text_version == datalib_search_index::text::INDEX_TEXT_VERSION
    });
    let changes = match &store {
        None => Changes::Whole,
        Some(store) => {
            let store = Arc::clone(store);
            off_the_runtime(move || {
                store.changes_since(
                    since
                        .as_ref()
                        .map(|at| (at.commit.as_str(), at.tree.as_deref())),
                )
            })
            .await?
        }
    };
    // The commit the last pass read is cleared first, so a pass cut short
    // is never taken for a finished one.
    index.set_read_at(group, None).await?;
    if !named_as_before {
        index.set_names(group, &names).await?;
    }
    let work = match (&changes, &store) {
        (Changes::Since(changed), Some(store)) => {
            owed_since(index, store, grid, group, changed).await?
        }
        _ => owed_of_all(index, store.as_ref(), group).await?,
    };
    progress.set_message(&format!("search index: keywords for {group}"));
    progress.set_length(Some((work.whole.len() + work.changed.len()) as u64));
    let mut cut_short = false;
    if let Some(store) = &store {
        for uuids in work.whole.chunks(DOCUMENT_BATCH) {
            if stop.requested() {
                cut_short = true;
                break;
            }
            let (store, source) = (Arc::clone(store), group.to_string());
            let uuids = uuids.to_vec();
            let docs = off_the_runtime(move || store.index_docs(&source, &uuids)).await?;
            index.put(&docs).await?;
            done.put += docs.len();
            progress.inc(docs.len() as u64);
        }
        for changed in work.changed.chunks(DOCUMENT_BATCH) {
            if stop.requested() {
                cut_short = true;
                break;
            }
            let (store, mut changed) = (Arc::clone(store), changed.to_vec());
            let changed = off_the_runtime(move || {
                store.draw_changed(&mut changed)?;
                Ok(changed)
            })
            .await?;
            index.put_nodes(&changed).await?;
            done.put += changed.len();
            progress.inc(changed.len() as u64);
        }
    }
    index.remove(&work.remove).await?;
    done.removed = work.remove.len();
    if !cut_short {
        index.set_read_at(group, reading.as_ref()).await?;
    }
    Ok(done)
}

/// What the embed pass asks of a model: each prompt's vector, cut to fit
/// its context, and whether it had to be.
pub trait EmbedPrompt: Send + 'static {
    fn embed_fitted_many(&mut self, prompts: &[String]) -> Result<Vec<(Vec<f32>, bool)>>;
}

impl EmbedPrompt for Embedder {
    fn embed_fitted_many(&mut self, prompts: &[String]) -> Result<Vec<(Vec<f32>, bool)>> {
        Embedder::embed_fitted_many(self, prompts)
    }
}

/// `<group>/embed`'s half: every document of this source the keyword
/// index holds cut into chunks and filed, then every chunk the inference
/// cache has no vector for embedded and cached, here or on Modal. The
/// model's file is put in place, and its tokenizer and weights opened,
/// only when a document needs cutting or a chunk a vector.
pub(crate) async fn embed(
    root: &Path,
    group: &str,
    model: crate::index_steps::ModelFile,
    on_modal: Option<Modal>,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let for_cutting = model.clone();
    let cutter = move || -> Result<Cutter> {
        let tokenizer = datalib_embedder::Tokenizer::open(&for_cutting.path()?)?;
        Ok(Box::new(move |text: &str| tokenizer.ends(text)))
    };
    let library = root.to_path_buf();
    let open = move || {
        let embedder = open_timed(&library, &model.path()?)?;
        let batching = embedder.batching();
        tracing::info!(
            device = %embedder.device(),
            cuda = datalib_embedder::cuda_module_report().unwrap_or("not looked for"),
            prompts_per_call = batching.prompts,
            tokens_per_call = batching.tokens,
            "loaded the search model"
        );
        Ok(embedder)
    };
    embed_with(root, group, cutter, open, on_modal, progress, stop).await
}

/// The model on this machine's best device, and how long it took kept, so
/// that the app can say when it is always slow.
pub(crate) fn open_timed(root: &Path, model: &Path) -> Result<Embedder> {
    let started = Instant::now();
    let embedder = Embedder::open(model, Device::Best, 0)?;
    let took = started.elapsed();
    if let Err(e) = datalib_runtime::model_starts::record(root, &embedder.device(), took) {
        tracing::warn!("keep how long the search model took to start: {e}");
    }
    Ok(embedder)
}

/// [`embed`] with the tokenizer `cutter` opens and the model `open`
/// loads, each called only when it is needed.
async fn embed_with<E: EmbedPrompt>(
    root: &Path,
    group: &str,
    cutter: impl FnOnce() -> Result<Cutter> + Send + 'static,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    on_modal: Option<Modal>,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let Some(reader) = datalib_unified_grid_and_search_index::search_index::open(root).await?
    else {
        return Ok(Done::default());
    };
    let indexed = reader.documents_of(group).await;
    let finished = reader.pass_finished(group).await;
    let names = reader.names(group).await;
    reader.close().await;
    let (indexed, finished, names) = (indexed?, finished?, names?);
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    // Documents cut and chunks embedded on one bar: the runner keeps one
    // total and one count per step (`dag/README.md` § "One bar per step").
    let bar = RunBar::new(progress, 0);
    let out: Result<Done> = async {
        let cut = cut_owed(
            &cache, root, group, &names, &indexed, finished, cutter, progress, &bar, stop,
        )
        .await?;
        if stop.requested() {
            return Ok(cut);
        }
        let embedded = embed_into(
            &cache, root, group, &names, open, on_modal, progress, &bar, stop,
        )
        .await?;
        Ok(Done {
            cut: cut.cut,
            removed: cut.removed,
            left_for_next_pass: cut.left_for_next_pass + embedded.left_for_next_pass,
            ..embedded
        })
    }
    .await;
    // An embed that failed or was stopped embedded some of it too.
    let marked = mark_embedded(&cache, root, group).await;
    cache.close().await;
    let done = out?;
    marked?;
    Ok(done)
}

/// Marks in the search index each document of `group` whose every chunk
/// has a vector. It looks at every one not marked already, so what an
/// embed that was killed did, and what was embedded before the keyword
/// index was built again, is marked by the next.
async fn mark_embedded(cache: &InferenceCache, root: &Path, group: &str) -> Result<()> {
    let Some(reader) = datalib_unified_grid_and_search_index::search_index::open(root).await?
    else {
        return Ok(());
    };
    let unmarked = reader.not_embedded(group).await;
    reader.close().await;
    let whole = cache
        .embedded_whole(&datalib_search_index::model_key(), &unmarked?)
        .await?;
    set_embedded(root, &whole, true).await
}

/// Marks these documents embedded, or not, and counts them up the tree
/// (`node_counts`). The runner runs no `embed` beside the index step.
async fn set_embedded(root: &Path, documents: &[String], embedded: bool) -> Result<()> {
    if documents.is_empty() {
        return Ok(());
    }
    let index = Index::open(&layout::grid_index_db(root)).await?;
    let out = async {
        index.set_embedded(documents, embedded).await?;
        grid_index::count_searched(index.pool()).await
    }
    .await;
    index.close().await;
    out
}

/// Marks what the cache holds of every source, for a library whose vectors
/// no `embed` filed: a fixture's.
pub async fn mark_every_source_embedded(root: &Path) -> Result<()> {
    let Some(grid) = grid_index::open_for_reading(&layout::grid_index_db(root)).await? else {
        return Ok(());
    };
    let sources = grid_index::load_source_cursors(&grid).await;
    grid.close().await;
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    let out = async {
        for source in sources?.keys() {
            mark_embedded(&cache, root, source).await?;
        }
        Ok(())
    }
    .await;
    cache.close().await;
    out
}

/// Cuts into chunks, and files, every document of `group` the keyword
/// index holds (`indexed`, `document_uuid → key`) that was not
/// cut from the rendering it holds, and deletes the filed chunks of the
/// ones it no longer holds once its keyword pass has `finished`: a pass
/// cut short, over an index emptied for a new shape, has not put back
/// what it will, and deleting those would cost their vectors at the next
/// sweep. `cutter` is called only when a document is owed.
#[allow(clippy::too_many_arguments)]
async fn cut_owed(
    cache: &InferenceCache,
    root: &Path,
    group: &str,
    names: &Names,
    indexed: &BTreeMap<String, IndexKey>,
    finished: bool,
    cutter: impl FnOnce() -> Result<Cutter> + Send + 'static,
    progress: &Progress,
    bar: &RunBar,
    stop: &StopFlag,
) -> Result<Done> {
    let mut done = Done::default();
    let model = datalib_search_index::model_key();
    let filed = cache.chunked(&model, group).await?;
    let owed = datalib_search_index::owed(indexed, &filed);
    // Marked, and yet not here: the model or the cache is new.
    let never_cut: Vec<String> = owed
        .put
        .iter()
        .filter(|uuid| !filed.contains_key(*uuid))
        .cloned()
        .collect();
    set_embedded(root, &never_cut, false).await?;
    if finished {
        cache.delete_chunked(&owed.remove).await?;
        done.removed = owed.remove.len();
    } else if !owed.remove.is_empty() {
        tracing::info!(
            group,
            documents = owed.remove.len(),
            "the keyword pass has not finished; their chunks are kept until it does"
        );
    }
    if owed.put.is_empty() {
        return Ok(done);
    }
    progress.set_message("search index: cutting chunks");
    bar.expect(owed.put.len() as u64);
    let cutter: Arc<Cutter> = Arc::new(
        tokio::task::spawn_blocking(cutter)
            .await
            .context("tokenizer open panicked")??,
    );
    for batch in owed.put.chunks(DOCUMENT_BATCH) {
        if stop.requested() {
            break;
        }
        let drawn = draw_batch(root, group, names, batch.to_vec()).await?;
        // A document drawn from another rendering than the index holds is
        // cut once the keyword pass has taken that rendering.
        let in_indexed_rendering: Vec<IndexDoc> = drawn
            .into_iter()
            .filter(|d| indexed.get(&d.document_uuid) == Some(&d.key))
            .collect();
        done.left_for_next_pass += batch.len() - in_indexed_rendering.len();
        let uuids: Vec<String> = in_indexed_rendering
            .iter()
            .map(|d| d.document_uuid.clone())
            .collect();
        let filed = cache.cut_nodes(&model, &uuids).await?;
        let cut = cut_batch(Arc::clone(&cutter), in_indexed_rendering, filed).await?;
        cache.file_chunks(&model, &cut).await?;
        done.cut += cut.len();
        bar.did(batch.len() as u64);
    }
    Ok(done)
}

/// `docs` cut into chunks on every core, off the runtime, in the order
/// given: of each, the nodes whose hash `filed` (`document_uuid → node
/// uuid → hash`) does not hold.
async fn cut_batch(
    cutter: Arc<Cutter>,
    docs: Vec<IndexDoc>,
    filed: HashMap<String, HashMap<String, String>>,
) -> Result<Vec<ChunkedDoc>> {
    let none = HashMap::new();
    tokio::task::spawn_blocking(move || {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(docs.len().max(1));
        let next = AtomicUsize::new(0);
        let mut out: Vec<(usize, ChunkedDoc)> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    s.spawn(|| {
                        let mut mine = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(doc) = docs.get(i) else {
                                return Ok::<_, anyhow::Error>(mine);
                            };
                            let held = filed.get(&doc.document_uuid).unwrap_or(&none);
                            let cut = ChunkedDoc::cut_changed(doc, held, &**cutter)
                                .with_context(|| format!("cut document {}", doc.document_uuid))?;
                            mine.push((i, cut));
                        }
                    })
                })
                .collect();
            let mut all = Vec::with_capacity(docs.len());
            for worker in workers {
                all.extend(worker.join().map_err(|_| anyhow!("cutting panicked"))??);
            }
            Ok::<_, anyhow::Error>(all)
        })?;
        out.sort_by_key(|(i, _)| *i);
        Ok(out.into_iter().map(|(_, doc)| doc).collect())
    })
    .await
    .context("cutting panicked")?
}

/// Each owed hash once, under the first document that names it:
/// `document_uuid → its chunks to embed`, node by node.
type OwedByDoc = BTreeMap<String, Vec<OwedChunk>>;

/// Every chunk of `group` filed in the cache with no vector, embedded and
/// cached. `open` is called only when one is owed here.
#[allow(clippy::too_many_arguments)]
async fn embed_into<E: EmbedPrompt>(
    cache: &InferenceCache,
    root: &Path,
    group: &str,
    names: &Names,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    on_modal: Option<Modal>,
    progress: &Progress,
    bar: &RunBar,
    stop: &StopFlag,
) -> Result<Done> {
    let mut done = Done::default();
    let model = datalib_search_index::model_key();
    let mut by_doc: OwedByDoc = BTreeMap::new();
    let mut queued = HashSet::new();
    for owed in cache.owed_chunks(&model, group).await? {
        if queued.insert(owed.chunk.hash.clone()) {
            by_doc
                .entry(owed.document_uuid.clone())
                .or_default()
                .push(owed);
        }
    }
    if queued.is_empty() {
        return Ok(done);
    }
    done.owed = queued.len();
    bar.expect(queued.len() as u64);
    if let Some(on_modal) = on_modal {
        if modal::route(Some(on_modal.threshold), queued.len()) == Route::Modal {
            progress.set_message("search index: embedding on Modal");
            return embed_on_modal(
                cache,
                root,
                group,
                names,
                &by_doc,
                queued.len(),
                on_modal,
                progress,
                bar,
                stop,
            )
            .await;
        }
    }
    progress.set_message("search index: embedding");

    let mut embedder = Some(
        tokio::task::spawn_blocking(open)
            .await
            .context("embedder open panicked")??,
    );
    let mut pending: Vec<(String, String)> = Vec::new();
    let mut result = Ok(());
    let owing: Vec<String> = by_doc.keys().cloned().collect();
    'docs: for uuids in owing.chunks(DOCUMENT_BATCH) {
        for doc in draw_batch(root, group, names, uuids.to_vec()).await? {
            let Some(prompts) = prompts_for(&doc, &by_doc[doc.document_uuid.as_str()])? else {
                done.left_for_next_pass += 1;
                continue;
            };
            pending.extend(prompts);
            while pending.len() >= CHUNK_BATCH || (!pending.is_empty() && stop.requested()) {
                let batch: Vec<_> = pending.drain(..pending.len().min(CHUNK_BATCH)).collect();
                match embed_batch(&mut embedder, batch).await {
                    Ok(batch) => {
                        cache.put(&model, &batch.vectors).await?;
                        done.add(&batch);
                        bar.did(batch.vectors.len() as u64);
                    }
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
                if stop.requested() {
                    break;
                }
            }
            if result.is_err() || stop.requested() {
                break 'docs;
            }
        }
    }
    if result.is_ok() && !pending.is_empty() && !stop.requested() {
        result = match embed_batch(&mut embedder, std::mem::take(&mut pending)).await {
            Ok(batch) => {
                let put = cache.put(&model, &batch.vectors).await;
                done.add(&batch);
                bar.did(batch.vectors.len() as u64);
                put
            }
            Err(e) => Err(e),
        };
    }
    result.map(|()| done)
}

/// Every owed chunk sent to Modal (`crate::modal_run`): prompts out as the
/// documents are read, vectors into the cache as each slice returns.
#[allow(clippy::too_many_arguments)]
async fn embed_on_modal(
    cache: &InferenceCache,
    root: &Path,
    group: &str,
    names: &Names,
    by_doc: &OwedByDoc,
    owed: usize,
    on_modal: Modal,
    progress: &Progress,
    bar: &RunBar,
    stop: &StopFlag,
) -> Result<Done> {
    let model = datalib_search_index::model_key();
    let job = Job {
        what: What::Chunks,
        group,
        owed,
        expected: by_doc
            .values()
            .flatten()
            .map(|o| modal::expected_work(chunk_bytes(&o.chunk)))
            .sum(),
        model: model.clone(),
        on_modal,
        progress,
        stop,
    };
    let feed = |mut feeder: modal_run::Feeder| async move {
        let mut left_for_next_pass = 0;
        let mut prompt_bytes = 0;
        let owing: Vec<String> = by_doc.keys().cloned().collect();
        'docs: for uuids in owing.chunks(DOCUMENT_BATCH) {
            for doc in draw_batch(root, group, names, uuids.to_vec()).await? {
                if stop.requested() {
                    break 'docs;
                }
                let filed = &by_doc[doc.document_uuid.as_str()];
                let Some(prompts) = prompts_for(&doc, filed)? else {
                    left_for_next_pass += 1;
                    continue;
                };
                for ((hash, prompt), owed) in prompts.into_iter().zip(filed) {
                    prompt_bytes += prompt.len();
                    let bytes = chunk_bytes(&owed.chunk);
                    let line = modal::request_line(&hash, &prompt);
                    feeder
                        .send(line, bytes, modal::expected_work(bytes))
                        .await?;
                }
            }
        }
        Ok((feeder, (left_for_next_pass, prompt_bytes)))
    };
    let model = &model;
    let keep = |answers: Vec<modal_run::Answer>| async move {
        let vectors: Vec<(String, Vec<f32>)> =
            answers.into_iter().map(|a| (a.hash, a.vector)).collect();
        cache.put(model, &vectors).await?;
        bar.did(vectors.len() as u64);
        Ok(())
    };
    let ran = modal_run::run(job, feed, keep).await?;
    let (left_for_next_pass, prompt_bytes) = ran.fed.unwrap_or_default();
    Ok(Done {
        owed,
        embedded: ran.embedded,
        truncated: ran.truncated,
        embed_time: ran.took,
        left_for_next_pass,
        prompt_bytes,
        ..Done::default()
    })
}

/// How long a chunk is, in bytes of its document's text.
fn chunk_bytes(filed: &FiledChunk) -> usize {
    filed.chunk.end.saturating_sub(filed.chunk.start)
}

/// `(hash, prompt)` for each of `owed`'s chunks of `doc`, made from the
/// spans filed for it with no tokenizer, or `None` when the document is
/// no longer the rendering they were cut from, or a chunk's node is no
/// longer what it was cut from: the next embed cuts it again.
fn prompts_for(doc: &IndexDoc, owed: &[OwedChunk]) -> Result<Option<Vec<(String, String)>>> {
    if owed.iter().any(|o| o.key != doc.key) {
        return Ok(None);
    }
    let nodes: HashMap<&str, datalib_search_index::IndexNode> =
        doc.nodes().into_iter().map(|n| (n.uuid, n)).collect();
    let mut out = Vec::with_capacity(owed.len());
    for run in owed.chunk_by(|a, b| a.chunk.node == b.chunk.node) {
        let Some(node) = nodes.get(run[0].chunk.node.as_str()) else {
            return Ok(None);
        };
        if node.hash() != run[0].node_hash {
            return Ok(None);
        }
        let spans: Vec<_> = run.iter().map(|o| o.chunk.chunk).collect();
        let prompted = node.prompts(&spans)?;
        if prompted
            .iter()
            .zip(run)
            .any(|(p, o)| p.hash != o.chunk.hash)
        {
            return Ok(None);
        }
        out.extend(prompted.into_iter().map(|p| (p.hash, p.prompt)));
    }
    Ok(Some(out))
}

/// Each prompt's vector, and how many had to be cut to fit the context.
async fn embed_batch<E: EmbedPrompt>(
    embedder: &mut Option<E>,
    batch: Vec<(String, String)>,
) -> Result<Embedded> {
    let mut e = embedder.take().context("the embedder is gone")?;
    let prompt_bytes = batch.iter().map(|(_, prompt)| prompt.len()).sum();
    let started = Instant::now();
    let (e, out) = tokio::task::spawn_blocking(move || {
        let (hashes, prompts): (Vec<String>, Vec<String>) = batch.into_iter().unzip();
        let out = e.embed_fitted_many(&prompts).map(|embedded| {
            let cut = embedded.iter().filter(|(_, truncated)| *truncated).count();
            let vectors = hashes.into_iter().zip(embedded.into_iter().map(|(v, _)| v));
            (vectors.collect(), cut)
        });
        (e, out)
    })
    .await
    .context("embedding panicked")?;
    let took = started.elapsed();
    *embedder = Some(e);
    out.map(|(vectors, truncated)| Embedded {
        vectors,
        truncated,
        prompt_bytes,
        took,
    })
}

/// The `unified_grid_and_search_index` step's sweep, after its keyword
/// passes: deletes the filed chunks and images of every source it does
/// not search, then every vector, chunk, image and vectors file of a
/// model not kept (`datalib_search_index::kept_models`) and, once enough has
/// been discarded, every vector nothing filed for its model names
/// (`InferenceCache::sweep`). Returns how many vectors went.
/// Touches nothing that does not exist yet.
pub(crate) async fn sweep(root: &Path, searched: &[String]) -> Result<u64> {
    let cache_path = layout::inference_cache_db(root);
    if !cache_path.exists() {
        return Ok(0);
    }
    let cache = InferenceCache::open(&cache_path).await?;
    let gone = async {
        cache.keep_chunked_sources(searched).await?;
        cache.keep_image_sources(searched).await?;
        cache.sweep(&datalib_search_index::kept_models()).await
    }
    .await;
    cache.close().await;
    gone
}

/// The `unified_grid_and_search_index` step's half after its keyword passes: every document of a
/// source it does not search goes, whether the source left the config or
/// was put in `not_searched`. Then the tree's counts take in what the
/// passes wrote. Returns how many went.
pub(crate) async fn keep_searched(root: &Path, searched: &[String]) -> Result<usize> {
    let index = Index::open(&layout::grid_index_db(root)).await?;
    let out = async {
        let gone = index.keep_sources(searched).await?;
        grid_index::count_searched(index.pool()).await?;
        Ok(gone)
    }
    .await;
    index.close().await;
    out
}

/// How many documents the keyword index holds.
pub(crate) async fn documents(root: &Path) -> Result<usize> {
    let Some(reader) = datalib_unified_grid_and_search_index::search_index::open(root).await?
    else {
        return Ok(0);
    };
    let documents = reader.documents().await;
    reader.close().await;
    documents
}

/// Where the pinned embedding model is, once provisioned.
pub fn model_file(models_dir: &Path) -> PathBuf {
    models_dir.join(datalib_runtime::models::EMBED_MODELS[0].relative_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal_fake::{FakeModal, Reported};
    use anyhow::bail;
    use datalib_etl_render::blocks;
    use datalib_etl_render::grid_index::RenderedDocument;
    use datalib_etl_render::section::{join, Section};
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::providers::Provider;
    use datalib_search_index::chunk::four_bytes_a_token;

    use datalib_sql::test_sql;
    use datalib_step_protocol::{ConfigEntries, ConfigGroup};
    const GROUP: &str = "ten-forward";

    /// A second source, beside `GROUP`.
    const OTHER: &str = "sickbay";

    fn render_root(root: &Path) -> PathBuf {
        render_root_of(root, GROUP)
    }

    fn render_root_of(root: &Path, group: &str) -> PathBuf {
        datalib_etl::layout::render_markdown_root(root, group)
    }

    /// A document as a renderer hands it over.
    fn rendered_doc(uuid: &str, sections: Vec<Section>) -> RenderedDocument {
        rendered_doc_of(GROUP, uuid, sections)
    }

    /// A row for the document and one under it for each other node a
    /// piece names, as a renderer hands them over.
    fn rendered_doc_of(group: &str, uuid: &str, sections: Vec<Section>) -> RenderedDocument {
        let row = |node: &str| {
            DatalibNode::builder()
                .uuid(node)
                .provider(Provider::Test)
                .kind(datalib_schema::kinds::Kind::new("Test"))
                .source_label("Test")
                .name(Some("Ten Forward".to_string()))
                .words("body")
                .document_uuid(Some(uuid.to_string()))
                .is_document(node == uuid)
                .item_count(Some(1))
                .build()
                .unwrap()
        };
        let mut rows = vec![row(uuid)];
        rows.extend(
            sections
                .iter()
                .filter_map(|s| s.uuid.as_deref())
                .filter(|&u| u != uuid)
                .map(row),
        );
        RenderedDocument {
            heading: None,
            document_uuid: uuid.to_string(),
            source_id: group.to_string(),
            rows,
            sections,
            front: Default::default(),
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            track: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        }
    }

    /// A chat's title and one message, each its own node's body.
    fn thread(uuid: &str, text: &str) -> Vec<Section> {
        vec![
            Section::says(
                Some(&format!("{uuid}-opening")),
                blocks::markdown("# Ten Forward"),
            ),
            Section::in_box(&format!("{uuid}-m1"), "msg".into(), blocks::markdown(text)),
        ]
    }

    fn commit(root: &Path, docs: &[RenderedDocument], removed: &[String]) {
        commit_of(root, GROUP, docs, removed)
    }

    fn commit_of(root: &Path, group: &str, docs: &[RenderedDocument], removed: &[String]) {
        let store = IndexedMarkdownStore::open(
            &render_root_of(root, group),
            datalib_schema::providers::Provider::Test,
        )
        .unwrap();
        for d in docs {
            store.put_document(d).unwrap();
        }
        if !removed.is_empty() {
            store.remove_documents(removed).unwrap();
        }
        store.commit("test").unwrap();
        store.close();
    }

    async fn update(root: &Path) -> Done {
        update_of(root, GROUP).await
    }

    /// The step's half before its keyword passes: every source's rows
    /// copied into the grid index.
    async fn copy_to_the_grid(root: &Path) {
        let grid = grid_index::open_index(&layout::grid_index_db(root))
            .await
            .unwrap();
        grid_index::build_grid_index(&grid, root, |_: &str| {}, None)
            .await
            .unwrap();
        grid_index::close_index(grid).await.unwrap();
    }

    /// The grid pass, then the keyword pass, as the step runs them.
    async fn update_of(root: &Path, group: &str) -> Done {
        copy_to_the_grid(root).await;
        update_keywords(
            root,
            group,
            &Naming::Nobody,
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap()
    }

    async fn indexed(root: &Path) -> BTreeMap<String, IndexKey> {
        indexed_of(root, GROUP).await
    }

    async fn indexed_of(root: &Path, group: &str) -> BTreeMap<String, IndexKey> {
        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        let out = index.indexed(group).await.unwrap();
        index.close().await;
        out
    }

    /// One document, `uuid`, saying `text`, committed under `group`.
    fn one_doc(root: &Path, group: &str, uuid: &str, text: &str) {
        let doc = rendered_doc_of(group, uuid, thread(uuid, text));
        commit_of(root, group, &[doc], &[]);
    }

    /// The card a source keeps for the person `handle` names.
    fn card(handle: &str, name: &str) -> RenderedDocument {
        use datalib_contact_schema::{ContactKind, NormalizedContact};
        let uuid = format!("card-{handle}");
        let mut contact = NormalizedContact::new(GROUP, handle, ContactKind::Person);
        contact.names = vec![name.to_string()];
        RenderedDocument {
            contact: Some(Box::new(contact)),
            ..rendered_doc(
                &uuid,
                vec![Section::says(Some(&uuid), blocks::markdown(name))],
            )
        }
    }

    /// A message by `discord:1702` that names `discord:1701`, each by
    /// handle alone.
    fn a_hail() -> RenderedDocument {
        use datalib_etl_render::item::Item;
        let picard = datalib_handle::Handle::discord("1701").unwrap();
        let says = blocks::Block::Para(vec![
            blocks::text("Hail @"),
            blocks::by_handle(&picard),
            blocks::text(" at once"),
        ]);
        let item = Item {
            author_handle: Some("discord:1702".into()),
            ..Item::new(datalib_schema::sections::ItemForm::Message, vec![says])
        };
        let mut doc = rendered_doc("hail", vec![Section::item("hail-m1", "msg".into(), item)]);
        doc.rows[1].author_handle = Some("discord:1702".into());
        doc
    }

    /// What the index holds of `uuid`, drawn again as an embed draws it.
    async fn drawn(root: &Path, uuid: &str) -> (IndexDoc, String) {
        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        let names = index.names(GROUP).await.unwrap();
        index.close().await;
        let docs = draw_batch(root, GROUP, &names, vec![uuid.into()]).await;
        let doc = docs.unwrap().remove(0);
        assert_eq!(indexed(root).await.get(uuid), Some(&doc.key));
        let text = doc.sections.iter().map(|s| s.text.as_str()).collect();
        (doc, text)
    }

    /// Someone a message names by handle alone: the index holds no name for
    /// them, and one that changes files only their card; asked to, it holds
    /// their card's or their contact's, and one that changes files the
    /// message again. Either way a passage of it reads as their name.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_name_is_in_the_index_only_when_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let run = |naming: Naming| async move {
            copy_to_the_grid(root).await;
            let (progress, stop) = (Progress::noop(), StopFlag::new());
            let done = update_keywords(root, GROUP, &naming, &progress, &stop);
            done.await.unwrap().put
        };
        let picard = card("discord:1701", "Jean-Luc Picard");
        let riker = card("discord:1702", "Will Riker");
        commit(root, &[a_hail(), picard, riker], &[]);
        assert_eq!(run(Naming::Nobody).await, 3);
        let (doc, text) = drawn(root, "hail").await;
        assert!(text.contains("Hail @ at once"), "{text}");
        assert!(!text.contains("Riker"), "{text}");

        let node = doc.nodes().into_iter().next().unwrap();
        let cut = node.prompted(&four_bytes_a_token).unwrap();
        let passage = datalib_search_index::Passage {
            key: Some(doc.key.clone()),
            node: node.uuid.to_string(),
            chunk: cut[0].chunk,
        };
        let render = render_root(root);
        let said = off_the_runtime(move || {
            let store = IndexedMarkdownStore::open_for_reading(&render, None)?.unwrap();
            let said = store.passages(&[("hail".to_string(), passage)]);
            store.close();
            said
        });
        let said = said.await.unwrap();
        assert_eq!(said["hail"].trim(), "Hail @Jean-Luc Picard at once");

        commit(root, &[card("discord:1702", "Number One")], &[]);
        assert_eq!(run(Naming::Nobody).await, 1, "the card alone");
        assert_eq!(drawn(root, "hail").await.0.key, doc.key);

        assert_eq!(run(Naming::BySource).await, 3, "each may name someone");
        let (_, text) = drawn(root, "hail").await;
        assert!(text.contains("Number One"), "{text}");
        assert!(text.contains("Hail @Jean-Luc Picard at once"), "{text}");
        assert_eq!(run(Naming::BySource).await, 0);

        commit(root, &[card("discord:1701", "Locutus")], &[]);
        assert_eq!(run(Naming::BySource).await, 3);
        assert!(drawn(root, "hail")
            .await
            .1
            .contains("Hail @Locutus at once"));

        // No render moved: the contact alone did.
        let linked = |name: &str| {
            let linked = ("discord:1702".to_string(), name.to_string());
            Naming::ByContact([linked].into_iter().collect())
        };
        assert_eq!(run(linked("Will")).await, 3);
        let (_, text) = drawn(root, "hail").await;
        assert!(text.contains("Will"), "{text}");
        assert!(text.contains("Hail @Locutus at once"), "{text}");
        assert_eq!(run(linked("Bill")).await, 3);
        assert!(drawn(root, "hail").await.1.contains("Bill"));

        assert_eq!(run(Naming::Nobody).await, 3, "and back");
        assert_eq!(drawn(root, "hail").await.0.key, doc.key);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Ev {
        Length(Option<u64>),
        Inc(u64),
    }

    /// The bar's lengths and increments, in the order they were reported.
    #[derive(Default, Clone)]
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<Ev>>>);

    impl datalib_etl::progress::ProgressSink for Recorder {
        fn set_length(&self, total: Option<u64>) {
            self.0.lock().unwrap().push(Ev::Length(total));
        }
        fn inc(&self, delta: u64) {
            self.0.lock().unwrap().push(Ev::Inc(delta));
        }
    }

    impl Recorder {
        fn progress(&self) -> Progress {
            Progress::new(std::sync::Arc::new(self.clone()))
        }
        fn take(&self) -> Vec<Ev> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    /// A model that answers every prompt with the same vector, counting
    /// them.
    struct Fixed(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl EmbedPrompt for Fixed {
        fn embed_fitted_many(&mut self, prompts: &[String]) -> Result<Vec<(Vec<f32>, bool)>> {
            self.0
                .fetch_add(prompts.len(), std::sync::atomic::Ordering::SeqCst);
            Ok(prompts.iter().map(|_| (vec![0.6, 0.8], false)).collect())
        }
    }

    /// How many of `group`'s documents Meaning does not find yet: not cut,
    /// or a chunk with no vector.
    async fn unembedded(root: &Path, group: &str) -> usize {
        let held = datalib_search_index::holdings(root, &[group.to_string()])
            .await
            .unwrap();
        held[0].not_embedded
    }

    /// The chunker counting a token every four bytes.
    fn four_bytes() -> Result<Cutter> {
        Ok(Box::new(four_bytes_a_token))
    }

    /// A tokenizer that must not be opened: nothing needed cutting.
    fn never_cut() -> Result<Cutter> {
        bail!("the tokenizer was opened with nothing to cut")
    }

    /// A keyword pass is one source's: it indexes that source's documents,
    /// and removing one of them leaves every other source's as they were.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_keyword_pass_touches_only_its_own_source() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        one_doc(root, OTHER, "d-hypo", "a hypospray");

        assert_eq!(update(root).await.put, 1);
        assert!(indexed_of(root, OTHER).await.is_empty(), "not its source");
        assert_eq!(update_of(root, OTHER).await.put, 1);
        let other = indexed_of(root, OTHER).await;

        commit(root, &[], &["d-tea".to_string()]);
        assert_eq!(update(root).await.removed, 1);
        assert!(indexed(root).await.is_empty());
        assert_eq!(indexed_of(root, OTHER).await, other);
    }

    /// A source added to the config but not yet rendered has no render
    /// store on disk. Its keyword pass indexes nothing and fails nothing;
    /// it once failed the whole index step, so no `embed` could start.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_with_no_render_store_yet_indexes_nothing() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, OTHER, "d-hypo", "a hypospray");
        assert!(!datalib_etl_render::indexed_markdown::path_for(&render_root(root)).exists());

        assert_eq!(update(root).await, Done::default());
        assert!(indexed(root).await.is_empty());
        assert_eq!(update_of(root, OTHER).await.put, 1);
    }

    /// A stop asked for before a keyword pass begins puts nothing; the
    /// next pass, not stopped, does the work.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_keyword_pass_puts_nothing_and_the_next_one_catches_up() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        copy_to_the_grid(root).await;
        let stop = StopFlag::new();
        stop.request();
        let done = update_keywords(root, GROUP, &Naming::Nobody, &Progress::noop(), &stop)
            .await
            .unwrap();
        assert_eq!(done.put, 0);
        assert!(indexed(root).await.is_empty());
        assert_eq!(update(root).await.put, 1);
    }

    /// The Manage row's bar: its length is the documents owed, and it
    /// fills to that length. A pass over a store that has not moved since
    /// the last finished one does not read it, and draws no bar; the next
    /// commit is read again.
    #[tokio::test(flavor = "multi_thread")]
    async fn keyword_progress_counts_the_documents_owed() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let docs: Vec<RenderedDocument> = ["d-tea", "d-hush"]
            .into_iter()
            .map(|u| rendered_doc(u, thread(u, u)))
            .collect();
        commit(root, &docs, &[]);
        let bar = Recorder::default();
        let stop = StopFlag::new();
        copy_to_the_grid(root).await;
        update_keywords(root, GROUP, &Naming::Nobody, &bar.progress(), &stop)
            .await
            .unwrap();
        let events = bar.take();
        assert_eq!(events.first(), Some(&Ev::Length(Some(2))), "{events:?}");
        let filled: u64 = events
            .iter()
            .map(|e| match e {
                Ev::Inc(n) => *n,
                Ev::Length(_) => 0,
            })
            .sum();
        assert_eq!(filled, 2, "{events:?}");

        copy_to_the_grid(root).await;
        update_keywords(root, GROUP, &Naming::Nobody, &bar.progress(), &stop)
            .await
            .unwrap();
        assert_eq!(bar.take(), [], "the store has not moved");

        one_doc(root, GROUP, "d-quarters", "Captain's quarters");
        copy_to_the_grid(root).await;
        update_keywords(root, GROUP, &Naming::Nobody, &bar.progress(), &stop)
            .await
            .unwrap();
        assert_eq!(bar.take().first(), Some(&Ev::Length(Some(1))));
    }

    /// The `unified_grid_and_search_index` step searches every source it reads but those its
    /// `not_searched` lists: a listed source's documents leave the index,
    /// and come back once it is off the list, though its store has not
    /// moved since its last pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_grid_step_searches_every_source_it_reads_but_those_not_searched() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        one_doc(root, OTHER, "d-hypo", "a hypospray");
        let env = crate::source::StepEnv {
            step: "unified_grid_and_search_index/unified_grid_and_search_index".into(),
            group: "unified_grid_and_search_index".into(),
            group_type: None,
            diff_source_type: None,
            function: crate::function::Function::UnifiedGridAndSearchIndex,
            inputs: vec![
                format!("{GROUP}/render_markdown"),
                format!("{OTHER}/render_markdown"),
            ],
        };
        let run = |not_searched: Vec<String>| {
            let env = &env;
            async move {
                crate::unified_grid_and_search_index::run(
                    root,
                    env,
                    &crate::unified_grid_and_search_index::Params {
                        not_searched,
                        ..Default::default()
                    },
                    Some("2026-01-01T00:00:00+00:00"),
                    &crate::events::Emitter::new("test".into()),
                    &StopFlag::new(),
                )
                .await
                .unwrap()
            }
        };
        run(Vec::new()).await;
        assert_eq!(indexed(root).await.len(), 1);
        assert_eq!(indexed_of(root, OTHER).await.len(), 1);

        run(vec![OTHER.to_string()]).await;
        assert_eq!(indexed(root).await.len(), 1);
        assert!(indexed_of(root, OTHER).await.is_empty());

        run(Vec::new()).await;
        assert_eq!(indexed_of(root, OTHER).await.len(), 1);
    }

    /// A keyword pass cut short, as after the index was emptied for a new
    /// shape, has not put every document back: the embed keeps the chunks
    /// of the ones it lacks, so the sweep keeps their vectors, and deletes
    /// them only once a pass has finished without them.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unfinished_keyword_pass_deletes_no_ones_chunks() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        one_doc(root, GROUP, "d-hush", "Shields up");
        update(root).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let embed = |cutter: fn() -> Result<Cutter>| {
            let local = calls.clone();
            async move {
                embed_with(
                    root,
                    GROUP,
                    cutter,
                    move || Ok(Fixed(local)),
                    None,
                    &Progress::noop(),
                    &StopFlag::new(),
                )
                .await
                .unwrap()
            }
        };
        assert_eq!(embed(four_bytes).await.cut, 2);
        let cut = || async {
            let cache = InferenceCache::open(&layout::inference_cache_db(root))
                .await
                .unwrap();
            let out = cache
                .chunked(&datalib_search_index::model_key(), GROUP)
                .await
                .unwrap();
            cache.close().await;
            out
        };
        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        index.set_read_at(GROUP, None).await.unwrap();
        index.remove(&["d-hush".to_string()]).await.unwrap();
        index.close().await;
        assert_eq!(embed(never_cut).await.removed, 0);
        assert_eq!(cut().await.len(), 2, "kept while the pass is unfinished");

        assert_eq!(update(root).await.put, 1, "the pass puts it back");
        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        index.remove(&["d-hush".to_string()]).await.unwrap();
        index.close().await;
        assert_eq!(embed(never_cut).await.removed, 1);
        assert_eq!(cut().await.keys().collect::<Vec<_>>(), ["d-tea"]);
    }

    /// The index step over these render inputs, as the runner runs it.
    async fn index_step(root: &Path, groups: &[&str]) -> Result<Vec<crate::events::OutputClaim>> {
        index_step_with(root, groups, None).await
    }

    async fn index_step_with(
        root: &Path,
        groups: &[&str],
        entries: Option<&ConfigEntries>,
    ) -> Result<Vec<crate::events::OutputClaim>> {
        let env = crate::source::StepEnv {
            step: "unified_grid_and_search_index/unified_grid_and_search_index".into(),
            group: "unified_grid_and_search_index".into(),
            group_type: None,
            diff_source_type: None,
            function: crate::function::Function::UnifiedGridAndSearchIndex,
            inputs: groups
                .iter()
                .map(|g| format!("{g}/render_markdown"))
                .collect(),
        };
        crate::unified_grid_and_search_index::run_with_config(
            root,
            &env,
            &crate::unified_grid_and_search_index::Params::default(),
            entries,
            Some("2026-01-01T00:00:00+00:00"),
            &crate::events::Emitter::new("test".into()),
            &StopFlag::new(),
        )
        .await
    }

    /// The config's nodes are above every document. Written after the
    /// documents, they moved each one, so a build from nothing placed the
    /// whole library under its ancestors twice.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_build_from_nothing_places_each_document_once() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        let entries = ConfigEntries {
            groups: vec![ConfigGroup {
                id: GROUP.into(),
                name: None,
                r#type: Some("test".into()),
            }],
            steps: vec![format!("{GROUP}/render_markdown")],
        };
        let db = layout::grid_index_db(root);
        let grid = datalib_etl_render::grid_index::open_index(&db)
            .await
            .unwrap();
        for ddl in [
            test_sql!("CREATE TABLE test_taken_back (node_uuid TEXT NOT NULL)"),
            test_sql!(
                "CREATE TRIGGER test_note_taken_back AFTER DELETE ON node_descendants \
                 BEGIN INSERT INTO test_taken_back VALUES (old.node_uuid); END"
            ),
        ] {
            ddl.query().execute(&grid).await.unwrap();
        }
        datalib_etl_render::grid_index::close_index(grid)
            .await
            .unwrap();

        index_step_with(root, &[GROUP], Some(&entries))
            .await
            .unwrap();

        let grid = datalib_etl_render::grid_index::open_index(&db)
            .await
            .unwrap();
        let above: Vec<String> =
            test_sql!("SELECT ancestor_uuid FROM node_descendants WHERE node_uuid = 'd-tea'")
                .query_scalar()
                .fetch_all(&grid)
                .await
                .unwrap();
        assert!(
            above.contains(&datalib_uri::library::Area::Data.uuid()),
            "{above:?}"
        );
        let taken_back: Vec<String> = test_sql!("SELECT node_uuid FROM test_taken_back")
            .query_scalar()
            .fetch_all(&grid)
            .await
            .unwrap();
        assert_eq!(taken_back, Vec::<String>::new());
        datalib_etl_render::grid_index::close_index(grid)
            .await
            .unwrap();
    }

    /// A source added to the config is an input of the index step before
    /// its first render has made a store. The step indexes the others and
    /// takes that one as holding nothing; it failed on opening the store
    /// that was not there.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_not_rendered_yet_holds_nothing_and_fails_nothing() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        index_step(root, &[GROUP, "a-new-source"]).await.unwrap();
        assert_eq!(indexed(root).await.len(), 1);
        assert!(indexed_of(root, "a-new-source").await.is_empty());
    }

    /// An embed is one source's: it cuts and embeds that source's
    /// documents and no other's, and with nothing owed it opens neither
    /// the tokenizer nor the model.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_embed_fills_only_its_own_source() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        one_doc(root, OTHER, "d-hypo", "a hypospray");
        update(root).await;
        update_of(root, OTHER).await;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let run = |group: &'static str, cutter: fn() -> Result<Cutter>| {
            let calls = calls.clone();
            async move {
                let opened = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let flag = opened.clone();
                let open = move || {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(Fixed(calls))
                };
                let done = embed_with(
                    root,
                    group,
                    cutter,
                    open,
                    None,
                    &Progress::noop(),
                    &StopFlag::new(),
                )
                .await
                .unwrap();
                (done, opened.load(std::sync::atomic::Ordering::SeqCst))
            }
        };

        let (done, opened) = run(GROUP, four_bytes).await;
        assert!(opened);
        assert_eq!((done.cut, done.embedded), (1, 1));
        assert_eq!(unembedded(root, GROUP).await, 0);
        assert_eq!(unembedded(root, OTHER).await, 1, "not its source");

        let (done, _) = run(OTHER, four_bytes).await;
        assert_eq!(done.embedded, 1);
        assert_eq!(unembedded(root, OTHER).await, 0);

        let (done, opened) = run(GROUP, never_cut).await;
        assert_eq!(done, Done::default());
        assert!(!opened, "nothing owed, no model loaded");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// The keyword pass takes what the render store holds, by its content
    /// hash: a new document is put, a changed one put again, an unchanged
    /// one left, and a removed one removed.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_keyword_pass_follows_the_render_store() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let tea = rendered_doc("d-tea", thread("d-tea", "Tea, Earl Grey"));
        let hush = rendered_doc("d-hush", thread("d-hush", "Shields up"));
        commit(root, &[tea.clone(), hush.clone()], &[]);

        assert_eq!(
            update(root).await,
            Done {
                put: 2,
                ..Done::default()
            }
        );
        let held = indexed(root).await;
        let store = IndexedMarkdownStore::open_for_reading(&render_root(root), None)
            .unwrap()
            .expect("a rendered source");
        let rendered = store.index_keys().unwrap();
        store.close();
        assert_eq!(held, rendered);

        assert_eq!(update(root).await, Done::default(), "nothing changed");

        let tea2 = rendered_doc("d-tea", thread("d-tea", "Tea, hot"));
        commit(root, &[tea2], &["d-hush".to_string()]);
        assert_eq!(
            update(root).await,
            Done {
                put: 1,
                removed: 1,
                ..Done::default()
            }
        );
        assert_eq!(indexed(root).await.keys().collect::<Vec<_>>(), ["d-tea"]);
    }

    /// A pass after the first reads what the render store's diff since
    /// names, not every document: one changed message is that message.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_pass_reads_only_the_documents_that_changed() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let docs: Vec<RenderedDocument> = (0..20)
            .map(|i| {
                rendered_doc(
                    &format!("d{i}"),
                    thread(&format!("d{i}"), &format!("Log entry {i}")),
                )
            })
            .collect();
        commit(root, &docs, &[]);
        update(root).await;
        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        let last = index
            .read_at(GROUP)
            .await
            .unwrap()
            .expect("a finished pass");
        index.close().await;

        commit(
            root,
            &[rendered_doc("d7", thread("d7", "Log entry 7, amended"))],
            &["d3".to_string()],
        );
        copy_to_the_grid(root).await;
        let store = Arc::new(
            IndexedMarkdownStore::open_for_reading(&render_root(root), None)
                .unwrap()
                .unwrap(),
        );
        let grid = grid_index::open_for_reading(&layout::grid_index_db(root))
            .await
            .unwrap()
            .unwrap();
        let at = (last.commit.as_str(), last.tree.as_deref());
        let Changes::Since(changed) = store.changes_since(Some(at)).unwrap() else {
            panic!("the commit the last pass read is one it can diff from");
        };
        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        let work = owed_since(&index, &store, &grid, GROUP, &changed)
            .await
            .unwrap();
        index.close().await;
        grid.close().await;
        close_rendered(store).await.unwrap();
        assert_eq!(work.remove, ["d3"]);
        assert_eq!(work.whole, Vec::<String>::new());
        let pieces: Vec<_> = work
            .changed
            .iter()
            .map(|c| (c.doc.document_uuid.as_str(), c.uuids.as_slice()))
            .collect();
        assert_eq!(pieces, [("d7", ["d7-m1".to_string()].as_slice())]);
        assert_eq!(
            update(root).await,
            Done {
                put: 1,
                removed: 1,
                ..Done::default()
            }
        );
        assert_eq!(indexed(root).await.len(), 19);
    }

    /// Everything the index holds, by what its numbers stand for: the
    /// documents, their rows, and every word with where it sits.
    async fn all_of(root: &Path) -> Vec<String> {
        use sqlx::ConnectOptions as _;
        let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(layout::grid_index_db(root))
            .connect()
            .await
            .unwrap();
        test_sql!(
            "CREATE VIRTUAL TABLE temp.words USING fts5vocab('main', 'search_fts', 'instance')"
        )
        .query()
        .execute(&mut conn)
        .await
        .unwrap();
        let held = test_sql!(
            "SELECT json_array(document_uuid, text_hash_blake3, frame, conversation) \
               FROM search_documents \
              UNION ALL \
             SELECT json_array(d.document_uuid, n.uuid, n.order_key, n.message) \
               FROM search_nodes n JOIN search_documents d USING (doc_id) \
              UNION ALL \
             SELECT json_array(d.document_uuid, n.uuid, n.order_key, w.term, w.col, w.offset) \
               FROM temp.words w JOIN search_nodes n ON n.node_id = w.doc \
               JOIN search_documents d USING (doc_id) \
              ORDER BY 1"
        )
        .query_scalar()
        .fetch_all(&mut conn)
        .await
        .unwrap();
        sqlx::Connection::close(conn).await.unwrap();
        held
    }

    /// After any history of changes, an index that followed each one holds
    /// what one filled from the render store as it now stands does.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_index_that_followed_every_change_is_one_filled_from_nothing() {
        const WORDS: [&str; 6] = ["tea", "earl", "grey", "hot", "warp", ""];
        const DOCUMENTS: [&str; 3] = ["d-chat", "d-page", "d-log"];
        for history in 0..6_u32 {
            let mut drawn = 0_u32;
            let mut pick = |n: usize| {
                drawn += 1;
                let of = blake3::hash(format!("{history}/{drawn}").as_bytes());
                of.as_bytes()[0] as usize % n
            };
            // Each document's name and its pieces: whether a message, and
            // what it says. Piece 0 of a page is its own body.
            type Piece = (String, bool, String);
            let mut library: BTreeMap<&str, (String, Vec<Piece>)> = BTreeMap::new();
            let td = tempfile::tempdir().unwrap();
            let root = td.path();
            for step in 0..14 {
                let uuid = DOCUMENTS[pick(3)];
                let says = format!("{} {}", WORDS[pick(6)], WORDS[pick(6)]);
                let mut removed = Vec::new();
                let (name, pieces) = library.entry(uuid).or_default();
                match pick(8) {
                    0 => *name = says,
                    1 if !pieces.is_empty() => {
                        pieces.remove(pick(pieces.len()));
                    }
                    2 | 3 if !pieces.is_empty() => {
                        let at = pick(pieces.len());
                        pieces[at].2 = says;
                    }
                    4 if !pieces.iter().any(|p| p.0 == uuid) => {
                        pieces.insert(0, (uuid.to_string(), false, says));
                    }
                    5 => {
                        library.remove(uuid);
                        removed.push(uuid.to_string());
                    }
                    6 if pieces.last().is_some_and(|p| p.0 != uuid) => {
                        let moved = pieces.pop().unwrap();
                        let to = DOCUMENTS[pick(3)];
                        library.entry(to).or_default().1.push(moved);
                    }
                    n => {
                        let body = pieces.iter().filter(|p| p.0 == uuid).count();
                        let at = body + pick(pieces.len() + 1 - body);
                        pieces.insert(at, (format!("n-{step}"), n % 2 == 0, says));
                    }
                }
                let docs: Vec<RenderedDocument> = library
                    .iter()
                    .map(|(uuid, (name, pieces))| {
                        let sections = pieces.iter().map(|(piece, message, says)| {
                            if !message {
                                return Section::says(Some(piece), blocks::markdown(says));
                            }
                            let item = datalib_etl_render::item::Item::new(
                                datalib_schema::sections::ItemForm::Message,
                                blocks::markdown(says),
                            );
                            Section::item(piece, "msg".into(), item)
                        });
                        let mut doc = rendered_doc(uuid, sections.collect());
                        doc.rows[0].name = Some(name.clone()).filter(|n| !n.trim().is_empty());
                        doc
                    })
                    .collect();
                commit(root, &docs, &removed);
                update(root).await;

                let fresh = tempfile::tempdir().unwrap();
                commit(fresh.path(), &docs, &[]);
                update(fresh.path()).await;
                assert_eq!(
                    all_of(root).await,
                    all_of(fresh.path()).await,
                    "history {history}, step {step}: {library:#?}"
                );
            }
        }
    }

    /// The index files each piece's text under the node it is the body
    /// of, so a re-render that hands the same text to another node is put
    /// again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_piece_handed_to_another_node_is_put_again() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let tea = rendered_doc("d-tea", thread("d-tea", "Tea, Earl Grey"));
        commit(root, std::slice::from_ref(&tea), &[]);
        update(root).await;

        let mut sections = tea.sections.clone();
        sections[0].uuid = Some("d-tea-title".into());
        let retitled = rendered_doc("d-tea", sections);
        assert_eq!(
            join(&retitled.sections),
            join(&tea.sections),
            "the same text"
        );
        commit(root, std::slice::from_ref(&retitled), &[]);
        assert_eq!(
            update(root).await,
            Done {
                put: 1,
                ..Done::default()
            }
        );
    }

    /// A document's indexed text names the places it sits in, so a
    /// document moved into a folder, or whose folder is renamed, is put
    /// again though its rendering did not change.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_that_moves_is_put_again() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let put_place = |name: &str| {
            let store = IndexedMarkdownStore::open(
                &render_root_of(root, GROUP),
                datalib_schema::providers::Provider::Test,
            )
            .unwrap();
            store
                .put_places(vec![datalib_etl_render::node_parts::NodeParts::place(
                    &datalib_schema::data_nodes::DataNodeRow::new(
                        "bridge",
                        GROUP,
                        datalib_schema::kinds::Kind::new("Folder"),
                    )
                    .named(Some(name.to_string()))
                    .place(),
                    Provider::Test,
                    "Test",
                )
                .unwrap()])
                .unwrap();
            store.commit("test").unwrap();
            store.close();
        };
        let tea = rendered_doc("d-tea", thread("d-tea", "Tea, Earl Grey"));
        commit(root, std::slice::from_ref(&tea), &[]);
        put_place("Bridge");
        update(root).await;
        let at_top = indexed(root).await["d-tea"].clone();

        let mut moved = tea.clone();
        moved.rows[0].parent_uuid = Some("bridge".into());
        moved.rows[0].place_uuid = Some("bridge".into());
        commit(root, std::slice::from_ref(&moved), &[]);
        assert_eq!(
            update(root).await,
            Done {
                put: 1,
                ..Done::default()
            }
        );
        let on_bridge = indexed(root).await["d-tea"].clone();
        assert_ne!(on_bridge, at_top);

        put_place("Main bridge");
        assert_eq!(
            update(root).await,
            Done {
                put: 1,
                ..Done::default()
            }
        );
        assert_ne!(indexed(root).await["d-tea"], on_bridge);
        assert_eq!(update(root).await, Done::default(), "nothing changed");
    }

    /// A place of `GROUP`'s, under `parent` where one is named.
    fn put_place(root: &Path, uuid: &str, name: &str, parent: Option<&str>) {
        let store = IndexedMarkdownStore::open(&render_root(root), Provider::Test).unwrap();
        let mut row = datalib_schema::data_nodes::DataNodeRow::new(
            uuid,
            GROUP,
            datalib_schema::kinds::Kind::new("Folder"),
        )
        .named(Some(name.to_string()))
        .place();
        row.parent_uuid = parent.map(str::to_string);
        row.place_uuid = parent.map(str::to_string);
        store
            .put_places(vec![datalib_etl_render::node_parts::NodeParts::place(
                &row,
                Provider::Test,
                "Test",
            )
            .unwrap()])
            .unwrap();
        store.commit("test").unwrap();
        store.close();
    }

    /// `uuid`, saying `text`, in the folder `at`.
    fn doc_in(at: &str, uuid: &str, text: &str) -> RenderedDocument {
        let mut doc = rendered_doc(uuid, thread(uuid, text));
        doc.rows[0].parent_uuid = Some(at.into());
        doc.rows[0].place_uuid = Some(at.into());
        doc
    }

    /// What each statement of the keyword pass that follows a renamed
    /// folder of two documents answered and walked, in a source with
    /// `others` more documents in another folder.
    async fn renaming_beside(others: usize) -> BTreeMap<String, (u64, u64)> {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let recording = datalib_sql_work::record_under(root);
        put_place(root, "bridge", "Bridge", None);
        put_place(root, "hold", "Cargo hold", None);
        let docs: Vec<RenderedDocument> = ["d-tea", "d-hush"]
            .into_iter()
            .map(|uuid| doc_in("bridge", uuid, "Shields up"))
            .chain((0..others).map(|i| doc_in("hold", &format!("d{i}"), "Crate")))
            .collect();
        commit(root, &docs, &[]);
        update(root).await;

        put_place(root, "bridge", "Battle bridge", None);
        copy_to_the_grid(root).await;
        recording.take();
        let done = update_keywords(
            root,
            GROUP,
            &Naming::Nobody,
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(done.put, 2, "the two documents in the folder");
        let mut by_name = BTreeMap::new();
        for ran in recording.take() {
            let Some(name) = ran
                .sql
                .strip_prefix("/* sql:")
                .and_then(|rest| rest.split_once(" */"))
                .map(|(name, _)| name.to_string())
            else {
                continue;
            };
            let (rows, walked): &mut (u64, u64) = by_name.entry(name).or_default();
            *rows += ran.work.rows;
            *walked += ran.work.fullscan_steps;
        }
        by_name
    }

    /// Guards the reason for `node_descendants` here: a renamed folder
    /// once had every document of its source looked at.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_renamed_folder_reads_only_the_documents_under_it() {
        let few = renaming_beside(5).await;
        let many = renaming_beside(300).await;
        assert!(!few.is_empty(), "nothing was recorded");
        assert_eq!(many, few, "(rows answered, rows walked) by statement");
    }

    /// The steps SQLite took for each statement of the index step that
    /// follows one message added to `GROUP`'s chat, in an embedded library
    /// holding `n` more documents in each of two sources.
    async fn indexing_one_message_beside(n: usize) -> BTreeMap<String, u64> {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let recording = datalib_sql_work::record_under(root);
        for group in [GROUP, OTHER] {
            let docs: Vec<RenderedDocument> = (0..n)
                .map(|i| {
                    let uuid = format!("{group}-{i:05}");
                    rendered_doc_of(group, &uuid, thread(&uuid, &format!("Log entry {i}")))
                })
                .collect();
            commit_of(root, group, &docs, &[]);
        }
        let chat = |messages: usize| {
            let mut sections = thread("d-chat", "Tea, Earl Grey");
            sections.extend((1..messages).map(|i| {
                Section::in_box(
                    &format!("d-chat-m{}", i + 1),
                    "msg".into(),
                    blocks::markdown("Hot"),
                )
            }));
            rendered_doc("d-chat", sections)
        };
        commit(root, &[chat(1)], &[]);
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        for group in [GROUP, OTHER] {
            embed_with(
                root,
                group,
                four_bytes,
                || Ok(Fixed(Arc::default())),
                None,
                &Progress::noop(),
                &StopFlag::new(),
            )
            .await
            .unwrap();
            assert_eq!(unembedded(root, group).await, 0);
        }
        index_step(root, &[GROUP, OTHER]).await.unwrap();

        commit(root, &[chat(2)], &[]);
        recording.take();
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        let mut by_name = BTreeMap::new();
        for ran in recording.take() {
            let name = ran
                .sql
                .strip_prefix("/* sql:")
                .and_then(|rest| rest.split_once(" */"))
                .map_or(ran.sql.as_str(), |(name, _)| name);
            *by_name.entry(name.to_string()).or_default() += ran.work.vm_steps;
        }
        by_name
    }

    /// How many nodes search holds of `group`'s data, and how many of
    /// them are embedded, as `node_counts` has it.
    async fn counted(root: &Path, group: &str) -> (i64, i64) {
        let grid = grid_index::open_for_reading(&layout::grid_index_db(root))
            .await
            .unwrap()
            .unwrap();
        let out = test_sql!(
            "SELECT searched, searched - unembedded FROM node_counts WHERE node_uuid = ?"
        )
        .query_as()
        .bind(datalib_uri::library::source_data_uuid(group))
        .fetch_optional(&grid)
        .await
        .unwrap();
        grid.close().await;
        out.unwrap_or_default()
    }

    /// The Library says how much of what is under a node meaning finds:
    /// nothing until its source's `embed`, all of it after, and all but a
    /// new message until the next one. After the keyword index is built
    /// again the next embed counts it all with nothing to embed. An embed
    /// that fails before a cache begun anew holds anything leaves nothing
    /// counted as embedded.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tree_counts_what_is_embedded() {
        struct Fails;
        impl EmbedPrompt for Fails {
            fn embed_fitted_many(&mut self, _: &[String]) -> Result<Vec<(Vec<f32>, bool)>> {
                anyhow::bail!("the model failed")
            }
        }
        async fn embed<E: EmbedPrompt>(root: &Path, model: E) -> Result<Done> {
            let (progress, stop) = (Progress::noop(), StopFlag::new());
            embed_with(
                root,
                GROUP,
                four_bytes,
                move || Ok(model),
                None,
                &progress,
                &stop,
            )
            .await
        }
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        // Each message with its author, so search files each on its own.
        let chat = |messages: &[&str]| {
            let items = messages.iter().enumerate().map(|(i, text)| {
                let item = datalib_etl_render::item::Item::new(
                    datalib_schema::sections::ItemForm::Chat,
                    blocks::typed(text),
                );
                Section::item(&format!("d-tea-m{i}"), "msg".into(), item)
            });
            let mut doc = rendered_doc("d-tea", items.collect());
            for row in &mut doc.rows[1..] {
                row.author = Some("Picard".into());
            }
            doc
        };
        commit(root, &[chat(&["Tea", "Earl Grey"])], &[]);
        one_doc(root, OTHER, "d-hypo", "a hypospray");
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        let (tea, none) = counted(root, GROUP).await;
        assert!(tea > 0);
        assert_eq!(none, 0);
        let (hypo, _) = counted(root, OTHER).await;

        embed(root, Fixed(Arc::default())).await.unwrap();
        assert_eq!(counted(root, GROUP).await, (tea, tea));
        assert_eq!(counted(root, OTHER).await, (hypo, 0), "not its source");

        commit(root, &[chat(&["Tea", "Earl Grey", "Hot"])], &[]);
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        assert_eq!(counted(root, GROUP).await, (tea + 1, tea));
        embed(root, Fails).await.unwrap_err();
        assert_eq!(counted(root, GROUP).await, (tea + 1, tea));
        embed(root, Fixed(Arc::default())).await.unwrap();
        assert_eq!(counted(root, GROUP).await, (tea + 1, tea + 1));

        let index = Index::open(&layout::grid_index_db(root)).await.unwrap();
        index.empty().await.unwrap();
        index.close().await;
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        assert_eq!(counted(root, GROUP).await, (tea + 1, 0), "built again");
        assert_eq!(embed(root, Fails).await.unwrap().owed, 0);
        assert_eq!(counted(root, GROUP).await, (tea + 1, tea + 1));

        let cache = layout::inference_cache_db(root);
        std::fs::remove_dir_all(cache.parent().unwrap()).unwrap();
        embed(root, Fails).await.unwrap_err();
        assert_eq!(counted(root, GROUP).await, (tea + 1, 0));

        index_step(root, &[GROUP]).await.unwrap();
        assert_eq!(counted(root, OTHER).await, (0, 0), "no longer searched");
    }

    /// The statements of the index step that walk an index entry for each
    /// document of the library, to find which sources have any.
    const WALK_THE_DOCUMENTS: [&str; 3] = [
        "search_index.chunks.find_unkept_model",
        "search_index.chunks.list_cut_of_dropped_sources",
        "search_index.store.list_documents_of_dropped_sources",
    ];

    /// Two passes at the end of the step read every chunk of the library
    /// after every sync, 8 to 18 seconds of one of 2 million chunks, and
    /// no test ran the whole step beside enough of a library to show it.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_message_costs_the_index_step_the_same_in_a_large_library() {
        let mut small = indexing_one_message_beside(20).await;
        let mut large = indexing_one_message_beside(1_000).await;
        for name in WALK_THE_DOCUMENTS {
            let grew = large.remove(name).unwrap() - small.remove(name).unwrap();
            assert!(
                grew <= 2 * 980 * 12,
                "{name} took {grew} more steps for 1,960 more documents"
            );
        }
        for name in [
            "search_index.chunks.read_discarded",
            "search_index.store.insert_fts_texts",
            "etl.render.counts.take_uncounted",
        ] {
            assert!(small.contains_key(name), "{name} did not run: {small:#?}");
        }
        assert_eq!(large, small, "SQLite's steps by statement");
    }

    /// Every way the names above a document change without its own row or
    /// its pieces changing: each is found by the new names and not the old.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_is_found_by_the_names_above_it_however_they_change() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let found = |word: &'static str| async move {
            found_by(root, &[word, "shields"])
                .await
                .into_iter()
                .map(|(document, _)| document)
                .collect::<Vec<_>>()
        };
        put_place(root, "ship", "Enterprise", None);
        put_place(root, "station", "Farpoint", None);
        put_place(root, "deck", "Saucer", Some("ship"));
        put_place(root, "bridge", "Bridge", Some("deck"));
        // `d-report` is a page under the page `d-log`, and `d-lost` sits
        // under a folder its source has not named.
        let mut report = doc_in("bridge", "d-report", "Shields down");
        report.rows[0].parent_uuid = Some("d-log".into());
        let docs = [
            doc_in("bridge", "d-log", "Shields up"),
            report,
            doc_in("holodeck", "d-lost", "Shields off"),
        ];
        commit(root, &docs, &[]);
        update(root).await;
        assert_eq!(found("saucer").await, ["d-log", "d-report"]);

        put_place(root, "ship", "Defiant", None);
        assert_eq!(update(root).await.put, 2, "a place three above, renamed");
        assert_eq!(found("defiant").await, ["d-log", "d-report"]);
        assert_eq!(found("enterprise").await, Vec::<String>::new());

        put_place(root, "deck", "Saucer", Some("station"));
        assert_eq!(update(root).await.put, 2, "a place moved");
        assert_eq!(found("farpoint").await, ["d-log", "d-report"]);
        assert_eq!(found("defiant").await, Vec::<String>::new());

        put_place(root, "holodeck", "Sherwood", None);
        assert_eq!(update(root).await.put, 1, "a place that came");
        assert_eq!(found("sherwood").await, ["d-lost"]);

        let mut log = docs[0].clone();
        log.rows[0].name = Some("Stardate".into());
        commit(root, &[log], &[]);
        assert_eq!(update(root).await.put, 2, "a page over a page, renamed");
        assert_eq!(found("stardate").await, ["d-log", "d-report"]);

        commit(root, &[], &["holodeck".to_string()]);
        assert_eq!(update(root).await.put, 1, "a place that went");
        assert_eq!(found("sherwood").await, Vec::<String>::new());
        assert_eq!(update(root).await, Done::default(), "nothing changed");
    }

    /// The documents of `GROUP` a keyword search for every one of `words`
    /// finds, each with the message it lands on.
    async fn found_by(root: &Path, words: &[&str]) -> Vec<(String, Option<String>)> {
        let terms: Vec<datalib_search_index::Term> =
            words.iter().map(|w| format!("\"{w}\"").into()).collect();
        let reader = datalib_search_index::Reader::open(
            &layout::grid_index_db(root),
            &layout::inference_cache_db(root),
        )
        .await
        .unwrap()
        .unwrap();
        let hits = reader
            .words(
                &datalib_search_index::WordsQuery::every(&terms).unwrap(),
                None,
                None,
            )
            .await
            .unwrap();
        reader.close().await;
        hits.into_iter()
            .map(|h| (h.document_uuid, h.uuid))
            .collect()
    }

    /// Every section of a document is found by its title and the places
    /// above it, so a document renamed, or filed under a place or taken
    /// out of it, has every section put again: a later message is found
    /// by the new name and not by the old.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_renamed_or_refiled_documents_messages_are_found_by_its_new_names() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let said = |uuid: &str, text: &str| {
            let item = datalib_etl_render::item::Item::new(
                datalib_schema::sections::ItemForm::Message,
                blocks::markdown(text),
            );
            Section::item(uuid, "msg".into(), item)
        };
        let mut tea = rendered_doc(
            "d-tea",
            vec![said("m1", "Tea, Earl Grey."), said("m2", "Hot, please.")],
        );
        tea.rows[0].name = Some("Sickbay".into());
        for message in &mut tea.rows[1..] {
            message.author = Some("Guinan".into());
        }
        commit(root, std::slice::from_ref(&tea), &[]);
        update(root).await;
        let at_m2 = vec![("d-tea".to_string(), Some("m2".to_string()))];
        assert_eq!(found_by(root, &["sickbay", "hot"]).await, at_m2);
        let index = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(datalib_runtime::plain_sqlite::uri(&layout::grid_index_db(
                        root,
                    )))
                    .read_only(true),
            )
            .await
            .unwrap();
        let conversation: bool = test_sql!("SELECT conversation FROM search_documents")
            .query_scalar()
            .fetch_one(&index)
            .await
            .unwrap();
        index.close().await;
        assert!(conversation, "a chat, whose text names no place");

        let mut renamed = tea.clone();
        renamed.rows[0].name = Some("Holodeck".into());
        commit(root, std::slice::from_ref(&renamed), &[]);
        assert_eq!(update(root).await.put, 1, "a rename is put again");
        assert_eq!(found_by(root, &["holodeck", "hot"]).await, at_m2);
        assert_eq!(found_by(root, &["sickbay", "hot"]).await, []);

        let store = IndexedMarkdownStore::open(&render_root(root), Provider::Test).unwrap();
        store
            .put_places(vec![datalib_etl_render::node_parts::NodeParts::place(
                &datalib_schema::data_nodes::DataNodeRow::new(
                    "l-away",
                    GROUP,
                    datalib_schema::kinds::Kind::new("Label"),
                )
                .named(Some("Away missions".to_string()))
                .place(),
                Provider::Test,
                "Test",
            )
            .unwrap()])
            .unwrap();
        store.commit("test").unwrap();
        store.close();
        let mut filed = renamed.clone();
        filed.filings = vec![datalib_schema::node_filings::FilingRow::new(
            "d-tea", "d-tea", "l-away",
        )];
        commit(root, std::slice::from_ref(&filed), &[]);
        assert_eq!(update(root).await.put, 1, "a filing is put again");
        assert_eq!(found_by(root, &["away", "hot"]).await, at_m2);

        commit(root, std::slice::from_ref(&renamed), &[]);
        assert_eq!(update(root).await.put, 1, "an unfiling is put again");
        assert_eq!(found_by(root, &["away", "hot"]).await, []);
    }

    async fn on_the_grid(root: &Path, statement: datalib_sql::Sql, bound: &[&str]) {
        let grid = grid_index::open_index(&layout::grid_index_db(root))
            .await
            .unwrap();
        let mut query = statement.query();
        for value in bound {
            query = query.bind(*value);
        }
        query.execute(&grid).await.unwrap();
        grid_index::close_index(grid).await.unwrap();
    }

    /// `group`'s render store as an older build left it, its rows copied
    /// into the grid index by that build.
    async fn into_an_older_shape(root: &Path, group: &str) {
        let render_root = &render_root_of(root, group);
        let writer = datalib_etl::doltlite_raw::open_derived(
            &datalib_etl_render::indexed_markdown::path_for(render_root),
            &[],
            datalib_etl::doltlite_raw::StoreKind::Render,
        )
        .await
        .unwrap();
        for sql in [
            test_sql!("ALTER TABLE node_renders DROP COLUMN text_hash_blake3"),
            test_sql!(
                "UPDATE _datalib_meta SET value = 'an-older-shape' WHERE key = 'schema_hash'"
            ),
        ] {
            sql.query().execute(&writer).await.unwrap();
        }
        let commit = datalib_etl::doltlite_raw::commit_run(&writer, "an older build's shape")
            .await
            .unwrap()
            .expect("a commit");
        writer.close().await;
        on_the_grid(
            root,
            test_sql!(
                "UPDATE source_cursors SET store_commit = ?, store_tree = NULL WHERE source_id = ?"
            ),
            &[&commit, group],
        )
        .await;
    }

    /// A render store an older build wrote has neither a document's hash
    /// nor its layout, and its next render rewrites it. Until then the
    /// keyword pass leaves the source as indexed: it neither fails the step
    /// on the missing columns nor reads the store as empty and removes it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_render_store_in_an_older_shape_is_left_until_it_is_rendered_again() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let tea = rendered_doc("d-tea", thread("d-tea", "Tea, Earl Grey"));
        commit(root, &[tea], &[]);
        assert_eq!(update(root).await.put, 1);

        into_an_older_shape(root, GROUP).await;

        assert_eq!(update(root).await, Done::default());
        assert_eq!(indexed(root).await.keys().collect::<Vec<_>>(), ["d-tea"]);
    }

    /// The words indexed are those of the rows the grid holds: a render
    /// that lands between the two passes waits for the next, and a source
    /// the grid could not copy keeps the words it had.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_keyword_pass_reads_the_commit_the_grid_copied() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let keywords = || async {
            update_keywords(
                root,
                GROUP,
                &Naming::Nobody,
                &Progress::noop(),
                &StopFlag::new(),
            )
            .await
            .unwrap()
        };
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        update(root).await;
        one_doc(root, GROUP, "d-hush", "Shields up");
        assert_eq!(keywords().await, Done::default());
        copy_to_the_grid(root).await;
        assert_eq!(keywords().await.put, 1);

        one_doc(root, GROUP, "d-tea", "Tea, iced");
        on_the_grid(
            root,
            test_sql!("DELETE FROM source_cursors WHERE source_id = ?"),
            &[GROUP],
        )
        .await;
        assert_eq!(keywords().await, Done::default());
        assert_eq!(indexed(root).await.len(), 2);
    }

    /// Every document in the index as an earlier build drew it: another
    /// text version, and so another hash on each node.
    async fn age_the_index(root: &Path) {
        let file = layout::grid_index_db(root);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(datalib_runtime::plain_sqlite::uri(&file)),
            )
            .await
            .unwrap();
        for sql in [
            test_sql!("UPDATE search_documents SET text_version = text_version - 1"),
            test_sql!("UPDATE search_sources SET text_version = text_version - 1"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    /// What searching for each of `words` finds: document, place, score.
    async fn answers(root: &Path, words: &[&str]) -> Vec<Vec<(String, String, f64)>> {
        let mut out = Vec::new();
        for word in words {
            let hits = datalib_unified_grid_and_search_index::search_index::word_hits(
                root,
                word,
                None,
                None,
                &Default::default(),
            )
            .await
            .unwrap()
            .expect("an index");
            out.push(
                hits.into_iter()
                    .map(|(document, hit)| (document, format!("{:?}", hit.item), hit.score))
                    .collect(),
            );
        }
        out
    }

    /// How many statements of `ran` carry `name`.
    fn ran_named(ran: &[datalib_sql_work::Ran], name: &str) -> usize {
        let tag = format!("/* sql:{name} */");
        ran.iter().filter(|r| r.sql.starts_with(&tag)).count()
    }

    /// A pull request closed, or a title that changed, with every word of
    /// the document as it was.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_whose_front_matter_alone_changed_is_indexed_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let titled = |title: &str| RenderedDocument {
            front: datalib_etl_render::front_matter::Front::new().name("title", title),
            ..rendered_doc("d1", thread("d1", "Engage."))
        };
        commit(root, &[titled("Ten Forward")], &[]);
        update(root).await;
        assert_eq!(answers(root, &["holodeck"]).await, [vec![]]);

        commit(root, &[titled("Ten Forward (holodeck)")], &[]);
        update(root).await;
        assert_eq!(answers(root, &["holodeck"]).await[0].len(), 1);
    }

    /// A new version of the index text owes every document: the step
    /// empties the keyword index once rather than clearing each batch's
    /// old rows, and the rebuilt index answers as the one it replaced.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_index_rebuilt_for_a_new_text_version_answers_as_before() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        one_doc(root, GROUP, "d-hush", "Shields up, and no tea");
        one_doc(root, OTHER, "d-hypo", "a hypospray, then tea");
        let recording = datalib_sql_work::record_under(root);
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        let words = ["tea", "shields", "hypospray", "romulan"];
        let before = answers(root, &words).await;
        assert_eq!(
            before.iter().map(Vec::len).collect::<Vec<_>>(),
            [3, 1, 1, 0]
        );

        age_the_index(root).await;
        recording.take();
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        assert_eq!(answers(root, &words).await, before);
        let ran = recording.take();
        assert_eq!(ran_named(&ran, "search_index.empty.delete_search_fts"), 1);
        assert_eq!(ran_named(&ran, "search_index.clear.delete_search_fts"), 0);

        index_step(root, &[GROUP, OTHER]).await.unwrap();
        let ran = recording.take();
        assert_eq!(
            ran_named(&ran, "search_index.empty.delete_search_fts"),
            0,
            "nothing is owed"
        );
    }

    /// A rebuild stopped part way, inside one source and before another,
    /// keeps what it wrote; the next step finishes it, the search answers
    /// as it did before the new version, and an embed run in between
    /// deletes no chunks, so no vector is made twice.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rebuild_stopped_part_way_is_finished_by_the_next_step() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let many = DOCUMENT_BATCH + 1;
        let docs: Vec<RenderedDocument> = (0..many)
            .map(|i| {
                rendered_doc(
                    &format!("d{i}"),
                    thread(&format!("d{i}"), &format!("Log entry {i}")),
                )
            })
            .collect();
        commit(root, &docs, &[]);
        one_doc(root, OTHER, "d-hypo", "a hypospray log");
        let searched = [GROUP.to_string(), OTHER.to_string()];
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        let words = ["log", "entry", "hypospray"];
        let before = answers(root, &words).await;
        let embedded = Arc::new(AtomicUsize::new(0));
        let embed = |group: &'static str| {
            let local = embedded.clone();
            async move {
                embed_with(
                    root,
                    group,
                    four_bytes,
                    move || Ok(Fixed(local)),
                    None,
                    &Progress::noop(),
                    &StopFlag::new(),
                )
                .await
                .unwrap()
            }
        };
        embed(GROUP).await;
        embed(OTHER).await;
        let vectors = embedded.load(Ordering::SeqCst);
        assert_eq!(vectors, many + 1);

        age_the_index(root).await;
        assert!(empty_if_all_owed(root, &searched).await.unwrap());
        let stop = StopFlag::new();
        let stopping = Progress::new(Arc::new(StopAtFirstInc(stop.clone())));
        let done = update_keywords(root, GROUP, &Naming::Nobody, &stopping, &stop)
            .await
            .unwrap();
        assert_eq!(done.put, DOCUMENT_BATCH, "stopped after one batch");
        assert_eq!(embed(GROUP).await.removed, 0);
        assert_eq!(embed(OTHER).await.removed, 0);

        assert!(
            !empty_if_all_owed(root, &searched).await.unwrap(),
            "what the stopped pass wrote is kept"
        );
        assert_eq!(indexed(root).await.len(), DOCUMENT_BATCH);
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        assert_eq!(answers(root, &words).await, before);
        embed(GROUP).await;
        embed(OTHER).await;
        assert_eq!(
            embedded.load(Ordering::SeqCst),
            vectors,
            "every vector was kept"
        );
    }

    /// Asks for a stop as soon as a pass has put its first batch.
    struct StopAtFirstInc(StopFlag);

    impl datalib_etl::progress::ProgressSink for StopAtFirstInc {
        fn inc(&self, _delta: u64) {
            self.0.request();
        }
    }

    /// A source whose render store is in another build's shape is left as
    /// the search had it, so an index holding one is not emptied: its
    /// words would be gone until somebody renders it again.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_index_with_a_source_no_pass_can_read_is_not_emptied() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        one_doc(root, GROUP, "d-tea", "Tea, Earl Grey");
        one_doc(root, OTHER, "d-hypo", "a hypospray");
        index_step(root, &[GROUP, OTHER]).await.unwrap();
        age_the_index(root).await;
        into_an_older_shape(root, OTHER).await;

        let searched = [GROUP.to_string(), OTHER.to_string()];
        assert!(!empty_if_all_owed(root, &searched).await.unwrap());
        assert_eq!(update(root).await.put, 1, "the readable one is rewritten");
        assert_eq!(update_of(root, OTHER).await, Done::default());
        let found = answers(root, &["hypospray", "tea"]).await;
        assert_eq!(found[0][0].0, "d-hypo");
        assert_eq!(found[1][0].0, "d-tea");
    }

    /// The index draws a document's text from what the render store keeps:
    /// an item is its envelope and its body, with none of the markup drawn
    /// around it, a section kept whole is drawn as it is, and a chat's
    /// heading, which its reader draws, is not a piece.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_index_draws_from_what_the_store_keeps() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let mut tea = rendered_doc("d-tea", Vec::new());
        tea.heading = Some("Ten Forward".into());
        tea.sections = vec![
            Section::item(
                "m1",
                "msg".into(),
                datalib_etl_render::item::Item {
                    author: Some("Riker".into()),
                    ..datalib_etl_render::item::Item::new(
                        datalib_schema::sections::ItemForm::Message,
                        blocks::typed("Tea, Earl Grey"),
                    )
                },
            ),
            Section::says(
                Some("p2"),
                blocks::markdown("Page 2: the replicator manual"),
            ),
        ];
        let mut message = tea.rows[0].clone();
        message.uuid = "m1".into();
        message.is_document = false;
        message.author = Some("Will Riker".into());
        message.created_at = Some("2026-03-03T14:05:00-08:00".into());
        let mut page = message.clone();
        page.uuid = "p2".into();
        tea.rows.push(message);
        tea.rows.push(page);
        commit(root, &[tea], &[]);

        let docs = draw_batch(root, GROUP, &Names::default(), vec!["d-tea".into()])
            .await
            .unwrap();
        let texts: Vec<&str> = docs[0].sections.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Will Riker — Tue 3 Mar 2026 14:05\n\nTea, Earl Grey\n\n",
                "Page 2: the replicator manual\n",
            ]
        );
        assert_eq!(update(root).await.put, 1);
    }

    /// The embed's speed is over the model's time alone, and a pass that
    /// embedded nothing has none rather than a division by zero.
    #[test]
    fn the_rate_is_chunks_and_kilobytes_a_second_of_the_models_time() {
        let done = Done {
            embedded: 280,
            prompt_bytes: 340_000,
            embed_time: Duration::from_secs(20),
            ..Done::default()
        };
        assert_eq!(done.rate(), Some((14.0, 17.0)));
        assert_eq!(Done::default().rate(), None);
    }

    /// A filed chunk is embedded only while the document is the rendering
    /// it was cut from and makes the prompt it was filed under; else the
    /// next embed cuts the document again.
    #[test]
    fn a_chunk_the_document_no_longer_draws_is_not_embedded() {
        let doc = IndexDoc {
            source_id: GROUP.into(),
            document_uuid: "d".into(),
            key: IndexKey::drawn_now("h"),
            title: "T".into(),
            head: None,
            context: String::new(),
            sections: text::draw(
                &[Piece {
                    words: "hello".into(),
                    framed: true,
                    ..Piece::default()
                }],
                &text::Facts::default(),
            ),
        };
        let drawn = doc.prompted(&four_bytes_a_token).unwrap();
        let node_hash = doc.nodes()[0].hash();
        let owed = OwedChunk {
            document_uuid: "d".into(),
            key: IndexKey::drawn_now("h"),
            node_hash: node_hash.clone(),
            chunk: FiledChunk {
                node: "d".into(),
                chunk: drawn[0].chunk,
                hash: drawn[0].hash.clone(),
            },
        };
        assert_eq!(
            prompts_for(&doc, std::slice::from_ref(&owed)).unwrap(),
            Some(vec![(drawn[0].hash.clone(), drawn[0].prompt.clone())])
        );
        let moved = OwedChunk {
            key: IndexKey::drawn_now("another rendering"),
            ..owed.clone()
        };
        assert_eq!(prompts_for(&doc, &[moved]).unwrap(), None);
        let recut = OwedChunk {
            node_hash: "another cut".into(),
            ..owed.clone()
        };
        assert_eq!(prompts_for(&doc, &[recut]).unwrap(), None);
        let misfiled = OwedChunk {
            chunk: FiledChunk {
                hash: "not-a-chunk-of-it".into(),
                ..owed.chunk.clone()
            },
            ..owed
        };
        assert_eq!(prompts_for(&doc, &[misfiled]).unwrap(), None);
    }

    /// Chunks filed and owed a vector are embedded with no tokenizer: the
    /// prompts are made from the spans filed. Here the first run cut the
    /// documents and its model failed, so the second owes only vectors.
    #[tokio::test(flavor = "multi_thread")]
    async fn filed_chunks_are_embedded_without_the_tokenizer() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let err = embed_with(
            root,
            GROUP,
            four_bytes,
            || -> Result<Fixed> { bail!("the model would not load") },
            None,
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("would not load"), "{err:#}");
        let calls = Arc::new(AtomicUsize::new(0));
        let local = calls.clone();
        let done = embed_with(
            root,
            GROUP,
            never_cut,
            move || Ok(Fixed(local)),
            None,
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!((done.cut, done.embedded), (0, 5));
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert_eq!(unembedded(root, GROUP).await, 0);
    }

    /// Cutting and embedding count on one bar, so its total covers both and
    /// what it counts done never passes it. Each phase once set its own
    /// total over the one count: the Manage row read "0 to go" for most of
    /// an embed, with the chunks still being embedded.
    #[tokio::test(flavor = "multi_thread")]
    async fn cutting_and_embedding_count_on_one_bar() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let bar = Recorder::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let local = calls.clone();
        let done = embed_with(
            root,
            GROUP,
            four_bytes,
            move || Ok(Fixed(local)),
            None,
            &bar.progress(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!((done.cut, done.embedded), (5, 5));
        let (mut total, mut counted) = (0, 0);
        for ev in bar.take() {
            match ev {
                Ev::Length(t) => total = t.unwrap(),
                Ev::Inc(n) => counted += n,
            }
            assert!(counted <= total, "{counted} counted done of {total}");
        }
        assert_eq!(
            (total, counted),
            (10, 10),
            "five documents cut, five chunks embedded"
        );
    }

    /// Five documents of one chunk each, keyword-indexed and owing their
    /// vectors.
    async fn five_docs(root: &Path) {
        for i in 0..5 {
            one_doc(
                root,
                GROUP,
                &format!("d-{i}"),
                &format!("Log entry number {i}"),
            );
        }
        update(root).await;
        assert_eq!(unembedded(root, GROUP).await, 5);
    }

    /// A model that must not be loaded: the run went to Modal, or owed
    /// nothing.
    fn never_opened() -> Result<Fixed> {
        panic!("the local model was loaded for a run that owed it nothing")
    }

    /// Each cached vector, by hash, as the cache keeps it.
    async fn cached(root: &Path) -> BTreeMap<String, Vec<f32>> {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(layout::inference_cache_db(root))
            .read_only(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap();
        let hashes: Vec<String> = test_sql!("SELECT hash FROM vectors")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        pool.close().await;
        let model = datalib_search_index::model_key();
        let cache = InferenceCache::open(&layout::inference_cache_db(root))
            .await
            .unwrap();
        let got = cache.get(&model, &hashes).await.unwrap();
        cache.close().await;
        got.into_iter().collect()
    }

    /// Over the threshold, every owed chunk goes to Modal: one Sandbox per
    /// slice from this release's `-cuda` image on a T4, and each slice's
    /// vectors land in the cache under its prompt's hash, as a local embed
    /// would put them; the local model is never loaded. The next run owes
    /// nothing and makes no Sandbox.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_over_the_threshold_embeds_on_modal() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let fake = FakeModal::new();
        let reported = Arc::new(Reported::default());

        let done = embed_with(
            root,
            GROUP,
            four_bytes,
            never_opened,
            Some(fake.modal(5, true, &[])),
            &Progress::new(reported.clone()),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(done.embedded, 5);
        assert!(done.prompt_bytes > 0);
        assert_eq!(unembedded(root, GROUP).await, 0);
        // fake_embed_prompts answers [prompt length, 1], which the cache
        // keeps at unit length.
        for (hash, vector) in cached(root).await {
            assert_eq!(vector.len(), 2, "{hash}");
            assert!(
                vector[0] > vector[1] && vector[1] > 0.0,
                "{hash}: {vector:?}"
            );
            let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-3, "{hash}: {vector:?}");
        }
        let made = fake.sandboxes();
        assert_eq!(made.len(), 3, "5 prompts, 2 a slice: {made:?}");
        let sent: u64 = made.iter().map(|s| s["lines"].as_u64().unwrap()).sum();
        assert_eq!(sent, 5);
        for s in &made {
            assert_eq!(
                s["image"],
                format!(
                    "ghcr.io/imbue-ai/datalib:{}-cuda",
                    datalib_runtime::build_id::DATALIB_VERSION
                )
            );
            assert_eq!(s["gpu"], "T4");
            // No reservation: Modal's minimum, and whatever the run uses.
            assert!(s["cpu"].is_null() && s["memoryMiB"].is_null(), "{s}");
            assert_eq!(s["app"], "datalib-embed");
            // The model is in the image and the prompts come as files:
            // the code that reads them reaches no network.
            assert_eq!(s["blockNetwork"], true, "{s}");
            // The Sandbox idles and the slice moves as files: its own
            // stdout is what lost answers on a GPU.
            assert_eq!(s["command"][0], "sleep", "{s}");
            let execs = s["execs"].as_array().unwrap();
            assert_eq!(execs.len(), 2, "does it answer, then the work: {s}");
            let script = execs[1][2].as_str().unwrap();
            assert!(
                script.contains("< /tmp/datalib-embed/in.jsonl > /tmp/datalib-embed/out-1.jsonl"),
                "{s}"
            );
            // The answer comes back to a file, never whole into the
            // driver's memory, where a hundred are gigabytes.
            let copied = s["copied"].as_array().unwrap();
            assert_eq!(copied.len(), 1, "{s}");
            assert_eq!(copied[0][0], "/tmp/datalib-embed/out-1.jsonl", "{s}");
            let spooled = Path::new(copied[0][1].as_str().unwrap());
            assert!(!spooled.parent().unwrap().exists(), "{s}");
        }
        assert_eq!(reported.metric("modal_chunks_total{}"), Some(5));
        assert_eq!(reported.metric("modal_sandboxes_total{gpu=T4}"), Some(3));
        assert_eq!(
            reported.metric("modal_sandboxes_failed_total{gpu=T4}"),
            Some(0)
        );
        assert!(reported
            .metric("modal_sandbox_seconds_total{gpu=T4}")
            .is_some());
        assert!(reported
            .metric("modal_cost_estimate_micro_usd_total{gpu=T4}")
            .is_some_and(|c| c > 0));
        let said = reported.last_message();
        assert!(
            said.starts_with("embedded 5 chunks on Modal: 3 T4 Sandbox(es),")
                && said.contains("at list price"),
            "{said}"
        );

        let again = embed_with(
            root,
            GROUP,
            four_bytes,
            never_opened,
            Some(fake.modal(0, true, &[])),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(again, Done::default());
        assert_eq!(fake.sandboxes().len(), 3, "nothing owed, nothing sent");
    }

    /// Under the threshold the run stays here and makes no Sandbox; with
    /// no threshold at all nothing ever leaves.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_under_the_threshold_embeds_here() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let fake = FakeModal::new();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let local = calls.clone();
        let done = embed_with(
            root,
            GROUP,
            four_bytes,
            move || Ok(Fixed(local)),
            Some(fake.modal(6, true, &[])),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(done.embedded, 5);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 5);
        assert!(fake.sandboxes().is_empty());
    }

    /// Over the threshold and not signed in, the run fails before anything
    /// leaves, saying how to sign in or raise the threshold; it does not
    /// quietly embed here. A sign-in Modal itself refuses fails the same way.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_over_the_threshold_without_a_sign_in_fails_loudly() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let fake = FakeModal::new();
        for (signed_in, env, says) in [
            (false, &[][..], "not signed in to Modal"),
            (
                true,
                &[("FAKE_MODAL_SIGNED_OUT", "1")][..],
                "Modal refused the sign-in (Profile is missing credentials",
            ),
        ] {
            let err = embed_with(
                root,
                GROUP,
                four_bytes,
                never_opened,
                Some(fake.modal(1, signed_in, env)),
                &Progress::noop(),
                &StopFlag::new(),
            )
            .await
            .unwrap_err();
            let err = format!("{err:#}");
            for want in [says, "modal setup", What::Chunks.param(), "owes 5 chunks"] {
                assert!(err.contains(want), "{want}: {err}");
            }
            assert_eq!(unembedded(root, GROUP).await, 5);
        }
        assert!(fake.sandboxes().is_empty());
    }

    /// A slice whose Sandbox fails is sent again; one that fails twice is
    /// reported, the step fails, and the vectors the other slices brought
    /// back are cached all the same, so the next run owes only the rest.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slice_that_fails_twice_is_owed_by_the_next_run() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let fake = FakeModal::new();
        let reported = Arc::new(Reported::default());
        let done = embed_with(
            root,
            GROUP,
            four_bytes,
            never_opened,
            Some(fake.modal(0, true, &[("FAKE_MODAL_FAIL", "1")])),
            &Progress::new(reported.clone()),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(done.embedded, 5, "the first failure is sent again");
        assert_eq!(fake.sandboxes().len(), 4);
        // The failed attempt ran, so it is counted and priced.
        assert_eq!(reported.metric("modal_sandboxes_total{gpu=T4}"), Some(4));
        assert_eq!(
            reported.metric("modal_sandboxes_failed_total{gpu=T4}"),
            Some(1)
        );
        assert!(
            reported
                .last_message()
                .contains("4 T4 Sandbox(es), 1 of them failed"),
            "{}",
            reported.last_message()
        );

        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let fake = FakeModal::new();
        let err = embed_with(
            root,
            GROUP,
            four_bytes,
            never_opened,
            // One at a time, so the first slice is the one that fails twice.
            Some(fake.modal_with(0, true, &[("FAKE_MODAL_FAIL", "2")], 1)),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("2 of 5 chunks could not be embedded on Modal"),
            "{err}"
        );
        assert!(
            err.contains("This run embedded 3 chunks on Modal: 4 T4 Sandbox(es), 2 of them failed"),
            "the error says what the run spent: {err}"
        );
        assert_eq!(unembedded(root, GROUP).await, 2);
    }

    /// A Sandbox whose `embed-prompts` loaded another model than the one
    /// this build files vectors under, as the last release's image does for
    /// a build of main after the pin moved, or that names no model, as an
    /// image from before replies named one does, is refused: the run fails
    /// naming both, and not one of its vectors is cached under this build's
    /// model, where search would read it as this model's.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandbox_with_another_model_is_refused_and_caches_nothing() {
        let old = &datalib_runtime::models::KEPT_EMBED_MODELS[0];
        let old_key = format!("{}@{}", old.file, old.sha256);
        let wanted = datalib_search_index::model_key();
        assert_ne!(old_key, wanted, "the kept model is another model");
        for (said, says) in [(old_key.as_str(), old_key.as_str()), ("", "named no model")] {
            let td = tempfile::tempdir().unwrap();
            let root = td.path();
            five_docs(root).await;
            let fake = FakeModal::new();
            let err = embed_with(
                root,
                GROUP,
                four_bytes,
                never_opened,
                Some(fake.modal(0, true, &[("FAKE_EMBED_MODEL", said)])),
                &Progress::noop(),
                &StopFlag::new(),
            )
            .await
            .unwrap_err();
            let err = format!("{err:#}");
            for want in [says, wanted.as_str(), modal::IMAGE_ENV] {
                assert!(err.contains(want), "{said:?}: wants {want}: {err}");
            }
            assert_eq!(unembedded(root, GROUP).await, 5, "{said:?}");
            assert!(cached(root).await.is_empty(), "{said:?}");
        }
    }

    /// A Sandbox that hands back only part of a slice, with no error, as a
    /// T4's stdout did on Modal: the vectors that came are kept, and only
    /// the prompts still missing go out again. Every Sandbox here answers
    /// half its slice, so a slice of two is two Sandboxes, and all five
    /// chunks still arrive.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_short_answer_keeps_what_came_and_sends_only_the_rest() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        five_docs(root).await;
        let fake = FakeModal::new();
        let done = embed_with(
            root,
            GROUP,
            four_bytes,
            never_opened,
            Some(fake.modal_with(0, true, &[("FAKE_MODAL_SHORT", "99")], 1)),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(done.embedded, 5);
        assert_eq!(unembedded(root, GROUP).await, 0);
        let made = fake.sandboxes();
        let sent: Vec<u64> = made.iter().map(|s| s["lines"].as_u64().unwrap()).collect();
        assert_eq!(
            sent,
            [2, 1, 2, 1, 1],
            "each slice of two, then its one missing prompt"
        );
    }

    /// Chunks of uneven length, the long ones first, cut into slices of
    /// about equal expected work: the slices of long chunks hold fewer of
    /// them. Cut by count, eight to a slice, the first two slices would
    /// carry 2.3 times the work of the last two.
    #[tokio::test(flavor = "multi_thread")]
    async fn uneven_chunks_go_out_in_slices_of_about_equal_work() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let long = "Plasma conduit readings logged. ".repeat(95);
        for i in 0..8 {
            one_doc(root, GROUP, &format!("a-{i}"), &format!("Deck {i}. {long}"));
        }
        for i in 0..24 {
            let text = format!("Tea, Earl Grey, hot, {i:02}.");
            one_doc(root, GROUP, &format!("b-{i:02}"), &text);
        }
        update(root).await;
        assert_eq!(unembedded(root, GROUP).await, 32);
        let fake = FakeModal::new();
        let mut on_modal = fake.modal_with(0, true, &[], 4);
        let driver = on_modal.driver;
        on_modal.driver = Box::new(move || {
            let mut driver = driver()?;
            // A test's prompts are a second or two of work in all.
            driver.options.slicing = modal::Slicing {
                least: Duration::ZERO,
                ..modal::Slicing::CHUNKS
            };
            Ok(driver)
        });
        let done = embed_with(
            root,
            GROUP,
            four_bytes,
            never_opened,
            Some(on_modal),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(done.embedded, 32);

        let slices: Vec<(usize, Duration)> = fake
            .sandboxes()
            .iter()
            .map(|s| {
                let bytes: Vec<usize> = serde_json::from_value(s["promptBytes"].clone()).unwrap();
                let work = bytes.iter().map(|&b| modal::expected_work(b)).sum();
                (bytes.len(), work)
            })
            .collect();
        assert_eq!(slices.len(), 4, "one slice a Sandbox: {slices:?}");
        assert_eq!(slices.iter().map(|s| s.0).sum::<usize>(), 32);
        let counts = || slices.iter().map(|s| s.0);
        let works = || slices.iter().map(|s| s.1.as_secs_f64());
        let fewest = counts().min().unwrap();
        assert!(
            counts().max().unwrap() >= 2 * fewest,
            "the slices' prompts are uneven: {slices:?}"
        );
        let lightest = works().fold(f64::MAX, f64::min);
        assert!(
            works().fold(0.0, f64::max) < 1.5 * lightest,
            "the slices' work is about equal: {slices:?}"
        );
    }

    /// Runs five chunks, a slice of two at a time, over the stand-in with
    /// `env` set.
    async fn embed_five(fake: &FakeModal, env: &[(&str, &str)]) -> Result<Done> {
        let td = tempfile::tempdir().unwrap();
        five_docs(td.path()).await;
        embed_with(
            td.path(),
            GROUP,
            four_bytes,
            never_opened,
            Some(fake.modal_with(0, true, env, 1)),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
    }

    /// A Sandbox Modal has placed but that does not answer yet is asked
    /// again, not ended and replaced: on Modal 34 running Sandboxes were
    /// ended that way, each the moment the SDK's ten seconds of retries ran
    /// out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandbox_still_starting_is_waited_for() {
        let fake = FakeModal::new();
        let done = embed_five(&fake, &[("FAKE_MODAL_SILENT", "3")])
            .await
            .unwrap();
        assert_eq!(done.embedded, 5);
        assert_eq!(fake.sandboxes().len(), 3, "one Sandbox a slice, no more");
    }

    /// One whose host did not resolve at the first call is asked again on a
    /// new handle: the SDK's connection does not look the name up again for
    /// 30 s, and on Modal 69 of 100 Sandboxes answered one to two minutes
    /// late that way. The handle let go is not used again, to end the
    /// Sandbox either: every one made is logged, which it is once ended.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandbox_whose_host_did_not_resolve_is_asked_on_a_new_handle() {
        let fake = FakeModal::new();
        let done = embed_five(&fake, &[("FAKE_MODAL_UNRESOLVED", "1")])
            .await
            .unwrap();
        assert_eq!(done.embedded, 5);
        assert_eq!(fake.sandboxes().len(), 3, "one Sandbox a slice, no more");
    }

    /// One that never answers is given up on in bounded time, a second is
    /// tried, and the error says which Sandbox, that it was running, and
    /// what the call failed with.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandbox_that_never_answers_is_given_up_on() {
        let fake = FakeModal::new();
        let err = embed_five(&fake, &[("FAKE_MODAL_SILENT", "1000000")])
            .await
            .unwrap_err();
        let err = format!("{err:#}");
        for want in [
            "5 of 5 chunks could not be embedded on Modal",
            "sb-fake-2 is running and does not answer",
            "UNAVAILABLE: not answering",
        ] {
            assert!(err.contains(want), "{want}: {err}");
        }
        assert_eq!(fake.sandboxes().len(), 6, "two a slice");
    }

    /// One that really ended is replaced at once, and its end is known from
    /// Modal, not guessed from the call that failed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandbox_that_ended_is_replaced() {
        let fake = FakeModal::new();
        let done = embed_five(&fake, &[("FAKE_MODAL_GONE", "1")])
            .await
            .unwrap();
        assert_eq!(done.embedded, 5);
        assert_eq!(fake.sandboxes().len(), 4);
        let err = embed_five(&FakeModal::new(), &[("FAKE_MODAL_GONE", "9")])
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("sb-fake-2 ended with 1"),
            "{err:#}"
        );
    }

    /// A laptop that wakes with no network: nothing reaches Modal for a
    /// while, whatever the slice was doing when it went. It is waited out,
    /// and no attempt is spent on it. A network that stays gone ends the
    /// run, in bounded time.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_network_that_is_gone_is_waited_out() {
        // Every call a slice makes: create, exec, writeText, exec, readText,
        // terminate.
        for from in ["0", "1", "2", "3", "4", "5"] {
            let fake = FakeModal::new();
            let done = embed_five(
                &fake,
                &[
                    ("FAKE_MODAL_OFFLINE_FROM", from),
                    ("FAKE_MODAL_OFFLINE", "4"),
                ],
            )
            .await
            .unwrap_or_else(|e| panic!("gone from call {from}: {e:#}"));
            assert_eq!(done.embedded, 5, "gone from call {from}");
            assert_eq!(fake.sandboxes().len(), 3, "gone from call {from}");
        }

        let err = embed_five(&FakeModal::new(), &[("FAKE_MODAL_OFFLINE", "1000000")])
            .await
            .unwrap_err();
        let err = format!("{err:#}");
        for want in ["5 of 5 chunks could not be embedded", "ENETUNREACH"] {
            assert!(err.contains(want), "{want}: {err}");
        }
    }

    /// A process nobody hears from again is given up on at the Sandbox's
    /// limit, and the driver exits though the SDK still waits: the SDK
    /// retries that wait for ever.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wait_that_never_ends_is_given_up_at_the_sandboxs_limit() {
        let td = tempfile::tempdir().unwrap();
        five_docs(td.path()).await;
        let fake = FakeModal::new();
        let mut modal = fake.modal_with(0, true, &[("FAKE_MODAL_HANG", "1")], 3);
        let driver = modal.driver;
        modal.driver = Box::new(move || {
            let mut driver = driver()?;
            driver.options.timeout_ms = 1000;
            Ok(driver)
        });
        let err = embed_with(
            td.path(),
            GROUP,
            four_bytes,
            never_opened,
            Some(modal),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("is past its limit of 1 s"),
            "{err:#}"
        );
    }

    /// A stop while every Sandbox still waits for a GPU ends them all: the
    /// SDK names a Sandbox only once Modal has placed it, so these were
    /// left to start after the run had gone, and idle, billed, to their
    /// limit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_ends_the_sandboxes_still_waiting_for_a_gpu() {
        let td = tempfile::tempdir().unwrap();
        five_docs(td.path()).await;
        let fake = FakeModal::new();
        let stop = StopFlag::new();
        let progress = Progress::noop();
        let run = embed_with(
            td.path(),
            GROUP,
            four_bytes,
            never_opened,
            Some(fake.modal_with(0, true, &[("FAKE_MODAL_QUEUED", "99")], 3)),
            &progress,
            &stop,
        );
        let queued = |fake: &FakeModal| fake.queue().iter().filter(|(e, _)| e == "queued").count();
        let stop_once_queued = async {
            let deadline = Instant::now() + Duration::from_secs(60);
            while queued(&fake) < 3 {
                assert!(
                    Instant::now() < deadline,
                    "three Sandboxes never queued: {:?}",
                    fake.queue()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            stop.request();
        };
        let (done, ()) = tokio::join!(run, stop_once_queued);
        assert_eq!(done.unwrap().embedded, 0);
        let ended: std::collections::BTreeSet<String> = fake
            .queue()
            .into_iter()
            .filter(|(e, _)| e == "ended")
            .map(|(_, id)| id)
            .collect();
        let want: std::collections::BTreeSet<String> =
            (1..=3).map(|n| format!("sb-fake-{n}")).collect();
        assert_eq!(ended, want);
    }

    /// Many Sandboxes answering while the step is slow to read: each
    /// slice waiting on stdout once added a `drain` listener of its own,
    /// and past ten Node printed `MaxListenersExceededWarning` on every
    /// write, which the step logged as the driver's own lines.
    #[tokio::test(flavor = "multi_thread")]
    async fn many_slices_waiting_on_a_full_stdout_share_one_wait() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const SLICES: usize = 20;
        let fake = FakeModal::new();
        let modal = fake.modal_with(0, true, &[], SLICES);
        let driver = (modal.driver)().unwrap();
        let spool = tempfile::tempdir().unwrap();
        let mut child = driver.command(spool.path()).unwrap().spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        // A hash longer than a pipe holds, so every answer's write fills it.
        let long = "h".repeat(128 * 1024);
        for i in 0..SLICES {
            let mut lines = modal::request_line(&format!("{i:02}{long}"), "tea");
            lines.push_str(&modal::slice_end_line(&modal::Slice {
                items: 1,
                bytes: 3,
                expected: modal::expected_work(3),
            }));
            stdin.write_all(lines.as_bytes()).await.unwrap();
        }
        drop(stdin);

        // Nothing reads stdout until every Sandbox has ended, so each
        // slice is waiting on it by then.
        let deadline = Instant::now() + Duration::from_secs(60);
        while fake.sandboxes().len() < SLICES {
            assert!(
                Instant::now() < deadline,
                "only {} of {SLICES} Sandboxes ended",
                fake.sandboxes().len()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut out = String::new();
        stdout.read_to_string(&mut out).await.unwrap();
        let mut err = String::new();
        stderr.read_to_string(&mut err).await.unwrap();
        assert!(child.wait().await.unwrap().success(), "{err}");

        let vectors = out.lines().filter(|l| l.contains("\"vector\"")).count();
        assert_eq!(vectors, SLICES, "every answer arrived");
        assert!(!err.contains("MaxListenersExceededWarning"), "{err}");
    }
}
