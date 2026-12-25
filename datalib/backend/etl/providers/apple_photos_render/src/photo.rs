//! One asset as a photo: the `PhotoDoc` `photo-common` makes its node from.

use std::collections::{BTreeMap, BTreeSet};

use datalib_etl_organize::{Known, Row};
use datalib_etl_photo_common::rows::{id, is_set, number, said};
use datalib_etl_photo_common::{geo, time, PhotoDoc};
use datalib_handle::Handle;
use datalib_photo_schema::{
    Exposure, MediaKind, NormalizedPhoto, OffsetFrom, Original, Person, Pictures, Place, Rect,
};

use crate::filed::{self, album_path, Listed};
use crate::kinds::APPLE_PHOTOS_FOLDER;
use crate::organize::{ApplePhotos, KEYWORDS, PEOPLE};

/// `ZASSET.ZKIND` for a video; every other kind is a photo.
const VIDEO: i64 = 1;

/// The rows that are one photo's alone, and the `Z_PK`s of what it is filed
/// under.
pub struct Facts {
    pub asset: Row,
    pub attributes: Option<Row>,
    pub caption: Option<Row>,
    pub exif: Option<Row>,
    pub faces: Vec<Row>,
    pub keywords: BTreeSet<i64>,
    pub albums: BTreeSet<i64>,
}

/// None for an asset with no file.
pub fn doc(of: &ApplePhotos, facts: &Facts, known: &Known) -> Option<PhotoDoc> {
    let asset = &facts.asset;
    let file = said(asset, "ZFILENAME")?;
    let in_attributes = |column| said(facts.attributes.as_ref()?, column);
    let in_exif = |column| said(facts.exif.as_ref()?, column);
    let measured = |column| number(facts.exif.as_ref()?, column).filter(|n| *n > 0.0);
    let pixels = |column| {
        let n = id(facts.attributes.as_ref()?, column)?;
        u32::try_from(n).ok().filter(|n| *n > 0)
    };

    let offset = facts.attributes.as_ref();
    let offset = offset.and_then(|a| i32::try_from(id(a, "ZTIMEZONEOFFSET")?).ok());
    let created = number(asset, "ZDATECREATED");
    let captured_at = created.and_then(|t| match offset {
        Some(offset) => time::apple_seconds_at(t, offset),
        None => time::apple_seconds_utc(t),
    });
    let geo = Option::zip(number(asset, "ZLATITUDE"), number(asset, "ZLONGITUDE"));
    let geo = geo.and_then(|(lat, lng)| geo::geo(lat, lng));
    let video = id(asset, "ZKIND") == Some(VIDEO);

    let keywords = facts.keywords.iter();
    let keywords = keywords.filter_map(|pk| known.get(&KEYWORDS, &pk.to_string()));
    let keywords: Vec<Listed> = keywords.filter_map(filed::keyword).collect();
    let albums = facts.albums.iter().filter_map(|pk| album_path(known, *pk));
    let is_folder = |path: &[Listed]| path.last().is_some_and(|a| a.kind == APPLE_PHOTOS_FOLDER);
    let albums: Vec<Vec<Listed>> = albums.filter(|path| !is_folder(path)).collect();
    let people = people(asset, &facts.faces, known);

    let source = &of.source;
    let filed = albums
        .iter()
        .filter_map(|path| path.last())
        .map(|a| source.uuid("album", &a.uuid))
        .chain(keywords.iter().map(|k| source.uuid("keyword", &k.uuid)))
        .chain(people.iter().map(|(p, _)| source.uuid("person", &p.uuid)))
        .collect();

    let directory = asset.get("ZDIRECTORY").unwrap_or_default().to_string();
    let in_library = |library: &String| {
        let library = library.trim_end_matches('/');
        format!("{library}/originals/{directory}/{file}")
    };
    let photo = NormalizedPhoto {
        uuid: source.uuid(source.photo, asset.key()),
        source_id: source.source_id.clone(),
        kind: match video {
            true => MediaKind::Video,
            false => MediaKind::Photo,
        },
        title: in_attributes("ZTITLE"),
        headline: None,
        caption: facts
            .caption
            .as_ref()
            .and_then(|c| said(c, "ZLONGDESCRIPTION")),
        copyright: None,
        creator: None,
        offset_from: captured_at.as_ref().map(|_| match offset {
            Some(_) => OffsetFrom::Library,
            None => OffsetFrom::AssumedUtc,
        }),
        captured_at,
        edited_at_utc: number(asset, "ZMODIFICATIONDATE").and_then(time::apple_seconds_utc),
        camera: in_exif("ZCAMERAMODEL").or_else(|| in_exif("ZCAMERAMAKE")),
        lens: in_exif("ZLENSMODEL"),
        exposure: Exposure {
            iso: measured("ZISO"),
            shutter_seconds: measured("ZSHUTTERSPEED"),
            aperture: measured("ZAPERTURE"),
            focal_length_mm: measured("ZFOCALLENGTH"),
        },
        rating: None,
        pick: None,
        favorite: is_set(asset, "ZFAVORITE"),
        color_label: None,
        keywords: keywords.into_iter().map(|k| vec![k.name]).collect(),
        people: people
            .into_iter()
            .map(|(person, face)| Person {
                handle: Handle::apple_photos_person(&person.uuid),
                name: person.name,
                face,
            })
            .collect(),
        albums: Vec::new(),
        place: Place::default(),
        geo,
        h3: geo
            .map(|g| geo::h3_cells(g.latitude, g.longitude))
            .unwrap_or_default(),
        width: pixels("ZORIGINALWIDTH"),
        height: pixels("ZORIGINALHEIGHT"),
        duration_seconds: number(asset, "ZDURATION").filter(|d| video && *d > 0.0),
        file_name: in_attributes("ZORIGINALFILENAME").unwrap_or_else(|| file.clone()),
        folder: None,
        original: Original {
            absolute: of.library.as_ref().map(in_library),
            relative_to_catalog: None,
            shown: None,
        },
        pictures: Pictures::ApplePhotos {
            library: of.library.clone(),
            directory: directory.clone(),
            uuid: asset.key().to_string(),
        },
    };
    let names = |path: Vec<Listed>| path.into_iter().map(|a| a.name).collect();
    Some(PhotoDoc {
        photo,
        albums: albums.into_iter().map(names).collect(),
        upstream_id: asset.key().to_string(),
        within: source.library_uuid(),
        filed,
    })
}

