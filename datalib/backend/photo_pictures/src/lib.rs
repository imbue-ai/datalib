//! The pictures of a photo, for every source of photos: the ones its own
//! app drew, and its original drawn as the app shows it where the app drew
//! none large enough. Given a [`Photo`], which are on this computer, which
//! one to read for a size, and its bytes. The photos applet serves them
//! and `embed_images` embeds them. Where each app keeps its own:
//! `datalib_lightroom_previews`, `datalib_apple_photos_derivatives`.

mod disk;

pub use datalib_image_decode::DRAWS_ORIGINALS;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_lightroom_previews::{Level, Render};
use datalib_photo_schema::{MediaKind, NormalizedPhoto, Original, Pictures, Shown};

/// A picture at least this long is enough for anything a picture is read
/// for but a full view, and the original is not drawn where the app drew
/// one. Smaller ones (Lightroom keeps 160 to 640 px for photos it has not
/// shown large) are passed over for the original.
pub const ENOUGH_LONG_EDGE: i64 = 1024;

/// The longest an original is drawn, whatever size is asked: a full view
/// on a large screen, not the camera's every pixel.
pub const ORIGINAL_MAX_LONG_EDGE: i64 = 2560;

/// What [`Found`] reads of a photo: what it is, its original, and where
/// its app keeps the pictures it drew.
#[derive(Debug, Clone, Copy)]
pub struct Photo<'a> {
    pub kind: MediaKind,
    pub original: &'a Original,
    pub pictures: &'a Pictures,
}

impl<'a> From<&'a NormalizedPhoto> for Photo<'a> {
    fn from(p: &'a NormalizedPhoto) -> Photo<'a> {
        Photo {
            kind: p.kind,
            original: &p.original,
            pictures: &p.pictures,
        }
    }
}

/// Where the original may be: its absolute path, then its path relative
/// to the catalog, for a library that moved with its catalog.
pub fn original_candidates(original: &Original, pictures: &Pictures) -> Vec<PathBuf> {
    let catalog = match pictures {
        Pictures::Lightroom { catalog, .. } => catalog.as_deref().map(Path::new),
        Pictures::ApplePhotos { .. } => None,
    };
    let mut out: Vec<PathBuf> = original.absolute.iter().map(PathBuf::from).collect();
    if let (Some(rel), Some(dir)) = (
        original.relative_to_catalog.as_deref(),
        catalog.and_then(Path::parent),
    ) {
        out.push(dir.join(rel));
    }
    out
}

/// A file found on disk, and what says whether it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisk {
    pub path: PathBuf,
    pub len: u64,
    pub modified_ns: u128,
}

impl OnDisk {
    /// `<file name>-<length>-<modified>`: other words once it changes.
    fn words(&self) -> String {
        format!(
            "{}-{}-{}",
            self.path
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default(),
            self.len,
            self.modified_ns
        )
    }

    /// Its bytes; `None` when it is gone.
    async fn read(&self) -> Result<Option<Vec<u8>>> {
        match tokio::fs::read(&self.path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", self.path.display())),
        }
    }
}

/// One picture of a photo.
#[derive(Debug, Clone, PartialEq)]
pub enum Drawn {
    /// One size of the render Lightroom's `previews.db` names current.
    Lightroom { render: Render, level: Level },
    /// A JPEG Photos drew: the photo as Photos shows it (`as_shown`), or
    /// its small picture of the original.
    ApplePhotos { file: OnDisk, as_shown: bool },
    /// The original file, drawn as a JPEG turned and cropped as `shown`
    /// says, at the size asked.
    Original { file: OnDisk, shown: Option<Shown> },
}

impl Drawn {
    /// The same words for the same picture turned the same way; others
    /// once the app draws it again: what `embed_images` files it under, and
    /// the applet's ETag. `<app>:<file>-<version>`, and `-<turn>` when the
    /// app says the turn apart from the bytes.
    pub fn words(&self) -> String {
        let (app, version) = match self {
            Drawn::Lightroom { render, level } => (
                "lightroom",
                format!("{}-{}-{}", render.uuid, render.digest, level.long_edge),
            ),
            Drawn::ApplePhotos { file, .. } => ("apple_photos", file.words()),
            Drawn::Original { file, shown } => ("original", {
                let mut words = file.words();
                if let Some(Shown { turn, crop }) = shown {
                    words.push_str(&format!("-turn{turn}"));
                    if let Some(c) = crop {
                        words.push_str(&format!(
                            "-crop{},{},{},{},{}",
                            c.left, c.top, c.right, c.bottom, c.angle_degrees
                        ));
                    }
                }
                words
            }),
        };
        match self.orientation() {
            Ok(Some(orientation)) => format!("{app}:{version}-{orientation}"),
            _ => format!("{app}:{version}"),
        }
    }

