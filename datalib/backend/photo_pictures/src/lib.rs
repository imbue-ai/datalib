//! The pictures a photo's own app drew of it, for every source of photos:
//! given a photo's [`Pictures`], which of them are on this computer, which
//! one to read for a size, and its bytes. The photos applet serves them
//! and `embed_images` embeds them. Where each app keeps its own:
//! `datalib_lightroom_previews`, `datalib_apple_photos_derivatives`.

mod disk;

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use datalib_lightroom_previews::{Level, Render};
use datalib_photo_schema::Pictures;

/// A file found on disk, and what says whether it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisk {
    pub path: PathBuf,
    pub len: u64,
    pub modified_ns: u128,
}

/// One picture an app drew of a photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drawn {
    /// One size of the render Lightroom's `previews.db` names current.
    Lightroom { render: Render, level: Level },
    /// A JPEG Photos drew: the photo as Photos shows it (`as_shown`), or
    /// its small picture of the original.
    ApplePhotos { file: OnDisk, as_shown: bool },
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
            Drawn::ApplePhotos { file, .. } => (
                "apple_photos",
                format!(
                    "{}-{}-{}",
                    file.path
                        .file_name()
                        .map(|n| n.to_string_lossy())
                        .unwrap_or_default(),
                    file.len,
                    file.modified_ns
                ),
            ),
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
            Drawn::ApplePhotos { .. } => None,
        }
    }

    /// Whether it is the photo as its app shows it, edits applied.
    pub fn as_shown(&self) -> bool {
        match self {
            Drawn::Lightroom { .. } => true,
            Drawn::ApplePhotos { as_shown, .. } => *as_shown,
        }
    }

    /// EXIF's turn for its pixels, when the app says it apart from the
    /// bytes (Lightroom); `None` when the bytes' own EXIF says it; an
    /// error naming a turn this does not know.
    pub fn orientation(&self) -> Result<Option<u16>, String> {
        let Drawn::Lightroom { render, .. } = self else {
            return Ok(None);
        };
        let code = render.orientation.as_deref().unwrap_or("AB");
        datalib_lightroom_previews::exif_orientation(code)
            .map(Some)
            .ok_or_else(|| format!("Lightroom turns it by {code:?}, a code this does not know"))
    }

    /// Its bytes; `None` when the file is not on disk.
    pub async fn bytes(&self) -> Result<Option<Vec<u8>>> {
        match self {
            Drawn::Lightroom { render, level } => {
                datalib_lightroom_previews::bytes(render, *level).await
            }
            Drawn::ApplePhotos { file, .. } => match tokio::fs::read(&file.path).await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e).with_context(|| format!("read {}", file.path.display())),
            },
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

/// What one photo's app has drawn of it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// Its catalog's previews or its library are not on this computer, so
    /// nothing can be said of it.
    Unreachable,
    /// It has none, and why.
    Missing(String),
    /// Every picture drawn of it: each size of Lightroom's current render,
    /// smallest first; Photos' as it shows the photo, then its small one.
    Drawn(Vec<Drawn>),
}

/// What is on this computer of some photos' pictures: each catalog's
/// renders and each library's files, read by [`Found::of_one`] or
/// [`Found::of_many`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Found {
    /// Each reachable catalog's current renders, by image `id_local`.
    pub renders: HashMap<String, HashMap<i64, Render>>,
    /// Each reachable library's pictures of each asset, by `ZUUID`, in
    /// the order [`Lookup::Drawn`] gives them.
    pub drawn: HashMap<String, HashMap<String, Vec<Drawn>>>,
    pub unreachable: Vec<Unreachable>,
}

impl Found {
    /// What its app has drawn of the photo whose pictures are `pictures`.
    pub fn lookup(&self, pictures: &Pictures) -> Lookup {
        match pictures {
            Pictures::Lightroom {
                catalog,
                image_id_local,
                ..
            } => {
                let Some(catalog) = catalog else {
                    return Lookup::Missing("the photo's record names no Lightroom catalog".into());
                };
                let Some(by_image) = self.renders.get(catalog) else {
                    return Lookup::Unreachable;
                };
                let Some(render) = by_image.get(image_id_local) else {
                    return Lookup::Missing("Lightroom has drawn no preview of it".into());
                };
                if render.levels.is_empty() {
                    return Lookup::Missing("Lightroom's preview of it lists no size".into());
                }
                let mut levels = render.levels.clone();
                levels.sort_by_key(|l| l.long_edge);
                Lookup::Drawn(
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
                    return Lookup::Missing(
                        "the render step was not told where the Photos library is \
                         (`library_path`)"
                            .into(),
                    );
                };
                let Some(by_asset) = self.drawn.get(library) else {
                    return Lookup::Unreachable;
                };
                match by_asset.get(uuid) {
                    Some(drawn) if !drawn.is_empty() => Lookup::Drawn(drawn.clone()),
                    _ => Lookup::Missing(format!(
                        "Photos has drawn no picture of it in {library}/resources/derivatives"
                    )),
                }
            }
        }
    }
}

/// The picture of `drawn` to read for one about `long_edge` across, then
/// the rest worth trying: of Lightroom's sizes, the smallest at least that
/// long, else its largest; of Photos', the photo as it shows it, then its
/// small picture, whatever the size, since only the first has its edits.
pub fn best_first(drawn: &[Drawn], long_edge: i64) -> Vec<&Drawn> {
    let mut out: Vec<&Drawn> = drawn.iter().collect();
    if let Some(Drawn::Lightroom { render, .. }) = drawn.first() {
        let pick = datalib_lightroom_previews::smallest_at_least(&render.levels, long_edge);
        out.retain(|d| matches!(d, Drawn::Lightroom { level, .. } if Some(*level) == pick));
    }
    out
}

#[cfg(test)]
mod tests;
