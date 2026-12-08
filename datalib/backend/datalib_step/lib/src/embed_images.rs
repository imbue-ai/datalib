//! `<group>/embed_images`: a vector for each of a source's pictures, in
//! the same space as its text's, for search by meaning. A picture is one
//! of two things the grid index lists for the source:
//!
//! 1. a photo's own picture (`source_photos`): a Lightroom photo's
//!    preview, read through `datalib_lightroom_previews`, or the JPEG an
//!    Apple Photos library drew of it (`datalib_apple_photos_derivatives`);
//! 2. an image a message or a note carries (`row_images`), read from the
//!    blob store that keeps it, or from the stored email it is a part of.
//!
//! Each one's render, size and turn are filed in the inference cache with
//! the hash of what was handed the model
//! (`datalib_search_index::FiledImage`), so a picture whose render has not
//! changed is not read again, and one already embedded under another node
//! is not embedded again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result};
use datalib_apple_photos_derivatives::drawn;
use datalib_embedder::{Device, Embedder, Image, DECODES};
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_lightroom_previews::{Previews, Render};
use datalib_photo_schema::Pictures;
use datalib_runtime::layout;
use datalib_schema::row_images::PartOf;
use datalib_search_index::{FiledImage, InferenceCache, PictureKey, OWN_PICTURE};
use datalib_sql::sql;
use datalib_step_protocol::problems::{Outcome, Reason, ScopeKind, Stage};
use datalib_step_protocol::{Covered, Problem};
use futures::future::BoxFuture;
use sqlx::Row;

use crate::events::{Emitter, OutputClaim};
use crate::source::StepEnv;

/// Pictures read and embedded between two commits: a run that is stopped
/// loses at most this many.
const BATCH: usize = 8;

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
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image>;
}

impl EmbedImage for Embedder {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        Embedder::embed_image(self, bytes, orientation)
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
}

/// Where a picture's bytes are.
#[derive(Debug, Clone)]
enum Where {
    /// A photo's own pictures, which its source drew.
    Photo(Pictures),
    /// A blob store's.
    Blob(Kept),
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
    models_dir: Option<PathBuf>,
    emitter: &'a Emitter,
    stop: &'a StopFlag,
) -> BoxFuture<'a, Result<Vec<OutputClaim>>> {
    Box::pin(run_unboxed(data_root, env, models_dir, emitter, stop))
}