    /// Its long edge, where its app lists it (Lightroom).
    pub fn long_edge(&self) -> Option<i64> {
        match self {
            Drawn::Lightroom { level, .. } => Some(level.long_edge),
            Drawn::ApplePhotos { .. } | Drawn::Original { .. } => None,
        }
    }

    /// Whether it is the photo as its app shows it, edits applied: an
    /// original is when its app says how it turns and crops it, though
    /// not its tones.
    pub fn as_shown(&self) -> bool {
        match self {
            Drawn::Lightroom { .. } => true,
            Drawn::ApplePhotos { as_shown, .. } => *as_shown,
            Drawn::Original { shown, .. } => shown.is_some(),
        }
    }

    /// EXIF's turn for its pixels, when the app says it apart from the
    /// bytes (Lightroom); `None` when the bytes' own EXIF says it; an
    /// error naming a turn this does not know.
    pub fn orientation(&self) -> Result<Option<u16>, String> {
        let render = match self {
            Drawn::Lightroom { render, .. } => render,
            Drawn::ApplePhotos { .. } => return Ok(None),
            Drawn::Original { .. } => return Ok(Some(1)),
        };
        let code = render.orientation.as_deref().unwrap_or("AB");
        datalib_lightroom_previews::exif_orientation(code)
            .map(Some)
            .ok_or_else(|| format!("Lightroom turns it by {code:?}, a code this does not know"))
    }

    /// Its bytes, an original's drawn about `long_edge` long (never
    /// longer than [`ORIGINAL_MAX_LONG_EDGE`]); `None` when the file is
    /// not on disk.
    pub async fn bytes(&self, long_edge: i64) -> Result<Option<Vec<u8>>> {
        match self {
            Drawn::Lightroom { render, level } => {
                datalib_lightroom_previews::bytes(render, *level).await
            }
            Drawn::ApplePhotos { file, .. } => file.read().await,
            Drawn::Original { file, shown } => {
                let Some(bytes) = file.read().await? else {
                    return Ok(None);
                };
                let shown = *shown;
                let edge = long_edge.clamp(1, ORIGINAL_MAX_LONG_EDGE) as u32;
                let jpeg = tokio::task::spawn_blocking(move || {
                    datalib_image_decode::develop_jpeg(&bytes, shown.as_ref(), edge)
                })
                .await
                .context("draw the original")?;
                jpeg.map(Some)
                    .map_err(|why| anyhow::anyhow!("draw {}: {why}", file.path.display()))
            }
        }
    }
}

impl std::fmt::Display for Drawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Drawn::Lightroom { level, .. } => write!(
                f,
                "the preview Lightroom names, {} px across",
                level.long_edge
            ),
            Drawn::ApplePhotos { file, .. } => {
                write!(f, "the picture Photos drew, {}", file.path.display())
            }
            Drawn::Original { file, .. } => write!(f, "the original, {}", file.path.display()),
        }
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

/// What one photo's pictures are now.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    /// Its catalog's previews or its library are not on this computer, so
    /// nothing can be said of it.
    Unreachable,
    /// It has none, and why.
    Missing(String),
    /// Every picture of it: each size of Lightroom's current render,
    /// smallest first, or Photos' as it shows the photo, then its small
    /// one; then its original, where none is [`ENOUGH_LONG_EDGE`] long.
    Drawn(Vec<Drawn>),
}

/// What is on this computer of some photos' pictures: each catalog's
/// renders, each library's files, and the originals the photos need, read
/// by [`Found::of_one`] or [`Found::of_many`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Found {
    /// Each reachable catalog's current renders, by image `id_local`.
    pub renders: HashMap<String, HashMap<i64, Render>>,
    /// Each reachable library's pictures of each asset, by `ZUUID`, in
    /// the order [`Lookup::Drawn`] gives them.
    pub drawn: HashMap<String, HashMap<String, Vec<Drawn>>>,
    /// Each original looked for, by where it may be
    /// ([`original_candidates`]); `None` when it is in none of them.
    pub originals: HashMap<Vec<PathBuf>, Option<OnDisk>>,
    pub unreachable: Vec<Unreachable>,
}

/// What a photo's app drew of it, or why it drew nothing.
enum AppDrew {
    Unreachable,
    Pictures(Vec<Drawn>),
    Nothing(String),
}

