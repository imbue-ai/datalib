//! `<group>/embed_images`: a vector for each of a source's pictures, in
//! the same space as its text's, for search by meaning. A picture is one
//! of two things the grid index lists for the source:
//!
//! 1. a photo's own picture (`source_photos`): a Lightroom photo's
//!    preview or the JPEG an Apple Photos library drew of it, else its
//!    original drawn turned and cropped as the app shows it, found
//!    through `datalib_photo_pictures`;
//! 2. an image a message or a note carries (`row_images`), read from the
//!    blob store that keeps it, or from the stored email it is a part of.
//!
//! Two things are kept in the inference cache, and they answer two
//! questions. Whether to embed: a vector is kept under the BLAKE3 of the
//! pixels the model was handed (`ModelPicture::hash`), and pixels with a
//! vector are never embedded again, whatever file they come from. Whether
//! to read a file again: each picture's render is filed beside that hash
//! (`datalib_search_index::FiledImage`), and one whose render has not
//! changed is not read.
//!
//! A run that owes enough of them may send them to the person's own Modal
//! account instead (`crate::modal`, `embed_on_modal_from_n_pictures`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use datalib_embedder::{Device, Embedder, ModelPicture, DECODES};
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
pub use datalib_photo_pictures::Unreachable;
use datalib_photo_pictures::{best_first, Drawn, Found, Lookup, Photo};
use datalib_photo_schema::{MediaKind, Original, Pictures};
use datalib_runtime::layout;
use datalib_schema::row_images::PartOf;
use datalib_search_index::{FiledImage, InferenceCache, PictureKey, OWN_PICTURE};
use datalib_sql::sql;
use datalib_step_protocol::problems::{Reason, ScopeKind};
use datalib_step_protocol::{Covered, Problem};
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt};
use sqlx::Row;
use tokio::io::{AsyncBufReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::events::{Emitter, OutputClaim};
use crate::modal::{self, Route, What};
use crate::modal_run::{self, Job, Modal};
use crate::source::StepEnv;

/// Pictures read and embedded between two commits: a run that is stopped
/// loses at most this many.
const BATCH: usize = 8;

/// Pictures decoded at once. A 48-megapixel photo takes about 430 MB
/// while it is decoded, turned and scaled.
const DECODED_AT_ONCE: usize = 4;

/// What an image embed reads: the text model, and its image projector
/// beside it, in this order.
pub const IMAGE_MODELS: [datalib_runtime::models::PinnedModel<'static>; 2] = [
    datalib_runtime::models::EMBED_MODELS[0],
    datalib_runtime::models::IMAGE_PROJECTOR,
];

/// The long edge of the preview read. The model scales every picture to
/// fill 280 tokens of 48-pixel patches, about 800 pixels along each side
/// of a square and 1,000 along a 3:2 photo's long side, so the smallest
/// preview at least this large loses nothing to it.
pub const PREVIEW_LONG_EDGE: i64 = 1024;

/// What a picture's `render` is filed as when there is none to read.
/// Filed with its reason; a later run reads it again once Lightroom or
/// Photos has drawn a picture or the blob store holds the bytes, since the
/// render it finds then is another.
const NO_PICTURE: &str = "none";

/// A blob no longer than this on its long side is not embedded, nor filed:
/// an icon, a custom emoji (Slack's and Discord's are at most 128), a
/// tracking pixel. Its header says its size; one whose header does not is
/// handed the model, which says whether it decodes.
pub const ICON_SIDE: usize = 128;

/// What the step embeds an image with: the embedder, or a test's stand-in.
pub trait EmbedImage: Send + 'static {
    fn embed_picture(&mut self, picture: &ModelPicture) -> Result<Vec<f32>>;
}

impl EmbedImage for Embedder {
    fn embed_picture(&mut self, picture: &ModelPicture) -> Result<Vec<f32>> {
        Ok(Embedder::embed_picture(self, picture)?.0)
    }
}

/// One picture of the source, as the grid index lists it.
#[derive(Debug, Clone)]
struct Listed {
    node_uuid: String,
    /// Which of the node's pictures ([`FiledImage::picture`]).
    picture: String,
    document_uuid: String,
    at: Where,
}

impl Listed {
    fn key(&self) -> PictureKey {
        (self.node_uuid.clone(), self.picture.clone())
    }

    fn photo(&self) -> Option<Photo<'_>> {
        match &self.at {
            Where::Photo(photo) => Some(photo.photo()),
            Where::Blob(_) => None,
        }
    }
}

/// Where a picture's bytes are.
#[derive(Debug, Clone)]
enum Where {
    /// A photo's own pictures: those its source drew, and its original.
    Photo(Box<Photographed>),
    /// A blob store's.
    Blob(Kept),
}

/// What [`Found`] reads of a photo, as its stored `NormalizedPhoto`
/// says.
#[derive(Debug, Clone)]
struct Photographed {
    kind: MediaKind,
    original: Original,
    pictures: Pictures,
}

impl Photographed {
    fn photo(&self) -> Photo<'_> {
        Photo {
            kind: self.kind,
            original: &self.original,
            pictures: &self.pictures,
        }
    }
}

/// A picture a blob store keeps: a row of its own, or a part of a message
/// it keeps (an email's).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Kept {
    /// The step whose store it is: `<group>/<function>`.
    step: String,
    /// The BLAKE3 of its bytes.
    blake3: String,
    part_of: Option<PartOf>,
}