async fn run_unboxed(
    data_root: &Path,
    env: &StepEnv,
    models_dir: Option<PathBuf>,
    emitter: &Emitter,
    stop: &StopFlag,
) -> Result<Vec<OutputClaim>> {
    let progress = emitter.progress();
    progress.set_message("embedding pictures");
    let dir = models_dir.unwrap_or_else(|| datalib_embedding_models::models_dir_for(data_root));
    let open = move || -> Result<Embedder> {
        let model = crate::index_steps::ensure_in(&dir, datalib_runtime::models::EMBED_MODELS)?;
        let projector = crate::index_steps::ensure_in(
            &dir,
            std::slice::from_ref(&datalib_runtime::models::IMAGE_PROJECTOR),
        )?;
        open_embedder(&model[0], &projector[0])
    };
    let done = embed_images_with(data_root, &env.group, open, &progress, stop).await?;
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
pub fn open_embedder(model: &Path, projector: &Path) -> Result<Embedder> {
    let mut embedder = Embedder::open(model, Device::Best, 0)?;
    embedder.open_images(projector, datalib_runtime::models::IMAGE_TOKENS)?;
    tracing::info!(device = %embedder.device(), "loaded the search model and its image projector");
    Ok(embedder)
}

/// Every picture of `group` the model has not embedded at its current
/// render, embedded with what `open` loads, which is called only when one
/// needs it.
pub async fn embed_images_with<E: EmbedImage>(
    root: &Path,
    group: &str,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let listed = listed_of(root, group).await?;
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    let mut blobs = BlobStores::new(root);
    let out = embed_into(&cache, &mut blobs, group, listed, open, progress, stop).await;
    blobs.close().await;
    cache.close().await;
    out
}

async fn embed_into<E: EmbedImage>(
    cache: &InferenceCache,
    blobs: &mut BlobStores,
    group: &str,
    listed: Vec<Listed>,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let model = datalib_search_index::image_key();
    let filed = cache.images(&model, group).await?;
    let mut found = on_disk(&listed).await?;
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
    let mut model_once = Model::new(open);
    for batch in plan.owed.chunks(BATCH) {
        if stop.requested() {
            break;
        }
        let mut read = Vec::with_capacity(batch.len());
        for (item, picture) in batch {
            read.push((*item, picture.read(blobs).await?));
        }
        let hashes: Vec<String> = read
            .iter()
            .filter_map(|(_, r)| match r {
                Read::Bytes(b) => Some(b.hash.clone()),
                _ => None,
            })
            .collect();
        let missing: HashSet<String> = cache.missing(&model, &hashes).await?.into_iter().collect();
        let sorted = sort_batch(read, &missing);
        let mut made: HashMap<String, Result<Vec<f32>, String>> = HashMap::new();
        for bytes in sorted.to_embed {
            let started = Instant::now();
            let image = model_once.embed(bytes.bytes, bytes.orientation).await?;
            done.embed_time += started.elapsed();
            made.insert(
                bytes.hash,
                match image {
                    Image::Embedded { vector, .. } => Ok(vector),
                    Image::NotDecoded { why } => Err(why),
                },
            );
        }
        let (settled, tally) = settle(&sorted.awaiting, &made);
        let vectors: Vec<(String, Vec<f32>)> = made
            .into_iter()
            .filter_map(|(hash, v)| Some((hash, v.ok()?)))
            .collect();
        cache.put(&model, &vectors).await?;
        let mut filings = sorted.filed;
        filings.extend(settled);
        cache.file_images(&model, group, &filings).await?;
        done.add(&sorted.tally);
        done.add(&tally);
        progress.inc(batch.len() as u64);
    }
    Ok(done)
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

    async fn embed(&mut self, bytes: Vec<u8>, orientation: u16) -> Result<Image> {
        if self.embedder.is_none() {
            let open = self.open.take().context("the embedder was opened once")?;
            self.embedder = Some(
                tokio::task::spawn_blocking(open)
                    .await
                    .context("opening the embedder panicked")??,
            );
        }
        let mut e = self.embedder.take().context("the embedder is gone")?;
        let (e, image) = tokio::task::spawn_blocking(move || {
            let image = e.embed_image(&bytes, orientation);
            (e, image)
        })
        .await
        .context("embedding a picture panicked")?;
        self.embedder = Some(e);
        image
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

/// Where a source keeps its pictures, when it is not on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreachable {
    /// A Lightroom catalog with no `Previews.lrdata` beside it.
    Catalog(String),
    /// An Apple Photos library.
    Library(String),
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
    to_embed: Vec<Bytes>,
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
            Read::Bytes(bytes) if !missing.contains(&bytes.hash) => {
                out.tally.already_held += 1;
                out.filed.push(filing(item, bytes.render, Ok(bytes.hash)));
            }
            Read::Bytes(bytes) => {
                out.awaiting
                    .push((item, bytes.render.clone(), bytes.hash.clone()));
                if handed.insert(bytes.hash.clone()) {
                    out.to_embed.push(bytes);
                }
            }
        }
    }
    out
}

/// The filings of `awaiting` by what the model made of each hash
/// (`made`): the first picture under a hash counts as embedded, the rest
/// as already held. A hash the model was not handed is left unfiled, so
/// the next run reads it again.
fn settle(
    awaiting: &[(&Listed, String, String)],
    made: &HashMap<String, Result<Vec<f32>, String>>,
) -> (Vec<FiledImage>, Tally) {
    let mut tally = Tally::default();
    let mut filings = Vec::with_capacity(awaiting.len());
    let mut counted: HashSet<&str> = HashSet::new();
    for (item, render, hash) in awaiting {
        let Some(made) = made.get(hash) else {
            continue;
        };
        let embedded = match made {
            Ok(_) if counted.insert(hash) => {
                tally.embedded += 1;
                Ok(hash.clone())
            }
            Ok(_) => {
                tally.already_held += 1;
                Ok(hash.clone())
            }
            Err(why) => {
                tally.not_embedded += 1;
                Err(why.clone())
            }
        };
        let render = filed_as(render, &embedded);
        filings.push(filing(item, render, embedded));
    }
    (filings, tally)
}

