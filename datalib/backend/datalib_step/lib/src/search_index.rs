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

use anyhow::{anyhow, bail, Context, Result};
use datalib_embedder::{Device, Embedder};
use datalib_etl::progress::{Progress, RunBar};
use datalib_etl::stop::StopFlag;
use datalib_etl_render::indexed_markdown::{
    self, ChangedPieces, IndexChanges, IndexedMarkdownStore,
};
use datalib_runtime::layout;
#[cfg(test)]
use datalib_search_index::text::{self, Piece, INDEX_TEXT_VERSION};
use datalib_search_index::{
    ChunkedDoc, FiledChunk, Index, IndexDoc, IndexKey, InferenceCache, OwedChunk, ReadAt,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::modal::{self, Reply, Route, SignIn};

/// Documents read and indexed together, one transaction each.
const DOCUMENT_BATCH: usize = 200;
/// Chunks embedded between two writes to the cache, and two checks for a stop.
const CHUNK_BATCH: usize = 32;
/// Vectors from Modal written to the cache together.
const MODAL_PUT_BATCH: usize = 256;

/// The model's tokenizer as the chunker counts with it: where each of a
/// text's tokens ends ([`datalib_search_index::chunk::TokenEnds`]).
pub(crate) type Cutter = Box<dyn Fn(&str) -> Result<Vec<usize>> + Send + Sync>;

/// What a keyword pass or an embed did, for its log line.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Done {
    pub(crate) put: usize,
    /// Of those put, the documents a keyword pass drew only around what
    /// changed in them.
    pub(crate) by_node: usize,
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

/// `IndexedMarkdownStore::index_docs` off the runtime, opening the store at
/// its head.
async fn draw_batch(root: &Path, group: &str, uuids: Vec<String>) -> Result<Vec<IndexDoc>> {
    let render_root = datalib_etl::layout::render_markdown_root(root, group);
    let group = group.to_string();
    tokio::task::spawn_blocking(move || {
        let Some(store) = IndexedMarkdownStore::open_for_reading(&render_root, None)? else {
            return Ok(Vec::new());
        };
        let out = store.index_docs(&group, &uuids);
        store.close();
        out
    })
    .await
    .context("render store read panicked")?
}

/// A source's render store, as a keyword pass finds it.
enum Rendered {
    /// A source in the config whose render has not run yet has no file; it
    /// is read as a store with nothing in it, like the grid pass does.
    NotYet,
    Store(Arc<IndexedMarkdownStore>),
    /// Another build's, which its source's next render rewrites.
    InAnotherShape(anyhow::Error),
}

async fn open_rendered(root: &Path, group: &str) -> Result<Rendered> {
    let render_root = datalib_etl::layout::render_markdown_root(root, group);
    if !indexed_markdown::path_for(&render_root).is_file() {
        return Ok(Rendered::NotYet);
    }
    let opened = tokio::task::spawn_blocking(move || {
        IndexedMarkdownStore::open_for_reading(&render_root, None)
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
    let index = Index::open(&layout::grid_index_db(root)).await?;
    let out = async {
        if !index.every_document_drawn_otherwise().await? {
            return Ok(false);
        }
        for source in searched {
            match open_rendered(root, source).await? {
                Rendered::NotYet => {}
                Rendered::Store(store) => close_rendered(store).await?,
                Rendered::InAnotherShape(_) => return Ok(false),
            }
        }
        index.empty().await?;
        Ok(true)
    }
    .await;
    index.close().await;
    out
}

/// One source's documents in the search index, brought in line with its
/// render store: the `unified_grid_and_search_index` step's keyword pass, once per searched source.
/// The store is read at one commit for the whole pass, and a source whose
/// store and text version are where its last finished pass left them is
/// not read at all. A source not rendered yet has no store, and nothing
/// of it is indexed.
pub(crate) async fn update_keywords(
    root: &Path,
    group: &str,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let store = match open_rendered(root, group).await? {
        Rendered::NotYet => None,
        Rendered::Store(store) => Some(store),
        // The grid pass files it as the source's problem, saying what
        // to run; the search keeps the source as it had it until then.
        Rendered::InAnotherShape(e) => {
            tracing::debug!(group, error = %format!("{e:#}"), "left as the search had it");
            return Ok(Done::default());
        }
    };
    let index = Index::open(&layout::grid_index_db(root)).await;
    let out = match index {
        Ok(index) => {
            let out = keyword_pass(&index, group, store.clone(), progress, stop).await;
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

/// A document filed node by node is drawn whole instead past this many
/// changed pieces and rows: by then drawing it whole reads less.
const BY_NODE_AT_MOST: usize = 64;

/// What a keyword pass owes: documents to draw whole, documents to draw
/// around what changed in them, and documents to remove.
#[derive(Debug, Default)]
struct KeywordsOwed {
    whole: Vec<String>,
    by_node: Vec<(String, String, ChangedPieces)>,
    remove: Vec<String>,
    /// Documents the store holds with no text kept.
    no_text: usize,
}

async fn keyword_pass(
    index: &Index,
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
            tokio::task::spawn_blocking(move || read_at(Some(&store)))
                .await
                .context("render store read panicked")??
        }
    };
    let last = index.read_at(group).await?;
    if reading.is_some() && last == reading {
        return Ok(done);
    }
    // From the commit the last finished pass read, when it drew the text
    // as this build does: only the documents the diff since names.
    let since = last.filter(|at| at.text_version == datalib_search_index::text::INDEX_TEXT_VERSION);
    let changes = match &store {
        None => IndexChanges::default(),
        Some(store) => {
            let store = Arc::clone(store);
            tokio::task::spawn_blocking(move || {
                store.index_changes_since(
                    since
                        .as_ref()
                        .map(|at| (at.commit.as_str(), at.tree.as_deref())),
                )
            })
            .await
            .context("render store read panicked")??
        }
    };
    // The commit the last pass read is cleared first, so a pass cut short
    // is never taken for a finished one.
    index.set_read_at(group, None).await?;
    let owed = keywords_owed(index, group, store.as_ref(), changes).await?;
    done.left_for_next_pass += owed.no_text;
    progress.set_message(&format!("search index: keywords for {group}"));
    progress.set_length(Some((owed.whole.len() + owed.by_node.len()) as u64));
    let mut cut_short = false;
    if let Some(store) = &store {
        for batch in owed.whole.chunks(DOCUMENT_BATCH) {
            if stop.requested() {
                cut_short = true;
                break;
            }
            let store = Arc::clone(store);
            let (source, uuids) = (group.to_string(), batch.to_vec());
            let docs = tokio::task::spawn_blocking(move || store.index_docs(&source, &uuids))
                .await
                .context("render store read panicked")??;
            done.left_for_next_pass += batch.len() - docs.len();
            done.put += index.put(&docs).await?;
            progress.inc(batch.len() as u64);
        }
        for batch in owed.by_node.chunks(DOCUMENT_BATCH) {
            if cut_short || stop.requested() {
                cut_short = true;
                break;
            }
            let store = Arc::clone(store);
            let (source, batch) = (group.to_string(), batch.to_vec());
            let parts = tokio::task::spawn_blocking(move || {
                batch
                    .iter()
                    .map(|(doc, title, changed)| store.index_nodes(&source, doc, title, changed))
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .context("render store read panicked")??;
            let wrote = index.put_nodes(&parts).await?;
            done.put += wrote;
            done.by_node += wrote;
            progress.inc(parts.len() as u64);
        }
    }
    index.remove(&owed.remove).await?;
    done.removed = owed.remove.len();
    if !cut_short && done.left_for_next_pass == 0 {
        index.set_read_at(group, reading.as_ref()).await?;
    }
    Ok(done)
}

/// What a keyword pass owes for `changes`. With no diff, every document
/// the store holds is drawn whole, and `put` leaves those it already holds
/// as they are. A document named is drawn around what changed in it where
/// its frame is the one the index holds and it is filed node by node, and
/// drawn whole otherwise; with a place moved, so is every document whose
/// frame moved.
async fn keywords_owed(
    index: &Index,
    group: &str,
    store: Option<&Arc<IndexedMarkdownStore>>,
    changes: IndexChanges,
) -> Result<KeywordsOwed> {
    let mut owed = KeywordsOwed::default();
    let Some(store) = store else {
        owed.remove = index.indexed(group).await?.into_keys().collect();
        return Ok(owed);
    };
    let frames_of = |uuids: Option<Vec<String>>| {
        let store = Arc::clone(store);
        async move {
            tokio::task::spawn_blocking(move || store.index_frames(uuids.as_deref()))
                .await
                .context("render store read panicked")?
        }
    };
    let Some(named) = changes.named else {
        let held = index.indexed(group).await?;
        let frames = frames_of(None).await?;
        owed.remove = held
            .into_keys()
            .filter(|uuid| !frames.contains_key(uuid))
            .collect();
        owed.whole = frames.into_keys().collect();
        return Ok(owed);
    };
    let uuids: Vec<String> = named.keys().cloned().collect();
    let frames = frames_of(Some(uuids.clone())).await?;
    let filed = index.filed_in(group, &uuids).await?;
    for (doc, changed) in &named {
        match frames.get(doc) {
            None if filed.contains_key(doc) => owed.remove.push(doc.clone()),
            None => {}
            Some(None) => owed.no_text += 1,
            Some(Some(frame)) => {
                let same_frame = filed.get(doc).is_some_and(|f| {
                    f.frame == frame.frame
                        && f.key.text_version == datalib_search_index::text::INDEX_TEXT_VERSION
                });
                let few = changed.keys.len() + changed.uuids.len() <= BY_NODE_AT_MOST;
                if same_frame && frame.by_node && few {
                    owed.by_node
                        .push((doc.clone(), frame.title.clone(), changed.clone()));
                } else {
                    owed.whole.push(doc.clone());
                }
            }
        }
    }
    if changes.places_moved {
        let held = index.frames(group).await?;
        for (doc, frame) in frames_of(None).await? {
            if named.contains_key(&doc) {
                continue;
            }
            match frame {
                None => owed.no_text += 1,
                Some(frame) if held.get(&doc) != Some(&frame.frame) => owed.whole.push(doc),
                Some(_) => {}
            }
        }
    }
    Ok(owed)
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

/// Where a run that owes enough chunks sends them
/// (`embed_on_modal_from_n_chunks`), and how it gets there.
pub(crate) struct Modal {
    pub(crate) threshold: u64,
    pub(crate) sign_in: Box<dyn FnOnce() -> SignIn + Send>,
    pub(crate) driver: Box<dyn FnOnce() -> Result<modal::Driver> + Send>,
}

impl Modal {
    /// This process's sign-in and the driver in its runtime.
    pub(crate) fn for_this_process(threshold: u64) -> Modal {
        Modal {
            threshold,
            sign_in: Box::new(SignIn::of_this_process),
            driver: Box::new(modal::Driver::from_runtime),
        }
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
    let open = move || {
        let embedder = Embedder::open(&model.path()?, Device::Best, 0)?;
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
    // Read-only: an embed writes only the cache, and a writer of the
    // index's file (a keyword pass, the grid's load) must not hold it up.
    let Some(reader) = datalib_unified_grid_and_search_index::search_index::open(root).await?
    else {
        return Ok(Done::default());
    };
    let indexed = reader.documents_of(group).await;
    let finished = reader.pass_finished(group).await;
    reader.close().await;
    let (indexed, finished) = (indexed?, finished?);
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    // Documents cut and chunks embedded on one bar: the runner keeps one
    // total and one count per step (`dag/README.md` § "One bar per step").
    let bar = RunBar::new(progress, 0);
    let out = async {
        let cut = cut_owed(
            &cache, root, group, &indexed, finished, cutter, progress, &bar, stop,
        )
        .await?;
        if stop.requested() {
            return Ok(cut);
        }
        let embedded =
            embed_into(&cache, root, group, open, on_modal, progress, &bar, stop).await?;
        Ok(Done {
            cut: cut.cut,
            removed: cut.removed,
            left_for_next_pass: cut.left_for_next_pass + embedded.left_for_next_pass,
            ..embedded
        })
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
    indexed: &BTreeMap<String, IndexKey>,
    finished: bool,
    cutter: impl FnOnce() -> Result<Cutter> + Send + 'static,
    progress: &Progress,
    bar: &RunBar,
    stop: &StopFlag,
) -> Result<Done> {
    let mut done = Done::default();
    let model = datalib_search_index::model_key();
    let owed = datalib_search_index::owed(indexed, &cache.chunked(&model, group).await?);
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
        let drawn = draw_batch(root, group, batch.to_vec()).await?;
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
        for doc in draw_batch(root, group, uuids.to_vec()).await? {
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

/// What the Modal driver said, besides vectors.
#[derive(Default)]
struct FromModal {
    embedded: usize,
    usage: modal::Usage,
    truncated: usize,
    failed: usize,
    first_error: Option<String>,
    fatal: Option<(String, bool)>,
    /// Why a vector was refused: it came from another model than
    /// this build's. The first one ends the run.
    wrong_model: Option<String>,
}

/// Every owed chunk sent to Modal through the driver (`crate::modal`):
/// prompts in on its stdin as the documents are read, vectors out of its
/// stdout into the cache as each slice returns. A stop interrupts the
/// driver, which ends its Sandboxes; what was cached stays, and the next
/// run owes the rest. Of the remote work, only its counts are kept.
#[allow(clippy::too_many_arguments)]
async fn embed_on_modal(
    cache: &InferenceCache,
    root: &Path,
    group: &str,
    by_doc: &OwedByDoc,
    owed: usize,
    on_modal: Modal,
    progress: &Progress,
    bar: &RunBar,
    stop: &StopFlag,
) -> Result<Done> {
    let threshold = on_modal.threshold;
    if !(on_modal.sign_in)().signed_in() {
        bail!(modal::not_signed_in(
            group,
            owed,
            threshold,
            "this machine is not signed in to Modal"
        ));
    }
    let driver = (on_modal.driver)()?;
    let expected: Duration = by_doc
        .values()
        .flatten()
        .map(|o| modal::expected_work(chunk_bytes(&o.chunk)))
        .sum();
    let mut slicer = modal::Slicer::new(expected, driver.options.sandboxes, driver.options.slicing);
    tracing::info!(
        owed,
        threshold,
        image = %driver.options.image,
        gpu = %driver.options.gpu,
        sandboxes = driver.options.sandboxes,
        expected_secs = expected.as_secs(),
        slice_secs = slicer.budget.as_secs(),
        "embedding on Modal: {owed} chunks owed, at least `{}` of {threshold}",
        modal::PARAM
    );
    let mut child = driver
        .command()?
        .spawn()
        .with_context(|| format!("start the Modal driver with {}", driver.node.display()))?;
    let stdin = child.stdin.take().context("the driver's stdin")?;
    let stdout = child.stdout.take().context("the driver's stdout")?;
    let stderr = child.stderr.take().context("the driver's stderr")?;
    let started = Instant::now();
    let model = datalib_search_index::model_key();
    let options = driver.options.clone();

    let feed = async move {
        let mut stdin = stdin;
        let mut left_for_next_pass = 0;
        let mut prompt_bytes = 0;
        let owing: Vec<String> = by_doc.keys().cloned().collect();
        'docs: for uuids in owing.chunks(DOCUMENT_BATCH) {
            for doc in draw_batch(root, group, uuids.to_vec()).await? {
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
                    let mut lines = modal::request_line(&hash, &prompt);
                    if let Some(slice) = slicer.push(chunk_bytes(&owed.chunk)) {
                        lines.push_str(&modal::slice_end_line(&slice));
                    }
                    stdin
                        .write_all(lines.as_bytes())
                        .await
                        .context("write to the Modal driver")?;
                }
            }
        }
        if let Some(slice) = slicer.finish() {
            stdin
                .write_all(modal::slice_end_line(&slice).as_bytes())
                .await
                .context("write to the Modal driver")?;
        }
        stdin.shutdown().await.ok();
        Ok::<_, anyhow::Error>((left_for_next_pass, prompt_bytes))
    };
    let collect = async {
        let mut from = FromModal::default();
        let mut lines = BufReader::new(stdout).lines();
        let mut batch: Vec<(String, Vec<f32>)> = Vec::new();
        while let Some(line) = lines.next_line().await.context("read the Modal driver")? {
            match serde_json::from_str::<Reply>(&line)
                .with_context(|| format!("the Modal driver said {:.200}", line))?
            {
                Reply::Vector {
                    hash,
                    vector,
                    cut,
                    model: made_by,
                } => {
                    if let Err(why) = modal::check_model(made_by.as_deref(), &model, &options.image)
                    {
                        from.wrong_model = Some(why);
                        modal::interrupt(&child);
                        break;
                    }
                    from.truncated += usize::from(cut);
                    batch.push((hash, vector));
                }
                Reply::Failed { failed, error } => {
                    from.failed += failed.len();
                    from.first_error.get_or_insert(error);
                }
                Reply::Fatal { fatal, sign_in } => from.fatal = Some((fatal, sign_in)),
                Reply::Sandbox { sandbox_ms, ok } => {
                    from.usage.add(sandbox_ms, ok);
                    modal::report(progress, &from.usage, &options);
                }
            }
            if batch.len() >= MODAL_PUT_BATCH {
                cache.put(&model, &batch).await?;
                from.embedded += batch.len();
                bar.did(batch.len() as u64);
                progress.metric("modal_chunks_total", &[], from.embedded as i64);
                batch.clear();
            }
        }
        cache.put(&model, &batch).await?;
        from.embedded += batch.len();
        bar.did(batch.len() as u64);
        progress.metric("modal_chunks_total", &[], from.embedded as i64);
        Ok::<_, anyhow::Error>(from)
    };
    let said = async {
        let mut last = Vec::new();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::info!(group, "{line}");
            last.push(line);
            if last.len() > 5 {
                last.remove(0);
            }
        }
        last
    };
    let watch = async {
        while !stop.requested() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        modal::interrupt(&child);
        std::future::pending::<()>().await
    };
    let (fed, collected, last) = tokio::select! {
        out = async { tokio::join!(feed, collect, said) } => out,
        () = watch => unreachable!("the watch never ends"),
    };
    let status = child.wait().await.context("wait for the Modal driver")?;
    let from = collected?;
    if let Some((fatal, sign_in)) = from.fatal {
        if sign_in {
            bail!(modal::not_signed_in(
                group,
                owed,
                threshold,
                &format!("Modal refused the sign-in ({fatal})")
            ));
        }
        bail!("the Modal driver could not start: {fatal}");
    }
    if let Some(why) = from.wrong_model {
        bail!(why);
    }
    let done = Done {
        owed,
        embedded: from.embedded,
        truncated: from.truncated,
        embed_time: started.elapsed(),
        ..Done::default()
    };
    // The row's closing words on a run that ended well or was stopped. A
    // failed run says the same in its error, which the row shows instead.
    let spent = modal::summary(from.embedded, &from.usage, &options);
    tracing::info!(group, "{spent}");
    if stop.requested() {
        progress.set_message(&spent);
        return Ok(done);
    }
    let (left_for_next_pass, prompt_bytes) = fed?;
    if !status.success() {
        bail!(
            "the Modal driver exited {status}: {}. So far it {spent}",
            last.join(" | ")
        );
    }
    if from.failed > 0 {
        bail!(
            "{} of {owed} chunks could not be embedded on Modal ({}); the {} that were are \
             cached, and the next run sends the rest again. This run {spent}",
            from.failed,
            from.first_error.unwrap_or_default(),
            from.embedded
        );
    }
    progress.set_message(&spent);
    Ok(Done {
        left_for_next_pass,
        prompt_bytes,
        ..done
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
/// model not kept (`datalib_search_index::kept_models`) and every vector
/// nothing filed for its model names. Returns how many vectors went.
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
/// was put in `not_searched`. Returns how many went.
pub(crate) async fn keep_searched(root: &Path, searched: &[String]) -> Result<usize> {
    let index = Index::open(&layout::grid_index_db(root)).await?;
    let out = index.keep_sources(searched).await;
    index.close().await;
    out
}

/// Where the pinned embedding model is, once provisioned.
pub fn model_file(models_dir: &Path) -> PathBuf {
    models_dir.join(datalib_runtime::models::EMBED_MODELS[0].relative_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use datalib_etl_render::blocks;
    use datalib_etl_render::grid_index::RenderedDocument;
    use datalib_etl_render::section::Section;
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

    fn rendered_doc_of(group: &str, uuid: &str, sections: Vec<Section>) -> RenderedDocument {
        let row = DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Test)
            .kind(datalib_schema::kinds::Kind::new("Test"))
            .source_label("Test")
            .name(Some("Ten Forward".to_string()))
            .words("body")
            .document_uuid(Some(uuid.to_string()))
            .is_document(true)
            .item_count(Some(1))
            .build()
            .unwrap();
        RenderedDocument {
            heading: None,
            text_hash_blake3: None,
            document_uuid: uuid.to_string(),
            source_id: group.to_string(),
            render_unit_key: None,
            render_version: 1,
            rows: vec![row],
            sections,
            front: Default::default(),
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn thread(text: &str) -> Vec<Section> {
        vec![
            Section::says(None, blocks::markdown("# Ten Forward")),
            Section::in_box("m1", "msg".into(), blocks::markdown(text)),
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

    /// The keyword pass, in the grid index's file as the step opens it
    /// first.
    async fn update_of(root: &Path, group: &str) -> Done {
        let grid = datalib_etl_render::grid_index::open_index(&layout::grid_index_db(root))
            .await
            .unwrap();
        datalib_etl_render::grid_index::close_index(grid)
            .await
            .unwrap();
        update_keywords(root, group, &Progress::noop(), &StopFlag::new())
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
        let doc = rendered_doc_of(group, uuid, thread(text));
        commit_of(root, group, &[doc], &[]);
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
    /// or a chunk with no vector. What the index step reports.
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
        let stop = StopFlag::new();
        stop.request();
        let done = update_keywords(root, GROUP, &Progress::noop(), &stop)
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
            .map(|u| rendered_doc(u, thread(u)))
            .collect();
        commit(root, &docs, &[]);
        let bar = Recorder::default();
        let stop = StopFlag::new();
        update_keywords(root, GROUP, &bar.progress(), &stop)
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

        update_keywords(root, GROUP, &bar.progress(), &stop)
            .await
            .unwrap();
        assert_eq!(bar.take(), [], "the store has not moved");

        one_doc(root, GROUP, "d-quarters", "Captain's quarters");
        update_keywords(root, GROUP, &bar.progress(), &stop)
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
                    &crate::unified_grid_and_search_index::Params { not_searched },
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

    /// One piece of [`keyed_chat`]: a message, a second piece of a
    /// message (its attachment), or a note no one wrote.
    #[derive(Clone, Debug)]
    enum ChatPiece {
        Message { uuid: String, text: String },
        Attachment { of: String, text: String },
        Note(String),
    }

    /// A chat as chat-common hands one over: its pieces at their keys, a
    /// row for each message with its author.
    fn keyed_chat(
        uuid: &str,
        name: &str,
        pieces: &BTreeMap<i64, ChatPiece>,
        authors: &BTreeMap<String, String>,
    ) -> RenderedDocument {
        use datalib_etl_render::item::Item;
        use datalib_etl_render::order_key::OrderKey;
        use datalib_etl_render::section::ChatFacts;
        use datalib_schema::sections::ItemForm;
        let message = |uuid: &str, text: &str| {
            Section::item(
                uuid,
                "msg".into(),
                Item::new(ItemForm::Message, vec![blocks::Block::Plain(text.into())]),
            )
            .in_chat(ChatFacts {
                author_named: true,
                ..ChatFacts::default()
            })
        };
        let sections = pieces
            .iter()
            .map(|(key, piece)| {
                match piece {
                    ChatPiece::Message { uuid, text } => message(uuid, text),
                    ChatPiece::Attachment { of, text } => message(of, text),
                    ChatPiece::Note(text) => Section::says(None, blocks::markdown(text)),
                }
                .at(OrderKey::default().number(*key))
            })
            .collect();
        let mut doc = rendered_doc(uuid, sections);
        doc.rows[0].name = Some(name.to_string());
        for (message, author) in authors {
            doc.rows.push(
                DatalibNode::builder()
                    .uuid(message)
                    .provider(Provider::Test)
                    .kind(datalib_schema::kinds::Kind::new("Test"))
                    .source_label("Test")
                    .words("body")
                    .document_uuid(Some(uuid.to_string()))
                    .author(Some(author.clone()))
                    .created_at(Some("2026-01-01T00:00:00+00:00".to_string()))
                    .build()
                    .unwrap(),
            );
        }
        doc
    }

    /// What the index holds of `doc`: its digest and frame, and each node's
    /// uuid and hash.
    async fn held_nodes(root: &Path, doc: &str) -> (String, String, BTreeSet<(String, String)>) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(
                datalib_runtime::plain_sqlite::uri(&layout::grid_index_db(root)),
            ))
            .await
            .unwrap();
        let (digest, frame): (String, String) =
            test_sql!("SELECT digest, frame FROM search_documents WHERE document_uuid = ?")
                .query_as()
                .bind(doc)
                .fetch_one(&pool)
                .await
                .unwrap();
        let nodes: Vec<(String, String)> = test_sql!(
            "SELECT n.uuid, n.hash FROM search_nodes n \
             JOIN search_documents d ON d.doc_id = n.doc_id WHERE d.document_uuid = ?"
        )
        .query_as()
        .bind(doc)
        .fetch_all(&pool)
        .await
        .unwrap();
        pool.close().await;
        (digest, frame, nodes.into_iter().collect())
    }

    /// A chat changed a few pieces at a time, each change keyword-indexed
    /// as the pass finds it, is held as a pass that drew it whole holds
    /// it: the same nodes, the same hashes, the same digest. Messages are
    /// added anywhere, removed, edited and given another author; a second
    /// piece of a message comes and goes, before or after it; the chat is
    /// renamed now and then, which draws it whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_chat_filed_node_by_node_is_held_as_one_drawn_whole() {
        let mut by_node = 0;
        for seed in 1..=6u64 {
            by_node += one_chat_history(seed).await;
        }
        assert!(by_node > 50, "only {by_node} passes went node by node");
    }

    async fn one_chat_history(seed: u64) -> usize {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut below = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n.max(1)
        };
        let mut pieces: BTreeMap<i64, ChatPiece> = BTreeMap::new();
        let mut authors: BTreeMap<String, String> = BTreeMap::new();
        let mut next = 0;
        for i in 0..6 {
            let uuid = format!("m{next}");
            next += 1;
            authors.insert(uuid.clone(), "Picard".into());
            pieces.insert(
                i * 100,
                ChatPiece::Message {
                    uuid,
                    text: format!("message {i}"),
                },
            );
        }
        let mut name = "Ten Forward".to_string();
        let mut by_node = 0;
        let mut history: Vec<String> = Vec::new();
        for step in 0..40 {
            for _ in 0..=below(2) {
                let keys: Vec<i64> = pieces.keys().copied().collect();
                let any = keys[below(keys.len() as u64) as usize];
                let free = loop {
                    let key = below(*keys.last().unwrap() as u64 + 200) as i64;
                    if !pieces.contains_key(&key) {
                        break key;
                    }
                };
                let messages: Vec<String> = authors.keys().cloned().collect();
                let op = below(9);
                history.push(format!("{op} at {any}/{free}"));
                match op {
                    0 | 1 => {
                        let uuid = format!("m{next}");
                        next += 1;
                        authors.insert(uuid.clone(), "Riker".into());
                        let key = if op == 0 {
                            keys.last().unwrap() + 100
                        } else {
                            free
                        };
                        let text = format!("message {uuid} at step {step}");
                        pieces.insert(key, ChatPiece::Message { uuid, text });
                    }
                    2 if pieces.len() > 2 => {
                        if let Some(ChatPiece::Message { uuid, .. }) = pieces.remove(&any) {
                            authors.remove(&uuid);
                            pieces.retain(|_, p| !matches!(p, ChatPiece::Attachment { of, .. } if *of == uuid));
                        }
                    }
                    3 => match pieces.get_mut(&any).unwrap() {
                        ChatPiece::Message { text, .. }
                        | ChatPiece::Attachment { text, .. }
                        | ChatPiece::Note(text) => *text = format!("edited at step {step}"),
                    },
                    4 => {
                        let of = &messages[below(messages.len() as u64) as usize];
                        authors.insert(of.clone(), format!("Data {step}"));
                    }
                    5 => {
                        let of = messages[below(messages.len() as u64) as usize].clone();
                        let text = format!("attached at step {step}");
                        pieces.insert(free, ChatPiece::Attachment { of, text });
                    }
                    6 => {
                        pieces.insert(free, ChatPiece::Note(format!("note at step {step}")));
                    }
                    7 => {
                        if let Some(ChatPiece::Attachment { .. } | ChatPiece::Note(_)) =
                            pieces.get(&any)
                        {
                            pieces.remove(&any);
                        }
                    }
                    _ if below(4) == 0 => name = format!("Ten Forward, step {step}"),
                    _ => {}
                }
            }
            commit(root, &[keyed_chat("chat", &name, &pieces, &authors)], &[]);
            let done = update(root).await;
            by_node += done.by_node;

            let store = IndexedMarkdownStore::open_for_reading(&render_root(root), None)
                .unwrap()
                .unwrap();
            let whole = store
                .index_docs(GROUP, &["chat".to_string()])
                .unwrap()
                .remove(0);
            store.close();
            let want: BTreeSet<(String, String)> = whole
                .nodes()
                .iter()
                .map(|n| (n.uuid.to_string(), n.hash()))
                .collect();
            let (digest, frame, nodes) = held_nodes(root, "chat").await;
            let ctx = format!("seed {seed} step {step}: {}", history.join(", "));
            assert_eq!(nodes, want, "{ctx}");
            assert_eq!(digest, whole.key.digest, "{ctx}");
            assert_eq!(frame, whole.frame(), "{ctx}");
        }
        by_node
    }

    /// The keyword pass takes what the render store holds, by its content
    /// hash: a new document is put, a changed one put again, an unchanged
    /// one left, and a removed one removed.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_keyword_pass_follows_the_render_store() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let tea = rendered_doc("d-tea", thread("Tea, Earl Grey"));
        let hush = rendered_doc("d-hush", thread("Shields up"));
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
            .unwrap();
        let drawn = store.index_docs(GROUP, &["d-tea".to_string()]).unwrap();
        store.close();
        assert_eq!(held["d-tea"], drawn[0].key);
        assert_eq!(held["d-tea"].text_version, INDEX_TEXT_VERSION);

        assert_eq!(update(root).await, Done::default(), "nothing changed");

        let tea2 = rendered_doc("d-tea", thread("Tea, hot"));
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

    /// A pass after the first reads the keys of the documents the render
    /// store's diff since names, not every document's: one changed thread
    /// of many costs one key and one place lookup.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_pass_reads_only_the_documents_that_changed() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let docs: Vec<RenderedDocument> = (0..20)
            .map(|i| rendered_doc(&format!("d{i}"), thread(&format!("Log entry {i}"))))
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
            &[rendered_doc("d7", thread("Log entry 7, amended"))],
            &["d3".to_string()],
        );
        let store = IndexedMarkdownStore::open_for_reading(&render_root(root), None)
            .unwrap()
            .unwrap();
        let since = store
            .index_changes_since(Some((last.commit.as_str(), last.tree.as_deref())))
            .unwrap();
        let named: Vec<String> = since.named.unwrap().into_keys().collect();
        let frames = store.index_frames(Some(&named)).unwrap();
        store.close();
        assert_eq!(named, ["d3", "d7"]);
        assert!(!since.places_moved);
        assert_eq!(frames.keys().collect::<Vec<_>>(), ["d7"], "d3 is gone");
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
                .put_nodes(&[datalib_etl_render::grid_index::RenderedNode::new(
                    datalib_schema::data_nodes::DataNodeRow::new(
                        "bridge",
                        GROUP,
                        datalib_schema::kinds::Kind::new("Folder"),
                    )
                    .named(Some(name.to_string()))
                    .place(),
                    Provider::Test,
                    "Test",
                    "folders",
                    1,
                )
                .into()])
                .unwrap();
            store.commit("test").unwrap();
            store.close();
        };
        let tea = rendered_doc("d-tea", thread("Tea, Earl Grey"));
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

    /// The render store at `render_root` as an older build left it.
    async fn into_an_older_shape(render_root: &Path) {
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
        datalib_etl::doltlite_raw::commit_run(&writer, "an older build's shape")
            .await
            .unwrap();
        writer.close().await;
    }

    /// A render store an older build wrote has neither a document's hash
    /// nor its layout, and its next render rewrites it. Until then the
    /// keyword pass leaves the source as indexed: it neither fails the step
    /// on the missing columns nor reads the store as empty and removes it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_render_store_in_an_older_shape_is_left_until_it_is_rendered_again() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let rr = render_root(root);
        let tea = rendered_doc("d-tea", thread("Tea, Earl Grey"));
        commit(root, &[tea], &[]);
        assert_eq!(update(root).await.put, 1);

        into_an_older_shape(&rr).await;

        assert_eq!(update(root).await, Done::default());
        assert_eq!(indexed(root).await.keys().collect::<Vec<_>>(), ["d-tea"]);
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
            test_sql!("UPDATE search_nodes SET hash = 'older ' || hash"),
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
                root, word, None, None, 1_000,
            )
            .await
            .unwrap()
            .expect("an index");
            out.push(
                hits.into_iter()
                    .map(|(document, hit)| (document, format!("{:?}", hit.place), hit.score))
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
            .map(|i| rendered_doc(&format!("d{i}"), thread(&format!("Log entry {i}"))))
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
        let done = update_keywords(root, GROUP, &stopping, &stop)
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
        into_an_older_shape(&render_root_of(root, OTHER)).await;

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
            Section::says(None, blocks::markdown("Page 2: the replicator manual")),
        ];
        let mut message = tea.rows[0].clone();
        message.uuid = "m1".into();
        message.is_document = false;
        message.author = Some("Will Riker".into());
        message.created_at = Some("2026-03-03T14:05:00-08:00".into());
        tea.rows.push(message);
        commit(root, &[tea], &[]);

        let docs = draw_batch(root, GROUP, vec!["d-tea".into()]).await.unwrap();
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

    /// The driver over a runtime tree of the test's making: the pinned
    /// Node, and the stand-in for Modal's SDK where npm's `modal` would be,
    /// whose Sandboxes run `fake_embed_prompts.mjs` here.
    struct FakeModal {
        _dir: tempfile::TempDir,
        root: PathBuf,
        log: PathBuf,
        node: PathBuf,
        embed_prompts: PathBuf,
    }

    impl FakeModal {
        fn new() -> FakeModal {
            let r = runfiles::Runfiles::create().expect("runfiles");
            let file = |rel: &str| {
                let path = r.rlocation(rel).unwrap_or_else(|| panic!("{rel}"));
                assert!(path.is_file(), "{}", path.display());
                path
            };
            let node = file(&std::env::var("NODE_RLOC").expect("NODE_RLOC"));
            let sdk =
                file("_main/datalib/backend/datalib_step/lib/src/modal/testdata/fake_sdk.mjs");
            let embed_prompts = file(
                "_main/datalib/backend/datalib_step/lib/src/modal/testdata/fake_embed_prompts.mjs",
            );
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("runtime");
            let node_at = root.join(datalib_runtime::node_runtime::NODE_REL);
            std::fs::create_dir_all(node_at.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&node, &node_at).unwrap();
            let entry = root
                .join("modal")
                .join(datalib_runtime::node_runtime::MODAL_SDK_VERSION)
                .join(datalib_runtime::node_runtime::MODAL_SDK_ENTRY_REL);
            std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
            std::fs::copy(&sdk, &entry).unwrap();
            let log = dir.path().join("sandboxes.jsonl");
            FakeModal {
                _dir: dir,
                root,
                log,
                node,
                embed_prompts,
            }
        }

        /// The step's own options, but for the command each Sandbox runs
        /// and slices small enough that a test makes several.
        fn modal(&self, threshold: u64, signed_in: bool, env: &[(&str, &str)]) -> Modal {
            self.modal_with(threshold, signed_in, env, 2)
        }

        fn modal_with(
            &self,
            threshold: u64,
            signed_in: bool,
            env: &[(&str, &str)],
            sandboxes: usize,
        ) -> Modal {
            let mut options = modal::Options::for_this_build();
            options.command = vec![
                self.node.display().to_string(),
                self.embed_prompts.display().to_string(),
            ];
            options.slicing.most_prompts = 2;
            options.sandboxes = sandboxes;
            // Pauses of 1, 2, 4 ms and so on, six of them.
            options.pause_ms = 1;
            options.reach_ms = 40;
            options.offline_ms = 40;
            let root = self.root.clone();
            // The model this build files under, unless the test's `env`
            // names another: a later variable wins.
            let env: Vec<(String, String)> = [(
                "FAKE_EMBED_MODEL",
                datalib_search_index::model_key().as_str(),
            )]
            .iter()
            .chain(env)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .chain([("FAKE_MODAL_LOG".into(), self.log.display().to_string())])
            .collect();
            Modal {
                threshold,
                sign_in: Box::new(move || SignIn {
                    token_in_env: signed_in,
                    config_file: None,
                }),
                driver: Box::new(move || {
                    let mut driver = modal::Driver::in_tree(&root, options)?;
                    driver.env = env;
                    Ok(driver)
                }),
            }
        }

        /// One line per Sandbox the run made.
        fn sandboxes(&self) -> Vec<serde_json::Value> {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        /// What happened to the Sandboxes that waited for a GPU, in order:
        /// `("queued", id)` when asked for, `("ended", id)` when ended.
        fn queue(&self) -> Vec<(String, String)> {
            let path = format!("{}.queue", self.log.display());
            std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .map(|l| {
                    let event: BTreeMap<String, String> = serde_json::from_str(l).unwrap();
                    event.into_iter().next().unwrap()
                })
                .collect()
        }
    }

    /// What a run reported: each metric's newest value by name and labels,
    /// and its progress messages in order.
    #[derive(Default)]
    struct Reported {
        metrics: std::sync::Mutex<BTreeMap<String, i64>>,
        messages: std::sync::Mutex<Vec<String>>,
    }

    impl datalib_etl::progress::ProgressSink for Reported {
        fn set_message(&self, msg: &str) {
            self.messages.lock().unwrap().push(msg.to_string());
        }
        fn metric(&self, name: &str, labels: &[(&str, &str)], value: i64) {
            let labels: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let key = format!("{name}{{{}}}", labels.join(","));
            self.metrics.lock().unwrap().insert(key, value);
        }
    }

    impl Reported {
        fn metric(&self, key: &str) -> Option<i64> {
            self.metrics.lock().unwrap().get(key).copied()
        }
        fn last_message(&self) -> String {
            self.messages
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }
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
            for want in [says, "modal setup", modal::PARAM, "owes 5 chunks"] {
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
                ..modal::Slicing::T4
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
        use tokio::io::AsyncReadExt;
        const SLICES: usize = 20;
        let fake = FakeModal::new();
        let modal = fake.modal_with(0, true, &[], SLICES);
        let driver = (modal.driver)().unwrap();
        let mut child = driver.command().unwrap().spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        // A hash longer than a pipe holds, so every answer's write fills it.
        let long = "h".repeat(128 * 1024);
        for i in 0..SLICES {
            let mut lines = modal::request_line(&format!("{i:02}{long}"), "tea");
            lines.push_str(&modal::slice_end_line(&modal::Slice {
                prompts: 1,
                chunk_bytes: 3,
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
