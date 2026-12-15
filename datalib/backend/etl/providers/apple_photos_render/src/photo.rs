//! One asset as a photo: the `PhotoDoc` `photo-common` makes its document
//! from. Pure; the processor reads the rows and emits what this returns.

use datalib_etl_photo_common::{geo, time, PhotoDoc, PhotoSource};
use datalib_id::{IdNamespace, Identity};
use datalib_photo_schema::{
    Exposure, MediaKind, NormalizedPhoto, OffsetFrom, Original, Person, Pictures, Place,
};
use datalib_schema::providers::Provider;

use crate::read::{AssetRow, Library};

pub use datalib_etl_photo_common::Built;

/// Bump when what a photo's row or terms say changes.
/// v2: camera and lens terms, for `camera:` and `lens:`.
/// v3: no caption term: the caption is in the photo's document.
/// v4: each photo is a render unit of its own, keyed by its `ZUUID`, and
///     the containers one more.
pub const RENDER_VERSION: u32 = 4;

pub const ENTITY_KIND: &str = "asset";

pub const SOURCE: PhotoSource = PhotoSource {
    provider: Provider::ApplePhotos,
    label: "Apple Photos",
    entity_kind: ENTITY_KIND,
    render_version: RENDER_VERSION,
    no_time_zone: " in the library",
};

pub struct Context<'a> {
    pub source_id: &'a str,
    /// The `.photoslibrary` bundle, where one was configured.
    pub library: Option<&'a str>,
}

/// An asset, a keyword, an album or a person, by the `ZUUID` Photos mints
/// for it (`ZPERSONUUID` for a person).
pub fn uuid(source_id: &str, kind: &'static str, zuuid: &str) -> String {
    Identity::mint(
        IdNamespace::ApplePhotos,
        source_id,
        None,
        kind,
        zuuid.to_string(),
        None,
    )
    .uuid
}

pub fn build(asset: &AssetRow, library: &Library, ctx: &Context<'_>) -> Built {
    datalib_etl_photo_common::build(&SOURCE, doc(asset, library, ctx))
}