/// What the run found and did.
#[derive(Debug, Default)]
pub struct Done {
    pub pictures: usize,
    /// Read from its file or blob store, each at most once a run.
    pub read: usize,
    /// Read and handed the model.
    pub embedded: usize,
    /// Read, and its vector was already held.
    pub already_held: usize,
    /// Filed as not embedded this run.
    pub not_embedded: usize,
    /// Blobs no larger than an icon ([`ICON_SIDE`]), left unfiled.
    pub too_small: usize,
    /// Pictures the source no longer has, whose filing went.
    pub gone: usize,
    /// Catalogs and libraries not on this computer; their photos' filings
    /// are left as they were.
    pub unreachable: Vec<Unreachable>,
    pub embed_time: Duration,
}

/// `<group>/embed_images`.
pub fn run<'a>(
    data_root: &'a Path,
    env: &'a StepEnv,
    params: serde_json::Value,
    emitter: &'a Emitter,
    stop: &'a StopFlag,
) -> BoxFuture<'a, Result<Vec<OutputClaim>>> {
    Box::pin(run_unboxed(data_root, env, params, emitter, stop))
}

async fn run_unboxed(
    data_root: &Path,
    env: &StepEnv,
    params: serde_json::Value,
    emitter: &Emitter,
    stop: &StopFlag,
) -> Result<Vec<OutputClaim>> {
    let on_modal = modal::threshold(What::Pictures, params)?
        .map(|n| Modal::for_this_process(What::Pictures, n));
    let progress = emitter.progress();
    progress.set_message("embedding pictures");
    let dir = datalib_embedding_models::models_dir()?;
    let library = data_root.to_path_buf();
    let open = move || -> Result<Embedder> {
        let paths = datalib_embedding_models::find(&dir, &IMAGE_MODELS)?;
        let embedder = crate::search_index::open_timed(&library, &paths[0])?;
        with_projector(embedder, &paths[1])
    };
    let done = embed_or_send(data_root, &env.group, open, on_modal, &progress, stop).await?;
    if !stop.requested() {
        report_problems(data_root, &env.group, &done, emitter).await?;
    }
    progress.metric(
        "images_not_embedded",
        &[("source", env.group.as_str())],
        done.not_embedded as i64,
    );
    progress.metric(
        "image_embedding_ms",
        &[],
        done.embed_time.as_millis() as i64,
    );
    tracing::info!(
        pictures = done.pictures,
        embedded = done.embedded,
        already_held = done.already_held,
        not_embedded = done.not_embedded,
        too_small = done.too_small,
        gone = done.gone,
        unreachable = done.unreachable.len(),
        embed_secs = format!("{:.1}", done.embed_time.as_secs_f64()),
        "the source's pictures are embedded"
    );
    Ok(crate::index_steps::claim_reads(env))
}

/// The text model with its image projector, as the step embeds with them.
pub fn open_embedder(model: &Path, projector: &Path, device: Device) -> Result<Embedder> {
    with_projector(Embedder::open(model, device, 0)?, projector)
}

fn with_projector(mut embedder: Embedder, projector: &Path) -> Result<Embedder> {
    embedder.open_images(projector, datalib_runtime::models::IMAGE_TOKENS)?;
    tracing::info!(device = %embedder.device(), "loaded the search model and its image projector");
    Ok(embedder)
}

/// Every picture of `group` the model has not embedded at its current
/// render, embedded here with what `open` loads, which is called only when
/// one needs it.
pub async fn embed_images_with<E: EmbedImage>(
    root: &Path,
    group: &str,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    embed_or_send(root, group, open, None, progress, stop).await
}

/// [`embed_images_with`], on Modal when `on_modal` says the run owes enough.
async fn embed_or_send<E: EmbedImage>(
    root: &Path,
    group: &str,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    on_modal: Option<Modal>,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let listed = listed_of(root, group).await?;
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    let mut blobs = BlobStores::new(root);
    let out = embed_into(
        &cache, &mut blobs, group, listed, open, on_modal, progress, stop,
    )
    .await;
    blobs.close().await;
    cache.close().await;
    out
}