/// The named people in a photo, each once, with the box round their face:
/// none where Photos found them by their body alone.
fn people(asset: &Row, faces: &[Row], known: &Known) -> Vec<(Listed, Option<Rect>)> {
    // The size of the picture Photos shows, which its faces are placed on.
    let shown = Option::zip(number(asset, "ZWIDTH"), number(asset, "ZHEIGHT"));
    let shown = shown.filter(|(w, h)| *w > 0.0 && *h > 0.0);
    let mut found: BTreeMap<i64, Option<Rect>> = BTreeMap::new();
    for face in faces {
        let Some(person) = id(face, "ZPERSONFORFACE") else {
            continue;
        };
        let part = |column| number(face, column);
        let rect = || {
            let center = (part("ZCENTERX")?, part("ZCENTERY")?);
            face_rect(center, part("ZSIZE")?, shown?)
        };
        let largest = found.entry(person).or_default();
        *largest = larger(*largest, rect());
    }
    let named = found.into_iter().filter_map(|(pk, face)| {
        let row = known.get(&PEOPLE, &pk.to_string())?;
        Some((filed::person(row)?, face))
    });
    named.collect()
}

/// The box round a face. Photos keeps its centre as shares of the picture
/// it shows, measured from the bottom left, and one size: the side of a
/// square, as a share of the picture's longer side. A person found by
/// their body alone has size 0.
fn face_rect((x, up): (f64, f64), size: f64, (width, height): (f64, f64)) -> Option<Rect> {
    if size <= 0.0 {
        return None;
    }
    let (y, half) = (1.0 - up, size * width.max(height) / 2.0);
    let share = |v: f64| v.clamp(0.0, 1.0);
    Some(Rect {
        left: share(x - half / width),
        top: share(y - half / height),
        right: share(x + half / width),
        bottom: share(y + half / height),
    })
}

/// The larger of two faces Photos gave one person in one photo: a second
/// is a reflection, or a picture of them on the wall.
fn larger(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    let area = |r: &Rect| (r.right - r.left) * (r.bottom - r.top);
    match (a, b) {
        (Some(a), Some(b)) => Some(if area(&b) > area(&a) { b } else { a }),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Photos measures from the bottom, and by the longer side, so a
    /// face's box is as many pixels wide as tall in either shape of
    /// picture; one at the edge stops there, and a body has none.
    #[test]
    fn a_face_is_a_square_placed_from_the_bottom_left() {
        let pixels = |center, (w, h): (f64, f64)| {
            let r = face_rect(center, 0.1, (w, h)).unwrap();
            [r.left * w, r.top * h, r.right * w, r.bottom * h].map(f64::round)
        };
        let high_on_the_left = (0.25, 0.75);
        assert_eq!(
            pixels(high_on_the_left, (6000.0, 4000.0)),
            [1200.0, 700.0, 1800.0, 1300.0]
        );
        assert_eq!(
            pixels(high_on_the_left, (4000.0, 6000.0)),
            [700.0, 1200.0, 1300.0, 1800.0]
        );
        assert_eq!(pixels((0.0, 1.0), (1000.0, 1000.0)), [0.0, 0.0, 50.0, 50.0]);
        assert_eq!(face_rect((0.5, 0.5), 0.0, (1000.0, 1000.0)), None);
    }
}