/// The `render` a picture of `words` is filed under. One the model could
/// not decode is filed under the formats this build decodes too, so a
/// build that decodes more reads it again.
fn filed_as(words: &str, embedded: &Result<String, String>) -> String {
    match embedded {
        Err(_) if words != NO_PICTURE => format!("{words} decoders:{DECODES}"),
        _ => words.to_string(),
    }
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

/// A picture read, as it is handed the model.
#[derive(Debug, PartialEq, Eq)]
struct Bytes {
    /// What its filing's `render` is.
    render: String,
    bytes: Vec<u8>,
    /// The EXIF turn to give them.
    orientation: u16,
    /// The hash of both ([`picture_hash`]).
    hash: String,
}

impl Bytes {
    fn new(render: String, bytes: Vec<u8>, orientation: u16) -> Bytes {
        Bytes {
            render,
            hash: picture_hash(&bytes, orientation),
            bytes,
            orientation,
        }
    }
}

/// What reading a picture found.
#[derive(Debug, PartialEq, Eq)]
enum Read {
    Bytes(Bytes),
    /// Nothing to hand the model, and why; filed under `render`.
    Unread {
        why: String,
        render: String,
    },
    /// A blob no larger than an icon ([`ICON_SIDE`]).
    TooSmall,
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

    /// The bytes `kept` names, `None` when its store keeps none, or no
    /// message with that part, or there is no store.
    async fn bytes(&mut self, kept: &Kept) -> Result<Option<Vec<u8>>> {
        let step = kept.step.as_str();
        if !self.open.contains_key(step) {
            let path = self.root.join(step).join(datalib_blob_store::BLOBS_DB);
            if !path.exists() {
                return Ok(None);
            }
            let pool = datalib_blob_store::open_reader(&path).await?;
            self.open.insert(step.to_string(), pool);
        }
        let pool = &self.open[step];
        let stored = match &kept.part_of {
            None => datalib_blob_store::get(pool, &kept.blake3).await?,
            Some(p) => datalib_blob_store::get_ref(pool, &p.edge, &p.message)
                .await?
                .and_then(|message| datalib_blob_store::part_of(&message, &kept.blake3)),
        };
        Ok(stored.map(|s| s.bytes))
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

/// The hash a picture's vector is kept under: BLAKE3 over its bytes and
/// its turn, since the same bytes shown another way are another image.
pub fn picture_hash(bytes: &[u8], orientation: u16) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(bytes);
    hasher.update(&orientation.to_be_bytes());
    hasher.finalize().to_hex().to_string()
}

/// What a picture is now.
#[derive(Debug)]
enum Picture {
    /// One size of the render `previews.db` names current, and EXIF's
    /// turn for it.
    Preview {
        render: Render,
        level: datalib_lightroom_previews::Level,
        orientation: u16,
    },
    /// A JPEG Apple Photos drew.
    Drawn(OnDisk),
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
            Picture::Preview {
                render,
                level,
                orientation,
            } => format!(
                "lightroom:{}-{}-{}-{orientation}",
                render.uuid, render.digest, level.long_edge
            ),
            Picture::Drawn(file) => format!(
                "apple_photos:{}-{}-{}",
                file.path
                    .file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default(),
                file.len,
                file.modified_ns
            ),
            Picture::Blob(kept) => format!("blob:{}", kept.blake3),
            Picture::Missing(_) => NO_PICTURE.to_string(),
        }
    }

    /// Its bytes, turn and hash, or why there are none to hand the model.
    async fn read(&self, blobs: &mut BlobStores) -> Result<Read> {
        Ok(match self {
            Picture::Preview {
                render,
                level,
                orientation,
            } => preview_read(
                self.words(),
                level.long_edge,
                *orientation,
                datalib_lightroom_previews::bytes(render, *level).await?,
            ),
            Picture::Drawn(file) => {
                drawn_read(self.words(), &file.path, tokio::fs::read(&file.path).await)
            }
            Picture::Blob(kept) => blob_read(self.words(), kept, blobs.bytes(kept).await?),
            Picture::Missing(why) => Read::Unread {
                why: why.clone(),
                render: NO_PICTURE.into(),
            },
        })
    }
}