#[allow(clippy::too_many_arguments)]
async fn embed_into<E: EmbedImage>(
    cache: &InferenceCache,
    blobs: &mut BlobStores,
    group: &str,
    listed: Vec<Listed>,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    on_modal: Option<Modal>,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let model = datalib_search_index::image_key();
    let filed = cache.images(&model, group).await?;
    let photos: Vec<Photo<'_>> = listed.iter().filter_map(Listed::photo).collect();
    let mut found = Found::of_many(&photos).await?;
    let unreachable = std::mem::take(&mut found.unreachable);
    let plan = plan(&listed, &filed, &found);
    cache.delete_images(group, &plan.gone).await?;
    cache.file_images(&model, group, &plan.unreadable).await?;
    let mut done = Done {
        pictures: listed.len(),
        not_embedded: plan.unreadable.len(),
        gone: plan.gone.len(),
        unreachable,
        ..Done::default()
    };
    if plan.owed.is_empty() {
        return Ok(done);
    }
    progress.set_length(Some(plan.owed.len() as u64));
    let owed = plan.owed;
    let mut model_once = Model::new(open);
    // No fewer than it owes: icons and pictures held under another node
    // are among them until they are read.
    if let Some(on_modal) =
        on_modal.filter(|m| modal::route(Some(m.threshold), owed.len()) == Route::Modal)
    {
        let mut run = Owing::default();
        let mut batches = owed.chunks(BATCH);
        let threshold = usize::try_from(on_modal.threshold).unwrap_or(usize::MAX);
        progress.set_message("reading pictures");
        while run.held.count < threshold {
            let Some(batch) = batches.next() else { break };
            if stop.requested() {
                return Ok(done);
            }
            let sorted =
                read_sorted(cache, blobs, group, &model, batch, &mut done, progress).await?;
            let new = owe(&mut run.waiting, &mut run.known, sorted);
            run.held.push(as_lines(new).await?).await?;
        }
        if run.held.count < threshold {
            embed_held_here(
                cache,
                group,
                &model,
                run,
                &mut model_once,
                &mut done,
                progress,
            )
            .await?;
        } else {
            let rest = batches;
            send_to_modal(
                cache, blobs, group, &model, run, rest, on_modal, &mut done, progress, stop,
            )
            .await?;
        }
        return Ok(done);
    }
    for batch in owed.chunks(BATCH) {
        if stop.requested() {
            break;
        }
        let sorted = read_sorted(cache, blobs, group, &model, batch, &mut done, progress).await?;
        let mut made: HashMap<String, Vec<f32>> = HashMap::new();
        for pixels in sorted.to_embed {
            let started = Instant::now();
            let vector = model_once.embed(pixels.picture).await?;
            done.embed_time += started.elapsed();
            made.insert(pixels.hash, vector);
        }
        let tally = keep_made(cache, group, &model, &sorted.awaiting, made).await?;
        done.add(&tally);
        progress.inc(sorted.awaiting.len() as u64);
    }
    Ok(done)
}

/// `batch` read, each picture once, and sorted by what it needs; what needs
/// nothing more is filed, counted and its progress told.
#[allow(clippy::too_many_arguments)]
async fn read_sorted<'a>(
    cache: &InferenceCache,
    blobs: &mut BlobStores,
    group: &str,
    model: &str,
    batch: &'a [(&'a Listed, Picture)],
    done: &mut Done,
    progress: &Progress,
) -> Result<Sorted<'a>> {
    let read = read_batch(blobs, batch).await?;
    done.read += read.len();
    let hashes: Vec<String> = read.iter().filter_map(|(_, r)| r.hash()).collect();
    let missing: HashSet<String> = cache.missing(model, &hashes).await?.into_iter().collect();
    let sorted = sort_batch(read, &missing);
    cache.file_images(model, group, &sorted.filed).await?;
    done.add(&sorted.tally);
    progress.inc((batch.len() - sorted.awaiting.len()) as u64);
    Ok(sorted)
}

/// The pictures a run owes the model, as it reads them.
#[derive(Default)]
struct Owing<'a> {
    held: Held,
    /// Every listed picture waiting for the vector of its hash.
    waiting: HashMap<String, Vec<(&'a Listed, String)>>,
    /// Every hash held or sent this run.
    known: HashSet<String>,
}

/// Pictures read but not yet sent or embedded, each as the line a Sandbox
/// is sent ([`crate::embed_pictures::request_line`]), in a file deleted
/// when it closes: a photo's line is about a megabyte, and a threshold may
/// be thousands.
#[derive(Default)]
struct Held {
    file: Option<tokio::fs::File>,
    count: usize,
}

impl Held {
    async fn push(&mut self, lines: Vec<String>) -> Result<()> {
        if self.file.is_none() {
            let file = tempfile::tempfile().context("make a file to hold pictures in")?;
            self.file = Some(tokio::fs::File::from_std(file));
        }
        let file = self.file.as_mut().context("the held pictures' file")?;
        for line in &lines {
            file.write_all(line.as_bytes())
                .await
                .context("hold a picture")?;
        }
        self.count += lines.len();
        Ok(())
    }

    /// Each line held, in the order it was held.
    async fn lines(
        self,
    ) -> Result<Option<tokio::io::Lines<tokio::io::BufReader<tokio::fs::File>>>> {
        let Some(mut file) = self.file else {
            return Ok(None);
        };
        file.flush().await.context("hold a picture")?;
        file.seek(std::io::SeekFrom::Start(0))
            .await
            .context("read the held pictures")?;
        Ok(Some(tokio::io::BufReader::new(file).lines()))
    }
}

/// Takes in what `sorted` owes: each listed picture waits for its hash,
/// and each hash not seen before this run is returned, to be held or sent.
/// A picture whose hash was sent and has come back is left unfiled, for
/// the next run to find held.
fn owe<'a>(
    waiting: &mut HashMap<String, Vec<(&'a Listed, String)>>,
    known: &mut HashSet<String>,
    sorted: Sorted<'a>,
) -> Vec<Pixels> {
    for (item, render, hash) in sorted.awaiting {
        if known.contains(&hash) && !waiting.contains_key(&hash) {
            continue;
        }
        waiting.entry(hash).or_default().push((item, render));
    }
    sorted
        .to_embed
        .into_iter()
        .filter(|p| known.insert(p.hash.clone()))
        .collect()
}

/// Each picture as the line a Sandbox is sent.
async fn as_lines(pictures: Vec<Pixels>) -> Result<Vec<String>> {
    several_at_once(pictures, |p| {
        crate::embed_pictures::request_line(&p.hash, &p.picture)
    })
    .await?
    .into_iter()
    .collect()
}

