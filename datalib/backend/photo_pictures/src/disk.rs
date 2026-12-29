//! Reading what [`Found`] holds: each catalog's `previews.db`, opened once
//! and closed before returning, a `stat` of each file Photos may have
//! drawn, and a `stat` of the original of each photo whose app drew none
//! large enough.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::Result;
use datalib_lightroom_previews::Previews;
use datalib_photo_schema::Pictures;

use crate::{
    original_candidates, wants_original, AppDrew, Drawn, Found, OnDisk, Photo, Unreachable,
};

/// The catalogs and libraries some photos' pictures are in.
#[derive(Default)]
struct Wanted<'a> {
    /// Each catalog, and its images; `None` for every image.
    catalogs: BTreeMap<&'a str, Option<i64>>,
    /// Each library's assets: their folder and `ZUUID`.
    libraries: BTreeMap<&'a str, Vec<(&'a str, &'a str)>>,
}

fn wanted<'a>(pictures: impl IntoIterator<Item = &'a Pictures>, one: bool) -> Wanted<'a> {
    let mut out = Wanted::default();
    for pictures in pictures {
        match pictures {
            Pictures::Lightroom {
                catalog: Some(catalog),
                image_id_local,
                ..
            } => {
                out.catalogs
                    .insert(catalog.as_str(), one.then_some(*image_id_local));
            }
            Pictures::ApplePhotos {
                library: Some(library),
                directory,
                uuid,
            } => out
                .libraries
                .entry(library.as_str())
                .or_default()
                .push((directory.as_str(), uuid.as_str())),
            Pictures::Lightroom { catalog: None, .. }
            | Pictures::ApplePhotos { library: None, .. } => {}
        }
    }
    out
}

impl Found {
    /// What is on disk of one photo's pictures: its one render looked up
    /// in its catalog's `previews.db`.
    pub async fn of_one(photo: Photo<'_>) -> Result<Found> {
        let mut found = read(wanted([photo.pictures], true)).await?;
        found.find_originals(&[photo]).await;
        Ok(found)
    }

    /// What is on disk of many photos' pictures: each catalog's every
    /// render, in one read.
    pub async fn of_many(photos: &[Photo<'_>]) -> Result<Found> {
        let mut found = read(wanted(photos.iter().map(|p| p.pictures), false)).await?;
        found.find_originals(photos).await;
        Ok(found)
    }

    async fn find_originals(&mut self, photos: &[Photo<'_>]) {
        for &photo in photos {
            let drew = match self.app_drew(photo.pictures) {
                AppDrew::Unreachable => continue,
                AppDrew::Pictures(p) => p,
                AppDrew::Nothing(_) => Vec::new(),
            };
            if !wants_original(photo, &drew) {
                continue;
            }
            let candidates = original_candidates(photo.original, photo.pictures);
            if self.originals.contains_key(&candidates) {
                continue;
            }
            let mut on_disk = None;
            for path in &candidates {
                on_disk = file_at(path).await;
                if on_disk.is_some() {
                    break;
                }
            }
            self.originals.insert(candidates, on_disk);
        }
    }
}

async fn read(wanted: Wanted<'_>) -> Result<Found> {
    let mut found = Found::default();
    for (catalog, image) in wanted.catalogs {
        let Some(previews) = Previews::open(Path::new(catalog)).await? else {
            found
                .unreachable
                .push(Unreachable::Catalog(catalog.to_string()));
            continue;
        };
        let renders = match image {
            Some(image) => previews
                .render(image)
                .await
                .map(|r| r.into_iter().map(|r| (image, r)).collect()),
            None => previews.every_render().await,
        };
        previews.close().await;
        found.renders.insert(catalog.to_string(), renders?);
    }
    for (library, assets) in wanted.libraries {
        if !tokio::fs::metadata(library).await.is_ok_and(|m| m.is_dir()) {
            found
                .unreachable
                .push(Unreachable::Library(library.to_string()));
            continue;
        }
        let mut by_asset = HashMap::new();
        for (directory, uuid) in assets {
            by_asset.insert(
                uuid.to_string(),
                apple_photos_drawn(Path::new(library), directory, uuid).await,
            );
        }
        found.drawn.insert(library.to_string(), by_asset);
    }
    Ok(found)
}

/// The pictures Photos drew of one asset that are files.
async fn apple_photos_drawn(library: &Path, directory: &str, uuid: &str) -> Vec<Drawn> {
    let drawn = datalib_apple_photos_derivatives::drawn(library, directory, uuid);
    let shown = drawn.shown.iter().map(|p| (p.as_path(), true));
    let mut out = Vec::new();
    for (path, as_shown) in shown.chain([(drawn.small.as_path(), false)]) {
        if let Some(file) = file_at(path).await {
            out.push(Drawn::ApplePhotos { file, as_shown });
        }
    }
    out
}

async fn file_at(path: &Path) -> Option<OnDisk> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some(OnDisk {
        path: path.to_path_buf(),
        len: meta.len(),
        modified_ns,
    })
}
