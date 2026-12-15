//! One catalog image as a photo: the `PhotoDoc` `photo-common` makes its
//! document from, and when it was taken. Pure; the processor reads the
//! rows and emits what this returns.

use chrono::{NaiveDateTime, TimeZone, Utc};
use datalib_etl_photo_common::{PhotoDoc, PhotoSource};
use datalib_id::{IdNamespace, Identity};
use datalib_photo_schema::{
    shown::face_as_shown, Exposure, MediaKind, NormalizedPhoto, OffsetFrom, Original, Person,
    Pictures, Shown,
};
use datalib_schema::providers::Provider;
use datalib_time::{parse_strict, NamedZone};

use crate::read::ImageRow;
use crate::xmp::{self, XmpFields};

pub use datalib_etl_photo_common::Built;

/// Bump when what a photo's row or terms say changes.
/// v5: keyword, pictured, rating and collection terms; every collection
/// with members, the quick collection and publish collections included.
/// v6: a photo sits in its folder, and keywords, collections and folders
/// each hang under a place of their own in the catalog (tree.rs).
/// v7: a folder is keyed by its catalog id, which a rename or a move
///     inside Lightroom keeps, not by its path.
/// v8: every container is emitted once from the catalog's tables, empty
///     ones too, a person keyword under People and a smart collection
///     among the collections; a photo is filed under each person in it.
/// v9: a pick term, `up` for a picked photo and `down` for a rejected one.
/// v10: a photo read as UTC answers to `time_zone:unknown`, and is counted
///      in one warning on the source instead of carrying one of its own.
/// v11: a photo's node is of its row's kind and named as its row is.
/// v12: kinds in Title Case (`Lightroom Photo`).
/// v13: a photo says whether it is a favourite (`photo-common`).
/// v14: camera and lens terms, for `camera:` and `lens:`.
/// v15: no caption term: the caption is in the photo's document.
/// v16: a photo's original says how Lightroom turns and crops it, and a
/// face is placed on the cropped picture.
/// v17: a root folder is keyed by its own `AgLibraryFolder` row.
/// v18: an offset from `photoshop:DateCreated`, and one already in
///      `captureTime` named as `captureTime`'s.
/// v19: a `Z` is an offset only on `xmp:CreateDate`, a video's UTC date.
pub const RENDER_VERSION: u32 = 19;

pub const ENTITY_KIND: &str = "image";

pub const SOURCE: PhotoSource = PhotoSource {
    provider: Provider::Lightroom,
    label: "Lightroom",
    entity_kind: ENTITY_KIND,
    render_version: RENDER_VERSION,
};

pub struct Context<'a> {
    pub source_id: &'a str,
    pub catalog: Option<&'a str>,
    pub zone: Option<&'a NamedZone>,
}

pub fn uuid(source_id: &str, id_global: &str) -> String {
    Identity::mint(
        IdNamespace::Lightroom,
        source_id,
        None,
        ENTITY_KIND,
        id_global.to_string(),
        None,
    )
    .uuid
}

pub fn build(image: &ImageRow, ctx: &Context<'_>) -> Built {
    datalib_etl_photo_common::build(&SOURCE, doc(image, ctx))
}