/// Fewer than the threshold were owed after all: each held picture is
/// embedded here, from the pixels it was held as.
async fn embed_held_here<E: EmbedImage, F: FnOnce() -> Result<E> + Send + 'static>(
    cache: &InferenceCache,
    group: &str,
    model: &str,
    run: Owing<'_>,
    model_once: &mut Model<E, F>,
    done: &mut Done,
    progress: &Progress,
) -> Result<()> {
    let mut made: HashMap<String, Vec<f32>> = HashMap::new();
    let mut held = run.held.lines().await?;
    while let Some(line) = next_held(&mut held).await? {
        let (hash, picture) = crate::embed_pictures::read_line(&line)?;
        let started = Instant::now();
        made.insert(hash, model_once.embed(picture).await?);
        done.embed_time += started.elapsed();
    }
    let awaiting = waiting_items(run.waiting);
    let tally = keep_made(cache, group, model, &awaiting, made).await?;
    done.add(&tally);
    progress.inc(awaiting.len() as u64);
    Ok(())
}

async fn next_held(
    held: &mut Option<tokio::io::Lines<tokio::io::BufReader<tokio::fs::File>>>,
) -> Result<Option<String>> {
    match held {
        Some(lines) => lines.next_line().await.context("read the held pictures"),
        None => Ok(None),
    }
}

fn waiting_items<'a>(
    waiting: impl IntoIterator<Item = (String, Vec<(&'a Listed, String)>)>,
) -> Vec<(&'a Listed, String, String)> {
    waiting
        .into_iter()
        .flat_map(|(hash, items)| {
            items
                .into_iter()
                .map(move |(item, render)| (item, render, hash.clone()))
        })
        .collect()
}

/// `run`'s held pictures, then every one `rest` owes as it is read, sent to
/// Modal (`crate::modal_run`); vectors into the cache and filings beside
/// them as each slice returns.
#[allow(clippy::too_many_arguments)]
async fn send_to_modal<'a>(
    cache: &InferenceCache,
    blobs: &mut BlobStores,
    group: &str,
    model: &str,
    run: Owing<'a>,
    rest: std::slice::Chunks<'a, (&'a Listed, Picture)>,
    on_modal: Modal,
    done: &mut Done,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<()> {
    let work = modal::EXPECTED_PICTURE_WORK;
    let Owing {
        held,
        waiting,
        mut known,
    } = run;
    // At most: icons and pictures already held are among the rest until
    // they are read.
    let owed = held.count + rest.clone().map(<[_]>::len).sum::<usize>();
    let job = Job {
        what: What::Pictures,
        group,
        owed,
        expected: work.saturating_mul(u32::try_from(owed).unwrap_or(u32::MAX)),
        model: model.to_string(),
        on_modal,
        progress,
        stop,
    };
    progress.set_message("embedding pictures on Modal");
    let waiting = std::sync::Mutex::new(waiting);
    let waiting = &waiting;
    let feed = |mut feeder: modal_run::Feeder| async move {
        let mut held = held.lines().await?;
        while let Some(mut line) = next_held(&mut held).await? {
            line.push('\n');
            let bytes = line.len();
            feeder.send(line, bytes, work).await?;
        }
        let mut read = Done::default();
        for batch in rest {
            if stop.requested() {
                break;
            }
            let sorted =
                read_sorted(cache, blobs, group, model, batch, &mut read, progress).await?;
            let new = owe(
                &mut waiting.lock().expect("the waiting map"),
                &mut known,
                sorted,
            );
            for line in as_lines(new).await? {
                let bytes = line.len();
                feeder.send(line, bytes, work).await?;
            }
        }
        Ok((feeder, read))
    };
    let keep = |answers: Vec<modal_run::Answer>| async move {
        let items = {
            let mut waiting = waiting.lock().expect("the waiting map");
            waiting_items(
                answers
                    .iter()
                    .filter_map(|a| Some((a.hash.clone(), waiting.remove(&a.hash)?)))
                    .collect::<Vec<_>>(),
            )
        };
        let made = answers.into_iter().map(|a| (a.hash, a.vector)).collect();
        let tally = keep_made(cache, group, model, &items, made).await?;
        progress.inc(items.len() as u64);
        Ok(tally)
    };
    let ran = modal_run::run(job, feed, keep).await?;
    for tally in &ran.kept {
        done.add(tally);
    }
    if let Some(read) = &ran.fed {
        done.read += read.read;
        done.embedded += read.embedded;
        done.already_held += read.already_held;
        done.not_embedded += read.not_embedded;
        done.too_small += read.too_small;
    }
    done.embed_time += ran.took;
    Ok(())
}

/// Puts the vectors `made`, then files `awaiting` by them, in that order
/// ([`InferenceCache::file_images`]).
async fn keep_made(
    cache: &InferenceCache,
    group: &str,
    model: &str,
    awaiting: &[(&Listed, String, String)],
    made: HashMap<String, Vec<f32>>,
) -> Result<Tally> {
    let (filings, tally) = settle(awaiting, &made);
    let vectors: Vec<(String, Vec<f32>)> = made.into_iter().collect();
    cache.put(model, &vectors).await?;
    cache.file_images(model, group, &filings).await?;
    Ok(tally)
}

/// The model, opened on the first picture it is handed.
struct Model<E, F> {
    open: Option<F>,
    embedder: Option<E>,
}