pub fn doc(asset: &AssetRow, library: &Library, ctx: &Context<'_>) -> PhotoDoc {
    let (captured_at, offset_from) = match (asset.created, asset.time_zone_offset) {
        (Some(t), Some(offset)) => (time::apple_seconds_at(t, offset), OffsetFrom::Library),
        (Some(t), None) => (time::apple_seconds_utc(t), OffsetFrom::AssumedUtc),
        (None, _) => (None, OffsetFrom::AssumedUtc),
    };
    let geo = match (asset.latitude, asset.longitude) {
        (Some(lat), Some(lng)) => geo::geo(lat, lng),
        _ => None,
    };
    let in_library = |library: &str| {
        format!(
            "{}/originals/{}/{}",
            library.trim_end_matches('/'),
            asset.directory,
            asset.file_name
        )
    };
    let photo = NormalizedPhoto {
        uuid: uuid(ctx.source_id, ENTITY_KIND, &asset.uuid),
        source_id: ctx.source_id.to_string(),
        kind: if asset.video {
            MediaKind::Video
        } else {
            MediaKind::Photo
        },
        title: asset.title.clone(),
        headline: None,
        caption: asset.caption.clone(),
        copyright: None,
        creator: None,
        offset_from: captured_at.as_ref().map(|_| offset_from),
        captured_at,
        edited_at_utc: asset.modified.and_then(time::apple_seconds_utc),
        camera: asset.camera_model.clone().or(asset.camera_make.clone()),
        lens: asset.lens.clone(),
        exposure: Exposure {
            iso: asset.iso,
            shutter_seconds: asset.shutter_seconds,
            aperture: asset.aperture,
            focal_length_mm: asset.focal_length_mm,
        },
        rating: None,
        pick: None,
        favorite: asset.favorite,
        color_label: None,
        keywords: asset
            .keywords
            .iter()
            .filter_map(|k| library.keywords.get(k))
            .map(|k| vec![k.title.clone()])
            .collect(),
        people: asset
            .people
            .iter()
            .filter_map(|p| library.people.get(p))
            .map(|p| Person {
                name: p.name.clone(),
                face: None,
            })
            .collect(),
        albums: Vec::new(),
        place: Place::default(),
        geo,
        h3: geo
            .map(|g| geo::h3_cells(g.latitude, g.longitude))
            .unwrap_or_default(),
        width: asset.width,
        height: asset.height,
        duration_seconds: asset.duration,
        file_name: asset
            .original_file_name
            .clone()
            .unwrap_or_else(|| asset.file_name.clone()),
        folder: None,
        original: Original {
            absolute: ctx.library.map(in_library),
            relative_to_catalog: None,
            shown: None,
        },
        pictures: Pictures::ApplePhotos {
            library: ctx.library.map(str::to_string),
            directory: asset.directory.clone(),
            uuid: asset.uuid.clone(),
        },
    };
    PhotoDoc {
        photo,
        albums: asset
            .albums
            .iter()
            .filter_map(|a| crate::tree::album_path(library, *a))
            .map(|path| path.iter().filter_map(|a| a.title.clone()).collect())
            .collect(),
        upstream_id: asset.uuid.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::{album_kind, Album, Keyword, Person as PersonRow};
    use datalib_schema::search_terms::SearchTermKind;

    const CTX: Context<'static> = Context {
        source_id: "photos",
        library: Some("/Users/picard/Pictures/Enterprise.photoslibrary"),
    };

    fn library() -> Library {
        let album = |kind, parent, title: Option<&str>| Album {
            uuid: format!("A-{kind}-{title:?}"),
            kind,
            title: title.map(String::from),
            parent,
        };
        Library {
            albums: [
                (50, album(album_kind::TOP, None, None)),
                (51, album(album_kind::ALBUM, Some(50), Some("Bridge crew"))),
                (53, album(album_kind::FOLDER, Some(50), Some("Off duty"))),
                (52, album(album_kind::ALBUM, Some(53), Some("Ten Forward"))),
            ]
            .into(),
            keywords: [(
                401,
                Keyword {
                    uuid: "K".into(),
                    title: "Bridge".into(),
                },
            )]
            .into(),
            people: [(
                81,
                PersonRow {
                    uuid: "P".into(),
                    name: "Jean-Luc Picard".into(),
                },
            )]
            .into(),
            ..Library::default()
        }
    }

    fn asset() -> AssetRow {
        AssetRow {
            z_pk: 1,
            uuid: "1A2B3C4D-0001-4000-8000-000000000001".into(),
            favorite: true,
            created: Some(0.0),
            time_zone_offset: Some(-25200),
            latitude: Some(-180.0),
            longitude: Some(-180.0),
            directory: "1".into(),
            file_name: "1A2B3C4D-0001-4000-8000-000000000001.jpeg".into(),
            original_file_name: Some("IMG_0011.jpeg".into()),
            title: Some("Picard, ready room".into()),
            keywords: vec![401],
            albums: vec![51, 52],
            people: vec![81],
            ..AssetRow::default()
        }
    }

    /// The time is on the clock Photos recorded beside it; a nested album
    /// is named by its folders' path; the original and the pictures are
    /// found in the configured bundle; no location is no fix.
    #[test]
    fn an_asset_becomes_a_photo() {
        let d = doc(&asset(), &library(), &CTX);
        let p = &d.photo;
        assert_eq!(p.captured_at.as_deref(), Some("2000-12-31T17:00:00-07:00"));
        assert_eq!(p.offset_from, Some(OffsetFrom::Library));
        assert!(p.favorite);
        assert_eq!(p.geo, None);
        assert_eq!(p.file_name, "IMG_0011.jpeg");
        assert_eq!(
            d.albums,
            vec![
                vec!["Bridge crew".to_string()],
                vec!["Off duty".into(), "Ten Forward".into()]
            ]
        );
        assert_eq!(
            p.original.absolute.as_deref(),
            Some(
                "/Users/picard/Pictures/Enterprise.photoslibrary/originals/1/\
                 1A2B3C4D-0001-4000-8000-000000000001.jpeg"
            )
        );
        assert_eq!(p.keywords, vec![vec!["Bridge".to_string()]]);
        assert_eq!(p.people[0].name, "Jean-Luc Picard");
        assert_eq!(d.upstream_id, "1A2B3C4D-0001-4000-8000-000000000001");
    }

    /// A photo with no recorded zone is read as UTC and answers to
    /// `time_zone:unknown`; one with a zone does not.
    #[test]
    fn a_photo_with_no_zone_is_read_as_utc() {
        let zone_terms = |offset| {
            let a = AssetRow {
                time_zone_offset: offset,
                ..asset()
            };
            let d = doc(&a, &library(), &CTX);
            let at = d.photo.captured_at.clone();
            let terms: Vec<String> = datalib_etl_photo_common::terms(&d)
                .into_iter()
                .filter(|t| t.kind == SearchTermKind::TimeZone)
                .map(|t| t.value)
                .collect();
            (at, terms)
        };
        assert_eq!(
            zone_terms(None),
            (
                Some("2001-01-01T00:00:00+00:00".to_string()),
                vec!["unknown".to_string()]
            )
        );
        assert!(zone_terms(Some(3600)).1.is_empty());
    }

    /// With no library configured the photo is still listed; it just
    /// names no file to draw it from.
    #[test]
    fn with_no_library_the_photo_names_no_file() {
        let ctx = Context {
            library: None,
            ..CTX
        };
        let d = doc(&asset(), &library(), &ctx);
        assert_eq!(d.photo.original.absolute, None);
        assert!(matches!(
            d.photo.pictures,
            Pictures::ApplePhotos { library: None, .. }
        ));
    }
}
