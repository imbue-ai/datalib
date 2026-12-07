//! `<group>/embed_images`: a vector for each of a source's pictures, in
//! the same space as its text's, for search by meaning. A picture is one
//! of two things the grid index lists for the source:
//!
//! 1. a Lightroom photo's own preview (`source_photos`), read through
//!    `datalib_lightroom_previews`;
//! 2. an image a message or a note carries (`row_images`), read from the
//!    blob store that keeps it.
//!
//! Each one's render, size and turn are filed in the inference cache with
//! the hash of what was handed the model
//! (`datalib_search_index::FiledImage`), so a picture whose render has not
//! changed is not read again, and one already embedded under another node
//! is not embedded again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use datalib_embedder::{Device, Embedder, Image};
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_lightroom_previews::{Previews, Render};
use datalib_photo_schema::Pictures;
use datalib_runtime::layout;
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
/// Filed with its reason; a later run reads it again once Lightroom has
/// drawn a preview or the blob store holds the bytes, since the render it
/// finds then is another.
const NO_PICTURE: &str = "none";

/// A blob smaller than this is not embedded, nor filed: a tracking pixel,
/// an icon, a custom emoji. Its pixels are not known until it is decoded,
/// so its size in bytes stands in for them.
pub const MIN_BLOB_BYTES: usize = 4096;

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
    /// A Lightroom photo's own previews.
    Lightroom(Pictures),
    /// A row of the blob store of `step` (`<group>/<function>`).
    Blob { step: String, blake3: String },
}