impl<E: EmbedImage, F: FnOnce() -> Result<E> + Send + 'static> Model<E, F> {
    fn new(open: F) -> Self {
        Model {
            open: Some(open),
            embedder: None,
        }
    }

    async fn embed(&mut self, picture: ModelPicture) -> Result<Vec<f32>> {
        if self.embedder.is_none() {
            let open = self.open.take().context("the embedder was opened once")?;
            self.embedder = Some(
                tokio::task::spawn_blocking(open)
                    .await
                    .context("opening the embedder panicked")??,
            );
        }
        let mut e = self.embedder.take().context("the embedder is gone")?;
        let (e, vector) = tokio::task::spawn_blocking(move || {
            let vector = e.embed_picture(&picture);
            (e, vector)
        })
        .await
        .context("embedding a picture panicked")?;
        self.embedder = Some(e);
        vector
    }
}

/// What a run owes, from the pictures the grid index lists, what the
/// cache has filed for them and what is on disk of each photo's.
struct Plan<'a> {
    /// Filed pictures the source no longer lists.
    gone: Vec<PictureKey>,
    /// Listed pictures with nothing to read, filed with why.
    unreadable: Vec<FiledImage>,
    /// Listed pictures to read: each one whose filed render is not its
    /// render now.
    owed: Vec<(&'a Listed, Picture)>,
}

fn plan<'a>(
    listed: &'a [Listed],
    filed: &HashMap<PictureKey, FiledImage>,
    found: &Found,
) -> Plan<'a> {
    let keys: HashSet<PictureKey> = listed.iter().map(Listed::key).collect();
    let mut gone: Vec<PictureKey> = filed
        .keys()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    gone.sort();
    let mut unreadable = Vec::new();
    let mut owed = Vec::new();
    for item in listed {
        let Some(picture) = picture_of(item, found) else {
            continue;
        };
        let words = picture.words();
        if filed
            .get(&item.key())
            .is_some_and(|f| f.render == filed_as(&words, &f.embedded))
        {
            continue;
        }
        match picture {
            Picture::Missing(why) => unreadable.push(filing(item, words, Err(why))),
            readable => owed.push((item, readable)),
        }
    }
    Plan {
        gone,
        unreadable,
        owed,
    }
}

/// What a batch counted.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    embedded: usize,
    already_held: usize,
    not_embedded: usize,
    too_small: usize,
}

impl Done {
    fn add(&mut self, t: &Tally) {
        self.embedded += t.embedded;
        self.already_held += t.already_held;
        self.not_embedded += t.not_embedded;
        self.too_small += t.too_small;
    }
}

/// A batch's pictures once read, by what each needs next.
#[derive(Debug, Default)]
struct Sorted<'a> {
    /// Filed as they stand: nothing to hand the model, or a vector the
    /// cache already holds.
    filed: Vec<FiledImage>,
    /// Each picture the cache holds no vector for, once.
    to_embed: Vec<Pixels>,
    /// The pictures filed by what the model makes of their hash: the
    /// listed picture, its render, the hash.
    awaiting: Vec<(&'a Listed, String, String)>,
    tally: Tally,
}

/// `read`'s pictures by what each needs, `missing` being the hashes the
/// cache holds no vector for.
fn sort_batch<'a>(read: Vec<(&'a Listed, Read)>, missing: &HashSet<String>) -> Sorted<'a> {
    let mut out = Sorted::default();
    let mut handed: HashSet<String> = HashSet::new();
    for (item, read) in read {
        match read {
            Read::TooSmall => out.tally.too_small += 1,
            Read::Unread { why, render } => {
                out.tally.not_embedded += 1;
                out.filed.push(filing(item, render, Err(why)));
            }
            Read::Pixels(pixels) if !missing.contains(&pixels.hash) => {
                out.tally.already_held += 1;
                out.filed.push(filing(item, pixels.render, Ok(pixels.hash)));
            }
            Read::Pixels(pixels) => {
                out.awaiting
                    .push((item, pixels.render.clone(), pixels.hash.clone()));
                if handed.insert(pixels.hash.clone()) {
                    out.to_embed.push(pixels);
                }
            }
        }
    }
    out
}

/// The filings of `awaiting` whose hash has a vector in `made`: the first
/// picture under a hash counts as embedded, the rest as already held. A hash the model was not handed is left unfiled, so
/// the next run reads it again.
fn settle(
    awaiting: &[(&Listed, String, String)],
    made: &HashMap<String, Vec<f32>>,
) -> (Vec<FiledImage>, Tally) {
    let mut tally = Tally::default();
    let mut filings = Vec::with_capacity(awaiting.len());
    let mut counted: HashSet<&str> = HashSet::new();
    for (item, render, hash) in awaiting {
        if !made.contains_key(hash) {
            continue;
        }
        if counted.insert(hash) {
            tally.embedded += 1;
        } else {
            tally.already_held += 1;
        }
        filings.push(filing(item, render.clone(), Ok(hash.clone())));
    }
    (filings, tally)
}

/// The `render` a picture of `words` is filed under.
fn filed_as(words: &str, embedded: &Result<String, String>) -> String {
    match embedded {
        Err(_) if words != NO_PICTURE => undecoded(words),
        _ => words.to_string(),
    }
}

/// What a picture of `words` that did not decode is filed under: the
/// formats this build decodes too, so a build that decodes more reads it
/// again.
fn undecoded(words: &str) -> String {
    format!("{words} decoders:{DECODES}")
}

fn filing(item: &Listed, render: String, embedded: Result<String, String>) -> FiledImage {
    FiledImage {
        node_uuid: item.node_uuid.clone(),
        picture: item.picture.clone(),
        document_uuid: item.document_uuid.clone(),
        render,
        embedded,
    }
}