impl Found {
    fn app_drew(&self, pictures: &Pictures) -> AppDrew {
        match pictures {
            Pictures::Lightroom {
                catalog,
                image_id_local,
                ..
            } => {
                let Some(catalog) = catalog else {
                    return AppDrew::Nothing(
                        "the photo's record names no Lightroom catalog".into(),
                    );
                };
                let Some(by_image) = self.renders.get(catalog) else {
                    return AppDrew::Unreachable;
                };
                let Some(render) = by_image.get(image_id_local) else {
                    return AppDrew::Nothing("Lightroom has drawn no preview of it".into());
                };
                if render.levels.is_empty() {
                    return AppDrew::Nothing("Lightroom's preview of it lists no size".into());
                }
                let mut levels = render.levels.clone();
                levels.sort_by_key(|l| l.long_edge);
                AppDrew::Pictures(
                    levels
                        .into_iter()
                        .map(|level| Drawn::Lightroom {
                            render: render.clone(),
                            level,
                        })
                        .collect(),
                )
            }
            Pictures::ApplePhotos { library, uuid, .. } => {
                let Some(library) = library else {
                    return AppDrew::Nothing(
                        "the render step was not told where the Photos library is \
                         (`library_path`)"
                            .into(),
                    );
                };
                let Some(by_asset) = self.drawn.get(library) else {
                    return AppDrew::Unreachable;
                };
                match by_asset.get(uuid) {
                    Some(drawn) if !drawn.is_empty() => AppDrew::Pictures(drawn.clone()),
                    _ => AppDrew::Nothing(format!(
                        "Photos has drawn no picture of it in {library}/resources/derivatives"
                    )),
                }
            }
        }
    }

    /// What a photo's pictures are: what its app drew, then its original
    /// where the app drew none [`ENOUGH_LONG_EDGE`] long and the original
    /// is on disk and can be drawn here.
    pub fn lookup(&self, photo: Photo<'_>) -> Lookup {
        let (mut pictures, why) = match self.app_drew(photo.pictures) {
            AppDrew::Unreachable => return Lookup::Unreachable,
            AppDrew::Pictures(p) => (p, None),
            AppDrew::Nothing(why) => (Vec::new(), Some(why)),
        };
        if wants_original(photo, &pictures) {
            let candidates = original_candidates(photo.original, photo.pictures);
            match self.originals.get(&candidates) {
                Some(Some(file)) => pictures.push(Drawn::Original {
                    file: file.clone(),
                    shown: photo.original.shown,
                }),
                Some(None) if pictures.is_empty() => {
                    return Lookup::Missing(format!(
                        "{}, and its original is not on this computer",
                        why.unwrap_or_default()
                    ))
                }
                _ => {}
            }
        }
        match why {
            Some(why) if pictures.is_empty() => Lookup::Missing(why),
            _ => Lookup::Drawn(pictures),
        }
    }
}

/// Whether a photo's original is drawn: a photo, not a video, on a
/// computer that draws originals, whose app drew it no
/// [`ENOUGH_LONG_EDGE`] long. Photos' pictures say no size, so its
/// original is drawn only where it drew none.
fn wants_original(photo: Photo<'_>, drawn: &[Drawn]) -> bool {
    photo.kind == MediaKind::Photo
        && datalib_image_decode::DRAWS_ORIGINALS
        && (photo.original.absolute.is_some() || photo.original.relative_to_catalog.is_some())
        && drawn
            .iter()
            .all(|d| d.long_edge().is_some_and(|e| e < ENOUGH_LONG_EDGE))
}

/// The picture of `drawn` to read for one about `long_edge` across, then
/// the rest worth trying: of Lightroom's sizes, the smallest at least that
/// long, else its original, else its largest; of Photos', the photo as it
/// shows it, then its small picture, whatever the size, since only the
/// first has its edits, then its original.
pub fn best_first(drawn: &[Drawn], long_edge: i64) -> Vec<&Drawn> {
    let sized = |d: &&Drawn| d.long_edge().is_some();
    let previews: Vec<&Drawn> = drawn.iter().filter(sized).collect();
    let others = drawn.iter().filter(|d| !sized(d));
    let big_enough = previews
        .iter()
        .filter(|d| d.long_edge() >= Some(long_edge))
        .min_by_key(|d| d.long_edge())
        .copied();
    if let Some(preview) = big_enough {
        return vec![preview];
    }
    let largest = previews.iter().max_by_key(|d| d.long_edge()).copied();
    others.chain(largest).collect()
}

#[cfg(test)]
mod tests;
