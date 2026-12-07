//! `<group>/embed_images`: a vector for each of a source's pictures, in
//! the same space as its text's, for search by meaning. A picture is a
//! Lightroom photo's own preview, read through
//! `datalib_lightroom_previews`; the photos are the ones the grid index
//! lists for the source (`source_photos`). Each one's render, size and
//! turn are filed in the inference cache with the hash of what was
//! handed the model (`datalib_search_index::FiledImage`), so a photo
//! whose render has not changed is not read again, and a picture already
//! embedded under another node is not embedded again.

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
use datalib_search_index::{FiledImage, InferenceCache};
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

/// What a photo's `render` is filed as when there is no picture of it to
/// read. Filed with its reason; a later run reads it again once Lightroom
/// has drawn a preview, since the render it finds then is another.
const NO_PICTURE: &str = "none";

/// What the step embeds an image with: the embedder, or a test's stand-in.
pub trait EmbedImage: Send + 'static {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image>;
}

impl EmbedImage for Embedder {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        Embedder::embed_image(self, bytes, orientation)
    }
}

/// One photo of the source, as the grid index lists it.
#[derive(Debug, Clone)]
struct Photo {
    node_uuid: String,
    document_uuid: String,
    pictures: Pictures,
}

/// What the run found and did.
#[derive(Debug, Default)]
pub(crate) struct Done {
    pub(crate) photos: usize,
    /// Read and handed the model.
    pub(crate) embedded: usize,
    /// Read, and its vector was already held.
    pub(crate) already_held: usize,
    /// Filed as not embedded this run.
    pub(crate) not_embedded: usize,
    /// Photos the source no longer has, whose filing went.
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
        photos = done.photos,
        embedded = done.embedded,
        already_held = done.already_held,
        not_embedded = done.not_embedded,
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
    let photos = photos_of(root, group).await?;
    let cache = InferenceCache::open(&layout::inference_cache_db(root)).await?;
    let out = embed_into(&cache, group, photos, open, progress, stop).await;
    cache.close().await;
    out
}

async fn embed_into<E: EmbedImage>(
    cache: &InferenceCache,
    group: &str,
    photos: Vec<Photo>,
    open: impl FnOnce() -> Result<E> + Send + 'static,
    progress: &Progress,
    stop: &StopFlag,
) -> Result<Done> {
    let model = datalib_search_index::image_key();
    let mut done = Done {
        photos: photos.len(),
        ..Done::default()
    };
    let filed = cache.images(&model, group).await?;
    let listed: HashSet<&str> = photos.iter().map(|p| p.node_uuid.as_str()).collect();
    let gone: Vec<String> = filed
        .keys()
        .filter(|n| !listed.contains(n.as_str()))
        .cloned()
        .collect();
    cache.delete_images(group, &gone).await?;
    done.gone = gone.len();

    let (renders, unreachable) = current_renders(&photos).await?;
    done.unreachable = unreachable;
    let mut owed: Vec<(&Photo, Picture)> = Vec::new();
    let mut nothing_to_read: Vec<FiledImage> = Vec::new();
    for photo in &photos {
        let Some(picture) = picture_of(photo, &renders) else {
            continue;
        };
        let words = picture.words();
        if filed
            .get(&photo.node_uuid)
            .is_some_and(|f| f.render == words)
        {
            continue;
        }
        match picture {
            Picture::Missing(why) => nothing_to_read.push(FiledImage {
                node_uuid: photo.node_uuid.clone(),
                document_uuid: photo.document_uuid.clone(),
                render: words,
                embedded: Err(why),
            }),
            preview => owed.push((photo, preview)),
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
        for (photo, picture) in batch {
            read.push((*photo, picture.words(), picture.read().await?));
        }
        let hashes: Vec<String> = read
            .iter()
            .filter_map(|(_, _, r)| r.as_ref().ok().map(|(_, _, hash)| hash.clone()))
            .collect();
        let mut missing: HashSet<String> =
            cache.missing(&model, &hashes).await?.into_iter().collect();
        let mut vectors: Vec<(String, Vec<f32>)> = Vec::new();
        let mut filing: Vec<FiledImage> = Vec::with_capacity(read.len());
        for (photo, words, read) in read {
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
            filing.push(FiledImage {
                node_uuid: photo.node_uuid.clone(),
                document_uuid: photo.document_uuid.clone(),
                render: words,
                embedded,
            });
        }
        cache.put(&model, &vectors).await?;
        cache.file_images(&model, group, &filing).await?;
        progress.inc(batch.len() as u64);
    }
    Ok(done)
}

/// What a photo's picture is now.
enum Picture {
    /// One size of the render `previews.db` names current, and EXIF's
    /// turn for it.
    Preview {
        render: Render,
        level: datalib_lightroom_previews::Level,
        orientation: u16,
    },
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
            Picture::Missing(_) => NO_PICTURE.to_string(),
        }
    }

    /// Its bytes, turn and hash: BLAKE3 over the bytes and the turn, since
    /// the same bytes shown another way are another image. `Err` with why
    /// for a preview whose file is gone.
    async fn read(&self) -> Result<Result<(Vec<u8>, u16, String), String>> {
        let Picture::Preview {
            render,
            level,
            orientation,
        } = self
        else {
            return Ok(Err("there is no picture to read".into()));
        };
        let Some(bytes) = datalib_lightroom_previews::bytes(render, *level).await? else {
            return Ok(Err(format!(
                "the preview Lightroom names, {} px across, is not on disk",
                level.long_edge
            )));
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(&bytes);
        hasher.update(&orientation.to_be_bytes());
        let hash = hasher.finalize().to_hex().to_string();
        Ok(Ok((bytes, *orientation, hash)))
    }
}