/// A picture read and decoded, as it is handed the model.
#[derive(Debug, PartialEq, Eq)]
struct Pixels {
    /// What its filing's `render` is.
    render: String,
    picture: ModelPicture,
    /// The picture's, which its vector is kept under.
    hash: String,
}

/// What reading a picture found.
#[derive(Debug, PartialEq, Eq)]
enum Read {
    Pixels(Pixels),
    /// Nothing to hand the model, and why; filed under `render`.
    Unread {
        why: String,
        render: String,
    },
    /// A blob no larger than an icon ([`ICON_SIDE`]).
    TooSmall,
}

impl Read {
    fn hash(&self) -> Option<String> {
        match self {
            Read::Pixels(p) => Some(p.hash.clone()),
            Read::Unread { .. } | Read::TooSmall => None,
        }
    }
}

/// What was found where a picture should be, before any of it is decoded.
#[derive(Debug, PartialEq, Eq)]
enum OnHand {
    File {
        render: String,
        bytes: Vec<u8>,
        /// The EXIF turn its app says to give it, instead of its own.
        turn: Option<u16>,
    },
    Not(Read),
}

/// The pixels the model is handed of what was found, or why there are none.
fn decoded(found: OnHand) -> Read {
    let (render, bytes, turn) = match found {
        OnHand::File {
            render,
            bytes,
            turn,
        } => (render, bytes, turn),
        OnHand::Not(read) => return read,
    };
    let turn = turn.unwrap_or_else(|| exif_orientation(&bytes));
    match ModelPicture::of(&bytes, turn, datalib_runtime::models::IMAGE_TOKENS) {
        Ok(picture) => Read::Pixels(Pixels {
            render,
            hash: picture.hash(),
            picture,
        }),
        Err(why) => Read::Unread {
            render: undecoded(&render),
            why,
        },
    }
}

/// Each of `batch` read and decoded, in order, [`DECODED_AT_ONCE`] at a
/// time. A blob store is read here, one picture after another on its one
/// connection; a picture its app drew, or an original drawn here, is read
/// and decoded in one job, since drawing an original is most of the work.
async fn read_batch<T: Copy>(
    blobs: &mut BlobStores,
    batch: &[(T, impl std::borrow::Borrow<Picture>)],
) -> Result<Vec<(T, Read)>> {
    let mut jobs: Vec<BoxFuture<'_, Result<Read>>> = Vec::with_capacity(batch.len());
    for (_, picture) in batch {
        let picture: &Picture = picture.borrow();
        jobs.push(match picture {
            Picture::Blob(kept) => {
                let found = blob_found(picture.words(), kept, blobs.bytes(kept).await?);
                Box::pin(decoded_off_thread(found))
            }
            Picture::Drawn(drawn) => Box::pin(async move {
                let bytes = drawn.bytes(PREVIEW_LONG_EDGE).await;
                decoded_off_thread(drawn_found(picture.words(), drawn, bytes)).await
            }),
            Picture::Missing(why) => Box::pin(decoded_off_thread(OnHand::Not(Read::Unread {
                why: why.clone(),
                render: NO_PICTURE.into(),
            }))),
        });
    }
    let read: Vec<Read> = futures::stream::iter(jobs)
        .buffered(DECODED_AT_ONCE)
        .try_collect()
        .await?;
    Ok(batch.iter().map(|(of, _)| *of).zip(read).collect())
}

async fn decoded_off_thread(found: OnHand) -> Result<Read> {
    tokio::task::spawn_blocking(move || decoded(found))
        .await
        .context("reading a picture panicked")
}

/// `f` of each of `items`, in order, [`DECODED_AT_ONCE`] at a time, off the
/// async threads.
async fn several_at_once<T: Send + 'static, R: Send + 'static>(
    items: Vec<T>,
    f: impl Fn(T) -> R + Copy + Send + 'static,
) -> Result<Vec<R>> {
    futures::stream::iter(items)
        .map(|item| tokio::task::spawn_blocking(move || f(item)))
        .buffered(DECODED_AT_ONCE)
        .try_collect()
        .await
        .context("reading a picture panicked")
}

/// The blob stores a run reads, each opened once.
struct BlobStores {
    root: PathBuf,
    open: HashMap<String, sqlx::SqlitePool>,
}

impl BlobStores {
    fn new(root: &Path) -> BlobStores {
        BlobStores {
            root: root.to_path_buf(),
            open: HashMap::new(),
        }
    }

    /// The bytes `kept` names, or what the store holds instead.
    async fn bytes(&mut self, kept: &Kept) -> Result<InStore> {
        let step = kept.step.as_str();
        if !self.open.contains_key(step) {
            let path = self.root.join(step).join(datalib_blob_store::BLOBS_DB);
            if !path.exists() {
                return Ok(InStore::Nothing);
            }
            let pool = datalib_blob_store::open_reader(&path).await?;
            self.open.insert(step.to_string(), pool);
        }
        let pool = &self.open[step];
        Ok(match &kept.part_of {
            None => match datalib_blob_store::get(pool, &kept.blake3).await? {
                Some(stored) => InStore::Bytes(stored.bytes),
                None => InStore::Nothing,
            },
            Some(p) => match datalib_blob_store::get_ref(pool, &p.edge, &p.message).await? {
                None => InStore::Nothing,
                Some(message) => match datalib_blob_store::part_of(&message, &kept.blake3) {
                    Ok(part) => InStore::Bytes(part.bytes),
                    Err(no_part) => InStore::NoPart(no_part),
                },
            },
        })
    }