pub fn doc(image: &ImageRow, ctx: &Context<'_>) -> PhotoDoc {
    let uuid = uuid(ctx.source_id, &image.id_global);
    let xmp = image
        .xmp
        .as_deref()
        .and_then(xmp::decompress)
        .map(|p| xmp::fields(&p))
        .unwrap_or_default();
    let capture = image
        .capture_time
        .as_deref()
        .and_then(|t| capture_time(t, &xmp, ctx.zone));
    let geo = image
        .gps
        .and_then(|(lat, lng)| datalib_etl_photo_common::geo::geo(lat, lng));
    let file_name = match &image.extension {
        Some(ext) => format!("{}.{ext}", image.base_name),
        None => image.base_name.clone(),
    };
    let in_folder =
        |root: &str| format!("{root}{}{file_name}", image.folder.as_deref().unwrap_or(""));
    let photo = NormalizedPhoto {
        uuid,
        source_id: ctx.source_id.to_string(),
        kind: if image.file_format.as_deref() == Some("VIDEO") {
            MediaKind::Video
        } else {
            MediaKind::Photo
        },
        title: xmp.title.clone(),
        headline: xmp.headline.clone(),
        caption: image.caption.clone(),
        copyright: image.copyright.clone(),
        creator: image.creator.clone(),
        captured_at: capture.as_ref().map(|c| c.at.clone()),
        offset_from: capture.as_ref().map(|c| c.from),
        edited_at_utc: image
            .touch_time
            .and_then(datalib_etl_photo_common::time::apple_seconds_utc),
        camera: image.camera.clone(),
        lens: image.lens.clone(),
        exposure: Exposure {
            iso: image.iso,
            shutter_seconds: image.shutter_apex.map(|a| round(2f64.powf(-a), 6)),
            aperture: image.aperture_apex.map(|a| round(2f64.powf(a / 2.0), 1)),
            focal_length_mm: image.focal_length,
        },
        rating: image.rating.filter(|r| *r > 0.0).map(|r| r as u8),
        pick: image.pick.map(|p| p as i8),
        favorite: false,
        color_label: image.color_label.clone(),
        keywords: image.keywords.clone(),
        people: people_as_shown(image),
        albums: Vec::new(),
        place: image.place.clone(),
        geo,
        h3: geo
            .map(|g| datalib_etl_photo_common::geo::h3_cells(g.latitude, g.longitude))
            .unwrap_or_default(),
        width: image.width.map(|w| w as u32),
        height: image.height.map(|h| h as u32),
        duration_seconds: image.duration.as_deref().and_then(|d| d.parse().ok()),
        file_name: match &image.copy_name {
            Some(copy) => format!("{file_name} ({copy})"),
            None => file_name.clone(),
        },
        folder: image.folder.clone(),
        original: Original {
            absolute: image.root_absolute.as_deref().map(in_folder),
            relative_to_catalog: image.root_relative.as_deref().map(in_folder),
            shown: shown(image),
        },
        pictures: Pictures::Lightroom {
            catalog: ctx.catalog.map(str::to_string),
            image_id_local: image.id_local,
            file_uuid: image.file_uuid.clone(),
        },
    };
    PhotoDoc {
        photo,
        albums: image.albums.clone(),
        upstream_id: image.id_global.clone(),
    }
}

/// How Lightroom shows the original: its turn, as its previews are
/// turned, where none is upright, and its crop. `None` for a turn this
/// does not know, so the file's own EXIF turns it.
fn shown(image: &ImageRow) -> Option<Shown> {
    let code = image.orientation.as_deref().unwrap_or("AB");
    Some(Shown {
        turn: datalib_lightroom_previews::exif_orientation(code)?,
        crop: image.crop,
    })
}