/// A preview's bytes, `None` when the size Lightroom names is not on
/// disk. Filed under its render either way, so a missing file is not
/// looked for again until Lightroom draws another.
fn preview_read(render: String, long_edge: i64, orientation: u16, bytes: Option<Vec<u8>>) -> Read {
    match bytes {
        None => Read::Unread {
            why: format!("the preview Lightroom names, {long_edge} px across, is not on disk"),
            render,
        },
        Some(bytes) => Read::Bytes(Bytes::new(render, bytes, orientation)),
    }
}

/// A JPEG Photos drew, as EXIF says to turn it. One gone since it was
/// found, or that cannot be read, is filed as [`NO_PICTURE`], so the next
/// run looks for it again.
fn drawn_read(render: String, path: &Path, bytes: std::io::Result<Vec<u8>>) -> Read {
    match bytes {
        Ok(bytes) => {
            let orientation = exif_orientation(&bytes);
            Read::Bytes(Bytes::new(render, bytes, orientation))
        }
        Err(e) => Read::Unread {
            why: format!("read {}: {e}", path.display()),
            render: NO_PICTURE.into(),
        },
    }
}

/// A blob's bytes, `None` when its store holds none. A blob it does not
/// hold is filed as [`NO_PICTURE`], so the next run looks for it again.
fn blob_read(render: String, kept: &Kept, bytes: Option<Vec<u8>>) -> Read {
    let Kept {
        step,
        blake3,
        part_of,
    } = kept;
    match bytes {
        None => Read::Unread {
            why: match part_of {
                None => format!("{step}'s blob store holds no bytes under {blake3}"),
                Some(PartOf { edge, message }) => format!(
                    "{step}'s blob store holds no message {edge}/{message} with a part {blake3}"
                ),
            },
            render: NO_PICTURE.into(),
        },
        Some(bytes) if is_icon(&bytes) => Read::TooSmall,
        Some(bytes) => {
            let orientation = exif_orientation(&bytes);
            Read::Bytes(Bytes::new(render, bytes, orientation))
        }
    }
}

fn is_icon(bytes: &[u8]) -> bool {
    imagesize::blob_size(bytes).is_ok_and(|s| s.width.max(s.height) <= ICON_SIDE)
}

/// A listed picture as it is now, or `None` when its catalog's previews
/// or its library are not on this computer, so nothing can be said of it
/// this run.
fn picture_of(item: &Listed, found: &Found) -> Option<Picture> {
    let pictures = match &item.at {
        Where::Photo(pictures) => pictures,
        Where::Blob(kept) => return Some(Picture::Blob(kept.clone())),
    };
    match pictures {
        Pictures::Lightroom {
            catalog,
            image_id_local,
            ..
        } => preview_of(catalog.as_deref(), *image_id_local, &found.renders),
        Pictures::ApplePhotos { library, uuid, .. } => {
            let Some(library) = library else {
                return Some(Picture::Missing(
                    "the render step was not told where the Photos library is \
                     (`library_path`)"
                        .into(),
                ));
            };
            let by_asset = found.drawn.get(library.as_str())?;
            Some(match by_asset.get(uuid) {
                Some(file) => Picture::Drawn(file.clone()),
                None => Picture::Missing(format!(
                    "Photos has drawn no picture of it in {library}/resources/derivatives"
                )),
            })
        }
    }
}

fn preview_of(catalog: Option<&str>, image_id_local: i64, renders: &Renders) -> Option<Picture> {
    let Some(catalog) = catalog else {
        return Some(Picture::Missing(
            "the photo's record names no Lightroom catalog".into(),
        ));
    };
    let by_image = renders.get(catalog)?;
    let Some(render) = by_image.get(&image_id_local) else {
        return Some(Picture::Missing(
            "Lightroom has drawn no preview of it".into(),
        ));
    };
    let Some(level) =
        datalib_lightroom_previews::smallest_at_least(&render.levels, PREVIEW_LONG_EDGE)
    else {
        return Some(Picture::Missing(
            "Lightroom's preview of it lists no size".into(),
        ));
    };
    let code = render.orientation.as_deref().unwrap_or("AB");
    let Some(orientation) = datalib_lightroom_previews::exif_orientation(code) else {
        return Some(Picture::Missing(format!(
            "Lightroom turns it by {code:?}, a code this does not know"
        )));
    };
    Some(Picture::Preview {
        render: render.clone(),
        level,
        orientation,
    })
}