    async fn close(self) {
        for pool in self.open.into_values() {
            pool.close().await;
        }
    }
}

/// The EXIF turn a picture's bytes carry, 1 (as stored) when they carry
/// none: a phone's photo is often stored sideways with the tag that turns
/// it.
fn exif_orientation(bytes: &[u8]) -> u16 {
    exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .ok()
        .and_then(|e| {
            e.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?
                .value
                .get_uint(0)
        })
        .and_then(|o| u16::try_from(o).ok())
        .filter(|o| (1..=8).contains(o))
        .unwrap_or(1)
}

/// What a blob store holds where a picture should be.
#[derive(Debug)]
enum InStore {
    Bytes(Vec<u8>),
    /// No store, no row under the picture's hash, or no message under
    /// its key.
    Nothing,
    /// The message is there, and gave no part with the picture's hash.
    NoPart(datalib_blob_store::NoPart),
}

/// What a picture is now.
#[derive(Debug)]
enum Picture {
    /// One its photo's app drew.
    Drawn(Drawn),
    /// A blob store's.
    Blob(Kept),
    /// There is none to read, and why.
    Missing(String),
}

impl Picture {
    /// What is filed as its `render`: the same words for the same bytes,
    /// handed the model the same way.
    fn words(&self) -> String {
        match self {
            Picture::Drawn(drawn) => drawn.words(),
            Picture::Blob(kept) => format!("blob:{}", kept.blake3),
            Picture::Missing(_) => NO_PICTURE.to_string(),
        }
    }
}

/// A picture its photo's app drew, turned as the app says, else as its
/// EXIF says. One not on disk is filed under its words, so it is not
/// looked for again until the app draws another; one that cannot be read
/// is filed as [`NO_PICTURE`], so the next run reads it again.
fn drawn_found(words: String, drawn: &Drawn, bytes: Result<Option<Vec<u8>>>) -> OnHand {
    let (why, render) = match bytes {
        Ok(Some(bytes)) => {
            return OnHand::File {
                render: words,
                bytes,
                turn: drawn.orientation().ok().flatten(),
            }
        }
        Ok(None) => (format!("{drawn}, is not on disk"), words),
        Err(e) => (format!("{e:#}"), NO_PICTURE.into()),
    };
    OnHand::Not(Read::Unread { why, render })
}

/// A blob's bytes, or why there are none. A blob its store does not give
/// is filed as [`NO_PICTURE`], so the next run looks for it again.
fn blob_found(render: String, kept: &Kept, found: InStore) -> OnHand {
    let Kept {
        step,
        blake3,
        part_of,
    } = kept;
    let no_part = match found {
        InStore::Bytes(bytes) if is_icon(&bytes) => return OnHand::Not(Read::TooSmall),
        InStore::Bytes(bytes) => {
            return OnHand::File {
                render,
                bytes,
                turn: None,
            }
        }
        InStore::Nothing => None,
        InStore::NoPart(no_part) => Some(no_part),
    };
    OnHand::Not(Read::Unread {
        why: unread_blob(step, blake3, part_of.as_ref(), no_part.as_ref()),
        render: NO_PICTURE.into(),
    })
}

/// Why a blob's bytes were not read: its store holds nothing where they
/// should be, or (`no_part`) holds a message that gave no such part.
fn unread_blob(
    step: &str,
    blake3: &str,
    part_of: Option<&PartOf>,
    no_part: Option<&datalib_blob_store::NoPart>,
) -> String {
    use datalib_blob_store::NoPart;
    let Some(PartOf { edge, message }) = part_of else {
        return format!("{step}'s blob store holds no bytes under {blake3}");
    };
    match no_part {
        None => format!("{step}'s blob store holds no message {edge}/{message}"),
        Some(NoPart::NoSuchPart) => {
            format!("{step}'s message {edge}/{message} has no part {blake3}")
        }
        Some(NoPart::NotAMessage {
            content_type: Some(content_type),
        }) => format!(
            "{step}'s blob store holds {edge}/{message} as {content_type}, \
             not message/rfc822, so no part of it is read"
        ),
        Some(NoPart::NotAMessage { content_type: None }) => format!(
            "{step}'s blob store holds {edge}/{message} with no type, \
             and it does not read as a message"
        ),
    }
}

fn is_icon(bytes: &[u8]) -> bool {
    imagesize::blob_size(bytes).is_ok_and(|s| s.width.max(s.height) <= ICON_SIDE)
}

/// A listed picture as it is now, or `None` when its catalog's previews
/// or its library are not on this computer, so nothing can be said of it
/// this run.
fn picture_of(item: &Listed, found: &Found) -> Option<Picture> {
    let photo = match &item.at {
        Where::Photo(photo) => photo.photo(),
        Where::Blob(kept) => return Some(Picture::Blob(kept.clone())),
    };
    Some(match found.lookup(photo) {
        Lookup::Unreachable => return None,
        Lookup::Missing(why) => Picture::Missing(why),
        Lookup::Drawn(drawn) => {
            let Some(best) = best_first(&drawn, PREVIEW_LONG_EDGE).into_iter().next() else {
                return Some(Picture::Missing("its app lists no picture of it".into()));
            };
            match best.orientation() {
                Err(why) => Picture::Missing(why),
                Ok(_) => Picture::Drawn(best.clone()),
            }
        }
    })
}