/// The people in a photo, each face placed on the picture as Lightroom
/// shows it. Lightroom keeps a face on the turned picture before the
/// crop, so a cropped photo's faces move with the crop; a face the crop
/// drops is kept as the person alone. An angled crop needs the stored
/// size, and a face is left unplaced without one.
fn people_as_shown(image: &ImageRow) -> Vec<Person> {
    let Some(shown) = shown(image).filter(|s| s.crop.is_some()) else {
        return image.people.clone();
    };
    let angled = shown.crop.is_some_and(|c| c.angle_degrees != 0.0);
    let stored = match (image.width, image.height) {
        (Some(w), Some(h)) => Some((w, h)),
        _ if !angled => Some((1.0, 1.0)),
        _ => None,
    };
    image
        .people
        .iter()
        .map(|person| Person {
            name: person.name.clone(),
            face: person
                .face
                .and_then(|face| face_as_shown(stored?, &shown, face).ok().flatten()),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub at: String,
    pub from: OffsetFrom,
}

/// When a photo was taken, with an offset: Lightroom's wall clock, which
/// the person may have edited, and the offset `captureTime` carries, else
/// the one the photo's XMP recorded, else the configured zone's, else UTC.
pub fn capture_time(capture: &str, xmp: &XmpFields, zone: Option<&NamedZone>) -> Option<Capture> {
    if parse_strict(capture).is_ok() {
        return Some(Capture {
            at: capture.to_string(),
            from: OffsetFrom::CaptureTime,
        });
    }
    let wall = civil(capture)?;
    let recorded = [
        (&xmp.date_time_original, OffsetFrom::DateTimeOriginal),
        (&xmp.date_created, OffsetFrom::DateCreated),
        (&xmp.create_date, OffsetFrom::CreateDate),
    ]
    .into_iter()
    .find_map(|(stamp, from)| {
        stamp
            .as_deref()
            .and_then(|s| offset_of(s, from))
            .map(|o| (o, from))
    });
    let (offset, from) = match (recorded, zone) {
        (Some(found), _) => found,
        (None, Some(zone)) => (zone_offset(zone, &wall), OffsetFrom::ConfiguredZone),
        (None, None) => ("+00:00".to_string(), OffsetFrom::AssumedUtc),
    };
    let at = format!("{capture}{offset}");
    parse_strict(&at).is_ok().then_some(Capture { at, from })
}

fn civil(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
        .ok()
}

/// The `+hh:mm` a stamp ends in. A `Z` is `+00:00` only on `xmp:CreateDate`,
/// where Lightroom puts a video's QuickTime date, UTC by that format; on
/// any other stamp it says the clock is unknown (INGEST.md §"What the render
/// makes of it today").
fn offset_of(stamp: &str, from: OffsetFrom) -> Option<String> {
    if stamp.ends_with('Z') {
        return (from == OffsetFrom::CreateDate).then(|| "+00:00".to_string());
    }
    let tail = stamp.get(stamp.len().checked_sub(6)?..)?;
    let b = tail.as_bytes();
    let shaped = (b[0] == b'+' || b[0] == b'-')
        && b[3] == b':'
        && [1, 2, 4, 5].iter().all(|&i| b[i].is_ascii_digit());
    shaped.then(|| tail.to_string())
}

/// The zone's offset at a wall-clock time: the earlier one in the hour
/// the clocks go back, and in the hour they skip, the one in force just
/// before it.
fn zone_offset(zone: &NamedZone, wall: &NaiveDateTime) -> String {
    use chrono::LocalResult;
    let at = match zone.from_local(wall) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t,
        LocalResult::None => zone.at(&Utc.from_utc_datetime(wall)),
    };
    at.format("%:z").to_string()
}

fn round(v: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (v * scale).round() / scale
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::search_terms::SearchTermKind;

    fn xmp(original: Option<&str>, create: Option<&str>) -> XmpFields {
        XmpFields {
            date_time_original: original.map(str::to_string),
            create_date: create.map(str::to_string),
            ..XmpFields::default()
        }
    }

    /// An IPTC date and time comes in with its offset kept only in
    /// `photoshop:DateCreated` (INGEST.md §"The offset", RESULTS.md F07);
    /// that offset is the photo's, before a video's `xmp:CreateDate`.
    #[test]
    fn the_offset_of_an_iptc_date_created_is_read() {
        let iptc = XmpFields {
            date_time_original: Some("2364-03-02T07:59:12".into()),
            date_created: Some("2364-03-02T07:59:12-08:00".into()),
            create_date: Some("2364-03-02T15:59:12Z".into()),
            ..XmpFields::default()
        };
        assert_eq!(
            capture_time("2364-03-02T07:59:12", &iptc, None),
            Some(Capture {
                at: "2364-03-02T07:59:12-08:00".into(),
                from: OffsetFrom::DateCreated
            })
        );
    }

    /// A date typed in with no time, as on a scan, can reach the XMP as
    /// `photoshop:DateCreated` ending in `Z`: no clock, not UTC. It was read
    /// as `+00:00`, over the configured zone; a video's QuickTime
    /// `xmp:CreateDate`, whose `Z` is UTC, still is.
    #[test]
    fn a_z_is_utc_only_on_a_videos_create_date() {
        let pacific = NamedZone::get("America/Los_Angeles").unwrap();
        let scan = XmpFields {
            date_time_original: Some("2364-03-02T00:00:00".into()),
            date_created: Some("2364-03-02T00:00:00Z".into()),
            ..XmpFields::default()
        };
        assert_eq!(
            capture_time("2364-03-02T00:00:00", &scan, Some(&pacific)),
            Some(Capture {
                at: "2364-03-02T00:00:00-08:00".into(),
                from: OffsetFrom::ConfiguredZone
            })
        );
        assert_eq!(
            capture_time("2364-03-02T00:00:00", &scan, None),
            Some(Capture {
                at: "2364-03-02T00:00:00+00:00".into(),
                from: OffsetFrom::AssumedUtc
            })
        );
        let original_z = xmp(Some("2364-03-02T00:00:00Z"), None);
        assert_eq!(
            capture_time("2364-03-02T00:00:00", &original_z, Some(&pacific)).map(|c| c.from),
            Some(OffsetFrom::ConfiguredZone)
        );
        let then_create = XmpFields {
            create_date: Some("2364-03-02T00:00:00+01:00".into()),
            ..scan.clone()
        };
        assert_eq!(
            capture_time("2364-03-02T00:00:00", &then_create, Some(&pacific)),
            Some(Capture {
                at: "2364-03-02T00:00:00+01:00".into(),
                from: OffsetFrom::CreateDate
            })
        );
        let video = xmp(None, Some("2364-03-02T15:59:12Z"));
        let edited_video = xmp(
            Some("2364-03-02T16:59:12.000"),
            Some("2364-03-02T15:59:12Z"),
        );
        for (wall, video) in [
            ("2364-03-02T15:59:12", &video),
            ("2364-03-02T16:59:12.000", &edited_video),
        ] {
            assert_eq!(
                capture_time(wall, video, Some(&pacific)),
                Some(Capture {
                    at: format!("{wall}+00:00"),
                    from: OffsetFrom::CreateDate
                })
            );
        }
    }

    /// An offset Lightroom wrote into `captureTime` came from a modify date
    /// or the import (INGEST.md §"The offset"), so the photo says it came
    /// from `captureTime`, not from the capture time the camera recorded.
    #[test]
    fn an_offset_in_capture_time_is_named_as_capture_times() {
        let recorded = xmp(Some("2364-03-02T07:59:12-08:00"), None);
        assert_eq!(
            capture_time("2364-03-02T07:59:12+01:00", &recorded, None),
            Some(Capture {
                at: "2364-03-02T07:59:12+01:00".into(),
                from: OffsetFrom::CaptureTime
            })
        );
    }

    /// A face on a cropped photo is placed on the cropped picture, as the
    /// card draws it over the picture; one the crop drops leaves the
    /// person alone; and an angled crop with no stored size places none.
    #[test]
    fn faces_are_placed_on_the_cropped_picture() {
        let person = |left, right| Person {
            name: "Deanna Troi".into(),
            face: Some(datalib_photo_schema::Rect {
                left,
                top: 0.2,
                right,
                bottom: 0.4,
            }),
        };
        let crop = |angle_degrees| {
            Some(datalib_photo_schema::Crop {
                left: 0.5,
                top: 0.0,
                right: 1.0,
                bottom: 1.0,
                angle_degrees,
            })
        };
        let image = ImageRow {
            people: vec![person(0.6, 0.8), person(0.1, 0.3)],
            crop: crop(0.0),
            ..ImageRow::default()
        };
        let placed = people_as_shown(&image);
        let face = placed[0].face.expect("a face the crop keeps");
        assert!((face.left - 0.2).abs() < 1e-9 && (face.right - 0.6).abs() < 1e-9);
        assert_eq!(placed[1].face, None, "a face the crop drops");
        assert_eq!(placed[1].name, "Deanna Troi");

        let angled = ImageRow {
            crop: crop(2.0),
            ..image
        };
        assert_eq!(people_as_shown(&angled)[0].face, None, "no stored size");
    }

    /// An image's keywords, people, rating and collections reach the
    /// terms `photo-common` makes: `keyword:`, `with:`/`pictured:`,
    /// `rating:` and `collection:` each read a kind of their own, and
    /// `label:` still finds all but the rating.
    #[test]
    fn a_photo_answers_to_its_keywords_people_rating_and_collections() {
        let image = ImageRow {
            id_global: "G1".into(),
            base_name: "away-team.jpg".into(),
            rating: Some(4.0),
            keywords: vec![vec!["Places".into(), "Risa".into()]],
            people: vec![datalib_photo_schema::Person {
                name: "Deanna Troi".into(),
                face: None,
            }],
            albums: vec![
                vec!["Shore leave".into(), "Risa".into()],
                vec!["Quick Collection".into()],
            ],
            ..ImageRow::default()
        };
        let ctx = Context {
            source_id: "lr",
            catalog: None,
            zone: None,
        };
        let built = build(&image, &ctx);
        assert_eq!(
            built.photo.albums,
            ["Shore leave › Risa", "Quick Collection"]
        );
        let terms = datalib_etl_photo_common::terms(&doc(&image, &ctx));
        let of = |kind: SearchTermKind| -> Vec<&str> {
            let mut v: Vec<&str> = terms
                .iter()
                .filter(|t| t.kind == kind)
                .map(|t| t.value.as_str())
                .collect();
            v.sort();
            v.dedup();
            v
        };
        assert_eq!(of(SearchTermKind::Keyword), ["Places", "Risa"]);
        assert_eq!(of(SearchTermKind::Pictured), ["Deanna Troi"]);
        assert_eq!(of(SearchTermKind::Rating), ["4"]);
        assert_eq!(
            of(SearchTermKind::Collection),
            [
                "Quick Collection",
                "Risa",
                "Shore leave",
                "Shore leave › Risa"
            ]
        );
        assert_eq!(
            of(SearchTermKind::Label),
            [
                "Deanna Troi",
                "Places",
                "Quick Collection",
                "Risa",
                "Shore leave › Risa"
            ]
        );
    }

    /// The photo's own offset wins over the configured zone, the wall
    /// clock stays Lightroom's (which the person may have edited), and a
    /// photo with neither is read as UTC and says so.
    #[test]
    fn the_offset_comes_from_the_photo_then_the_config_then_utc() {
        let berlin = NamedZone::get("Europe/Berlin").unwrap();
        let wall = "2364-03-02T07:59:12";
        let recorded = xmp(
            Some("2364-03-02T07:59:00-08:00"),
            Some("2364-03-02T09:00:00+01:00"),
        );
        assert_eq!(
            capture_time(wall, &recorded, Some(&berlin)),
            Some(Capture {
                at: "2364-03-02T07:59:12-08:00".into(),
                from: OffsetFrom::DateTimeOriginal
            })
        );
        let only_create = xmp(
            Some("2364-03-02T07:59:12.72"),
            Some("2364-03-02T07:59:12+01:00"),
        );
        assert_eq!(
            capture_time("2364-03-02T07:59:12.72", &only_create, None).map(|c| c.from),
            Some(OffsetFrom::CreateDate)
        );
        assert_eq!(
            capture_time("2025-07-01T12:00:00", &XmpFields::default(), Some(&berlin)),
            Some(Capture {
                at: "2025-07-01T12:00:00+02:00".into(),
                from: OffsetFrom::ConfiguredZone
            })
        );
        assert_eq!(
            capture_time(wall, &XmpFields::default(), None),
            Some(Capture {
                at: "2364-03-02T07:59:12+00:00".into(),
                from: OffsetFrom::AssumedUtc
            })
        );
        assert_eq!(
            capture_time("not a time", &XmpFields::default(), None),
            None
        );
    }

    /// A photo read as UTC answers to `time_zone:unknown`, and one whose
    /// offset came from anywhere else does not.
    #[test]
    fn a_photo_read_as_utc_answers_to_an_unknown_time_zone() {
        let zone_terms = |captured: &str| {
            let image = ImageRow {
                id_global: "G1".into(),
                capture_time: Some(captured.into()),
                ..ImageRow::default()
            };
            let ctx = Context {
                source_id: "lr",
                catalog: None,
                zone: None,
            };
            assert!(build(&image, &ctx).problems.is_empty());
            datalib_etl_photo_common::terms(&doc(&image, &ctx))
                .into_iter()
                .filter(|t| t.kind == SearchTermKind::TimeZone)
                .map(|t| t.value)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            zone_terms("2364-03-14T06:00:00"),
            [datalib_etl_photo_common::problems::UNKNOWN_TIME_ZONE]
        );
        assert_eq!(
            zone_terms("2364-03-14T06:00:00-07:00"),
            Vec::<String>::new()
        );
    }
}