/// What the run found and did.
#[derive(Debug, Default)]
pub(crate) struct Done {
    pub(crate) pictures: usize,
    /// Read and handed the model.
    pub(crate) embedded: usize,
    /// Read, and its vector was already held.
    pub(crate) already_held: usize,
    /// Filed as not embedded this run.
    pub(crate) not_embedded: usize,
    /// Blobs under [`MIN_BLOB_BYTES`], left unfiled.
    pub(crate) too_small: usize,
    /// Pictures the source no longer has, whose filing went.
    pub(crate) gone: usize,
    /// Catalogs whose previews are not on this computer; their photos'
    /// filings are left as they were.
    pub(crate) unreachable: Vec<String>,
    pub(crate) embed_time: Duration,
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
        let mut embedder = Embedder::open(&model[0], Device::Best, 0)?;
        embedder.open_images(&projector[0], datalib_runtime::models::IMAGE_TOKENS)?;
        tracing::info!(device = %embedder.device(), "loaded the search model and its image projector");
        Ok(embedder)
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

/// Every picture of `group` the model has not embedded at its current
/// render, embedded with what `open` loads, which is called only when one
/// needs it.
pub(crate) async fn embed_images_with<E: EmbedImage>(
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
    let mut done = Done {
        pictures: listed.len(),
        ..Done::default()
    };
    let filed = cache.images(&model, group).await?;
    let keys: HashSet<PictureKey> = listed.iter().map(Listed::key).collect();
    let gone: Vec<PictureKey> = filed
        .keys()
        .filter(|k| !keys.contains(*k))
        .cloned()
        .collect();
    cache.delete_images(group, &gone).await?;
    done.gone = gone.len();

    let (renders, unreachable) = current_renders(&listed).await?;
    done.unreachable = unreachable;
    let mut owed: Vec<(&Listed, Picture)> = Vec::new();
    let mut nothing_to_read: Vec<FiledImage> = Vec::new();
    for item in &listed {
        let Some(picture) = picture_of(item, &renders) else {
            continue;
        };
        let words = picture.words();
        if filed.get(&item.key()).is_some_and(|f| f.render == words) {
            continue;
        }
        match picture {
            Picture::Missing(why) => nothing_to_read.push(filing(item, words, Err(why))),
            readable => owed.push((item, readable)),
        }
    }
    done.not_embedded += nothing_to_read.len();
    cache.file_images(&model, group, &nothing_to_read).await?;
    if owed.is_empty() {
        return Ok(done);
    }
    progress.set_length(Some(owed.len() as u64));
    let mut embedder: Option<E> = None;
    let mut open = Some(open);
    for batch in owed.chunks(BATCH) {
        if stop.requested() {
            break;
        }
        let mut read = Vec::with_capacity(batch.len());
        for (item, picture) in batch {
            match picture.read(blobs).await? {
                Read::TooSmall => done.too_small += 1,
                Read::Unread { why, render } => read.push((*item, render, Err(why))),
                Read::Bytes {
                    bytes,
                    orientation,
                    hash,
                } => read.push((*item, picture.words(), Ok((bytes, orientation, hash)))),
            }
        }
        let hashes: Vec<String> = read
            .iter()
            .filter_map(|(_, _, r)| r.as_ref().ok().map(|(_, _, hash)| hash.clone()))
            .collect();
        let mut missing: HashSet<String> =
            cache.missing(&model, &hashes).await?.into_iter().collect();
        let mut vectors: Vec<(String, Vec<f32>)> = Vec::new();
        let mut filings: Vec<FiledImage> = Vec::with_capacity(read.len());
        for (item, words, read) in read {
            let embedded = match read {
                Err(why) => Err(why),
                Ok((_, _, hash)) if !missing.contains(&hash) => {
                    done.already_held += 1;
                    Ok(hash)
                }
                Ok((bytes, orientation, hash)) => {
                    if embedder.is_none() {
                        let open = open.take().context("the embedder was opened once")?;
                        embedder = Some(
                            tokio::task::spawn_blocking(open)
                                .await
                                .context("opening the embedder panicked")??,
                        );
                    }
                    let mut e = embedder.take().context("the embedder is gone")?;
                    let started = Instant::now();
                    let (e, image) = tokio::task::spawn_blocking(move || {
                        let image = e.embed_image(&bytes, orientation);
                        (e, image)
                    })
                    .await
                    .context("embedding a picture panicked")?;
                    done.embed_time += started.elapsed();
                    embedder = Some(e);
                    match image? {
                        Image::Embedded { vector, .. } => {
                            done.embedded += 1;
                            missing.remove(&hash);
                            vectors.push((hash.clone(), vector));
                            Ok(hash)
                        }
                        Image::NotDecoded { why } => Err(why),
                    }
                }
            };
            if embedded.is_err() {
                done.not_embedded += 1;
            }
            filings.push(filing(item, words, embedded));
        }
        cache.put(&model, &vectors).await?;
        cache.file_images(&model, group, &filings).await?;
        progress.inc(batch.len() as u64);
    }
    Ok(done)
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

/// What reading a picture found.
enum Read {
    /// Its bytes, the EXIF turn to give them, and the hash of both.
    Bytes {
        bytes: Vec<u8>,
        orientation: u16,
        hash: String,
    },
    /// Nothing to hand the model, and why; filed under `render`.
    Unread { why: String, render: String },
    /// A blob under [`MIN_BLOB_BYTES`].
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

    /// The bytes `step`'s store keeps under `blake3`, `None` when it keeps
    /// none or there is no store.
    async fn get(
        &mut self,
        step: &str,
        blake3: &str,
    ) -> Result<Option<datalib_blob_store::Stored>> {
        if !self.open.contains_key(step) {
            let path = self.root.join(step).join(datalib_blob_store::BLOBS_DB);
            if !path.exists() {
                return Ok(None);
            }
            let pool = datalib_blob_store::open_reader(&path).await?;
            self.open.insert(step.to_string(), pool);
        }
        datalib_blob_store::get(&self.open[step], blake3).await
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
fn picture_hash(bytes: &[u8], orientation: u16) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(bytes);
    hasher.update(&orientation.to_be_bytes());
    hasher.finalize().to_hex().to_string()
}

/// What a picture is now.
enum Picture {
    /// One size of the render `previews.db` names current, and EXIF's
    /// turn for it.
    Preview {
        render: Render,
        level: datalib_lightroom_previews::Level,
        orientation: u16,
    },
    /// A row of a blob store.
    Blob { step: String, blake3: String },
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
            Picture::Blob { blake3, .. } => format!("blob:{blake3}"),
            Picture::Missing(_) => NO_PICTURE.to_string(),
        }
    }

    /// Its bytes, turn and hash, or why there are none to hand the model.
    async fn read(&self, blobs: &mut BlobStores) -> Result<Read> {
        match self {
            Picture::Preview {
                render,
                level,
                orientation,
            } => {
                let Some(bytes) = datalib_lightroom_previews::bytes(render, *level).await? else {
                    return Ok(Read::Unread {
                        why: format!(
                            "the preview Lightroom names, {} px across, is not on disk",
                            level.long_edge
                        ),
                        render: self.words(),
                    });
                };
                Ok(Read::Bytes {
                    hash: picture_hash(&bytes, *orientation),
                    bytes,
                    orientation: *orientation,
                })
            }
            Picture::Blob { step, blake3 } => {
                let Some(stored) = blobs.get(step, blake3).await? else {
                    return Ok(Read::Unread {
                        why: format!("{step}'s blob store holds no bytes under {blake3}"),
                        render: NO_PICTURE.into(),
                    });
                };
                if stored.bytes.len() < MIN_BLOB_BYTES {
                    return Ok(Read::TooSmall);
                }
                let orientation = exif_orientation(&stored.bytes);
                Ok(Read::Bytes {
                    hash: picture_hash(&stored.bytes, orientation),
                    bytes: stored.bytes,
                    orientation,
                })
            }
            Picture::Missing(why) => Ok(Read::Unread {
                why: why.clone(),
                render: NO_PICTURE.into(),
            }),
        }
    }
}

/// A listed picture as it is now, or `None` when its catalog's previews
/// are not on this computer, so nothing can be said of it this run.
fn picture_of(item: &Listed, renders: &Renders) -> Option<Picture> {
    let pictures = match &item.at {
        Where::Lightroom(pictures) => pictures,
        Where::Blob { step, blake3 } => {
            return Some(Picture::Blob {
                step: step.clone(),
                blake3: blake3.clone(),
            })
        }
    };
    let (catalog, image_id_local) = match pictures {
        Pictures::Lightroom {
            catalog,
            image_id_local,
            ..
        } => (catalog, image_id_local),
        Pictures::ApplePhotos { .. } => {
            return Some(Picture::Missing(
                "pictures from Apple Photos are not embedded yet".into(),
            ))
        }
    };
    let Some(catalog) = catalog else {
        return Some(Picture::Missing(
            "the photo's record names no Lightroom catalog".into(),
        ));
    };
    let by_image = renders.get(catalog.as_str())?;
    let Some(render) = by_image.get(image_id_local) else {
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

/// Every catalog's current renders, each catalog's `previews.db` read
/// once, and the catalogs whose previews are not on this computer.
async fn current_renders(listed: &[Listed]) -> Result<(Renders, Vec<String>)> {
    let catalogs: std::collections::BTreeSet<&str> = listed
        .iter()
        .filter_map(|p| match &p.at {
            Where::Lightroom(Pictures::Lightroom { catalog, .. }) => catalog.as_deref(),
            Where::Lightroom(Pictures::ApplePhotos { .. }) | Where::Blob { .. } => None,
        })
        .collect();
    let mut renders = Renders::new();
    let mut unreachable = Vec::new();
    for catalog in catalogs {
        let Some(previews) = Previews::open(Path::new(catalog)).await? else {
            unreachable.push(catalog.to_string());
            continue;
        };
        let every = previews.every_render().await;
        previews.close().await;
        renders.insert(catalog.to_string(), every?);
    }
    Ok((renders, unreachable))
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
                at: Where::Lightroom(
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
        "SELECT row_uuid, blake3, document_uuid, blob_step \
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
                at: Where::Blob {
                    step: r.get("blob_step"),
                    blake3,
                },
            }
        })
        .collect())
}

/// Every picture of `group` filed as not embedded, as a problem on its
/// photo's document, and each catalog whose previews are not here as one
/// on the run. Each run says them all again, so a problem that went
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

fn problems(filed: &HashMap<PictureKey, FiledImage>, unreachable: &[String]) -> Vec<Problem> {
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
        out.push(p);
    }
    for catalog in unreachable {
        let mut p = Problem::new(
            Stage::Embed,
            ScopeKind::Entity,
            format!("listing:previews of {catalog}"),
            Outcome::Dropped,
            Reason::NoPicture,
        );
        p.sample = format!(
            "no Lightroom previews beside {catalog}; its photos keep what was embedded before"
        );
        out.push(p);
    }
    out
}

#[cfg(test)]
#[path = "embed_images_tests.rs"]
mod tests;