/// A photo's picture, or `None` when its catalog's previews are not on
/// this computer, so nothing can be said of it this run.
fn picture_of(photo: &Photo, renders: &Renders) -> Option<Picture> {
    let (catalog, image_id_local) = match &photo.pictures {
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
async fn current_renders(photos: &[Photo]) -> Result<(Renders, Vec<String>)> {
    let catalogs: std::collections::BTreeSet<&str> = photos
        .iter()
        .filter_map(|p| match &p.pictures {
            Pictures::Lightroom { catalog, .. } => catalog.as_deref(),
            Pictures::ApplePhotos { .. } => None,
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

/// The photos the grid index lists for `group`.
async fn photos_of(root: &Path, group: &str) -> Result<Vec<Photo>> {
    let Some(pool) =
        datalib_etl_render::grid_index::open_for_reading(&layout::grid_index_db(root)).await?
    else {
        return Ok(Vec::new());
    };
    let rows = sql!(
        "step.embed_images.list_photos_of_source",
        "SELECT photo_uuid, document_uuid, photo_json ->> '$.pictures' AS pictures \
           FROM source_photos WHERE source_id = ? ORDER BY photo_uuid"
    )
    .query()
    .bind(group)
    .fetch_all(&pool)
    .await;
    pool.close().await;
    rows.context("list the source's photos")?
        .into_iter()
        .map(|r| {
            let node_uuid: String = r.get("photo_uuid");
            let pictures: String = r.get("pictures");
            Ok(Photo {
                pictures: serde_json::from_str(&pictures)
                    .with_context(|| format!("the stored pictures of photo {node_uuid}"))?,
                document_uuid: r.get("document_uuid"),
                node_uuid,
            })
        })
        .collect()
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

fn problems(filed: &HashMap<String, FiledImage>, unreachable: &[String]) -> Vec<Problem> {
    let mut out: Vec<Problem> = Vec::new();
    let mut not_embedded: Vec<&FiledImage> =
        filed.values().filter(|f| f.embedded.is_err()).collect();
    not_embedded.sort_by(|a, b| a.node_uuid.cmp(&b.node_uuid));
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