/// The pictures the grid index lists for `group`: its photos, then the
/// images its rows carry.
async fn listed_of(root: &Path, group: &str) -> Result<Vec<Listed>> {
    let Some(pool) =
        datalib_etl_render::grid_index::open_for_reading(&layout::grid_index_db(root)).await?
    else {
        return Ok(Vec::new());
    };
    let listed = async {
        let mut out = photos_of(&pool, group).await?;
        out.extend(carried_by_rows(&pool, group).await?);
        anyhow::Ok(out)
    }
    .await;
    pool.close().await;
    listed
}

async fn photos_of(pool: &sqlx::SqlitePool, group: &str) -> Result<Vec<Listed>> {
    let rows = sql!(
        "step.embed_images.list_photos_of_source",
        "SELECT photo_uuid, document_uuid, photo_json ->> '$.kind' AS kind, \
                photo_json ->> '$.original' AS original, \
                photo_json ->> '$.pictures' AS pictures \
           FROM source_photos WHERE source_id = ? ORDER BY photo_uuid"
    )
    .query()
    .bind(group)
    .fetch_all(pool)
    .await
    .context("list the source's photos")?;
    rows.into_iter()
        .map(|r| {
            let node_uuid: String = r.get("photo_uuid");
            let stored = |field: &str| -> Result<String> {
                r.try_get::<Option<String>, _>(field)?
                    .with_context(|| format!("photo {node_uuid} stores no {field}"))
            };
            let kind = stored("kind")?;
            let photo = Photographed {
                kind: MediaKind::parse(&kind)
                    .with_context(|| format!("photo {node_uuid} is a {kind:?}"))?,
                original: serde_json::from_str(&stored("original")?)
                    .with_context(|| format!("the stored original of photo {node_uuid}"))?,
                pictures: serde_json::from_str(&stored("pictures")?)
                    .with_context(|| format!("the stored pictures of photo {node_uuid}"))?,
            };
            Ok(Listed {
                at: Where::Photo(Box::new(photo)),
                picture: OWN_PICTURE.to_string(),
                document_uuid: r.get("document_uuid"),
                node_uuid,
            })
        })
        .collect()
}

async fn carried_by_rows(pool: &sqlx::SqlitePool, group: &str) -> Result<Vec<Listed>> {
    let rows = sql!(
        "step.embed_images.list_row_images_of_source",
        "SELECT row_uuid, blake3, document_uuid, blob_step, message_edge, message_ref \
           FROM row_images INDEXED BY row_images_by_source WHERE source_id = ? \
          ORDER BY blake3, row_uuid"
    )
    .query()
    .bind(group)
    .fetch_all(pool)
    .await
    .context("list the images the source's rows carry")?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let blake3: String = r.get("blake3");
            Listed {
                node_uuid: r.get("row_uuid"),
                picture: blake3.clone(),
                document_uuid: r.get("document_uuid"),
                at: Where::Blob(Kept {
                    step: r.get("blob_step"),
                    part_of: match (r.get("message_edge"), r.get("message_ref")) {
                        (Some(edge), Some(message)) => Some(PartOf { edge, message }),
                        _ => None,
                    },
                    blake3,
                }),
            }
        })
        .collect())
}

/// Every picture of `group` filed as not embedded, as a problem on its
/// document, and each catalog or library not here as one on the run. Each run says them all again, so a problem that went
/// clears.
async fn report_problems(root: &Path, group: &str, done: &Done, emitter: &Emitter) -> Result<()> {
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    let filed = cache
        .images(&datalib_search_index::image_key(), group)
        .await;
    cache.close().await;
    for problem in problems(&filed?, &done.unreachable) {
        emitter.problem(&problem);
    }
    emitter.covered(&Covered::All);
    Ok(())
}

/// A picture a row carries is a problem at that row, named by its hash:
/// a document's two pictures are two problems, and the banner's line
/// jumps to the message.
fn problems(filed: &HashMap<PictureKey, FiledImage>, unreachable: &[Unreachable]) -> Vec<Problem> {
    let mut out: Vec<Problem> = Vec::new();
    let mut not_embedded: Vec<&FiledImage> =
        filed.values().filter(|f| f.embedded.is_err()).collect();
    not_embedded.sort_by_key(|f| f.key());
    for image in not_embedded {
        let Err(why) = &image.embedded else {
            continue;
        };
        let reason = if image.render == NO_PICTURE {
            Reason::NoPicture
        } else {
            Reason::NotDecoded
        };
        let mut p = Problem::new(ScopeKind::Markdown, image.document_uuid.clone(), reason);
        p.sample = why.clone();
        if image.picture != OWN_PICTURE {
            p.item_uuid = Some(image.node_uuid.clone());
            p.field = Some(image.picture.clone());
        }
        out.push(p);
    }
    for gone in unreachable {
        let (scope, sample) = match gone {
            Unreachable::Catalog(catalog) => (
                format!("listing:previews of {catalog}"),
                format!("no Lightroom previews beside {catalog}"),
            ),
            Unreachable::Library(library) => (
                format!("listing:pictures of {library}"),
                format!("no Photos library at {library}"),
            ),
        };
        let mut p = Problem::new(ScopeKind::Entity, scope, Reason::NoPicture);
        p.sample = format!("{sample}; its photos keep what was embedded before");
        out.push(p);
    }
    out
}

#[cfg(test)]
#[path = "embed_images_tests.rs"]
mod tests;