/// Each reachable catalog's renders, by image.
type Renders = HashMap<String, HashMap<i64, Render>>;

/// A file found on disk, and what says whether it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OnDisk {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
}

/// What a run found on disk of its photos' pictures.
#[derive(Debug, Default)]
struct Found {
    renders: Renders,
    /// Each reachable Photos library's largest picture of each asset that
    /// has one, by `ZUUID`.
    drawn: HashMap<String, HashMap<String, OnDisk>>,
    unreachable: Vec<Unreachable>,
}

/// Every catalog's current renders, each catalog's `previews.db` read
/// once, and the largest picture each Photos library drew of each photo.
async fn on_disk(listed: &[Listed]) -> Result<Found> {
    let mut found = Found::default();
    let photos = listed.iter().filter_map(|p| match &p.at {
        Where::Photo(pictures) => Some(pictures),
        Where::Blob(_) => None,
    });
    let mut catalogs = std::collections::BTreeSet::new();
    let mut libraries: std::collections::BTreeMap<&str, Vec<(&str, &str)>> = Default::default();
    for pictures in photos {
        match pictures {
            Pictures::Lightroom {
                catalog: Some(catalog),
                ..
            } => {
                catalogs.insert(catalog.as_str());
            }
            Pictures::ApplePhotos {
                library: Some(library),
                directory,
                uuid,
            } => libraries
                .entry(library.as_str())
                .or_default()
                .push((directory.as_str(), uuid.as_str())),
            Pictures::Lightroom { catalog: None, .. }
            | Pictures::ApplePhotos { library: None, .. } => {}
        }
    }
    for catalog in catalogs {
        let Some(previews) = Previews::open(Path::new(catalog)).await? else {
            found
                .unreachable
                .push(Unreachable::Catalog(catalog.to_string()));
            continue;
        };
        let every = previews.every_render().await;
        previews.close().await;
        found.renders.insert(catalog.to_string(), every?);
    }
    for (library, assets) in libraries {
        if !tokio::fs::metadata(library).await.is_ok_and(|m| m.is_dir()) {
            found
                .unreachable
                .push(Unreachable::Library(library.to_string()));
            continue;
        }
        let mut by_asset = HashMap::new();
        for (directory, uuid) in assets {
            let drawn = drawn(Path::new(library), directory, uuid);
            if let Some(file) = first_file(&drawn.largest_first()).await {
                by_asset.insert(uuid.to_string(), file);
            }
        }
        found.drawn.insert(library.to_string(), by_asset);
    }
    Ok(found)
}

/// The first of `paths` that is a file.
async fn first_file(paths: &[&Path]) -> Option<OnDisk> {
    for path in paths {
        let Ok(meta) = tokio::fs::metadata(path).await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        return Some(OnDisk {
            path: path.to_path_buf(),
            len: meta.len(),
            modified_ns,
        });
    }
    None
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
        "SELECT photo_uuid, document_uuid, photo_json ->> '$.pictures' AS pictures \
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
            let pictures: String = r.get("pictures");
            Ok(Listed {
                at: Where::Photo(
                    serde_json::from_str(&pictures)
                        .with_context(|| format!("the stored pictures of photo {node_uuid}"))?,
                ),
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
        let mut p = Problem::new(
            Stage::Embed,
            ScopeKind::Markdown,
            image.document_uuid.clone(),
            Outcome::Dropped,
            reason,
        );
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
        let mut p = Problem::new(
            Stage::Embed,
            ScopeKind::Entity,
            scope,
            Outcome::Dropped,
            Reason::NoPicture,
        );
        p.sample = format!("{sample}; its photos keep what was embedded before");
        out.push(p);
    }
    out
}

#[cfg(test)]
#[path = "embed_images_tests.rs"]
mod tests;
