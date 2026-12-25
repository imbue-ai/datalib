//! One catalog image as a photo: the `PhotoDoc` `photo-common` makes its
//! node from, and when it was taken.

use std::collections::BTreeSet;

use datalib_etl_organize::{Known, Row, Table};
use datalib_etl_photo_common::rows::{id, is_set, number, said};
use datalib_etl_photo_common::{geo, time, PhotoDoc, PhotoSource};
use datalib_photo_schema::{
    shown::face_as_shown, Crop, Exposure, MediaKind, NormalizedPhoto, OffsetFrom, Original, Person,
    Pictures, Place, Rect, Shown,
};
use datalib_time::{parse_strict, NamedZone};
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, Offset};

use crate::kinds;
use crate::organize::{CAMERAS, CITIES, COUNTRIES, CREATORS, KEYWORDS, LENSES, LOCATIONS, STATES};
use crate::trees::{Listed, Tree, KEYWORD_TREE};
use crate::xmp::XmpFields;

/// The rows that are one photo's alone, where its file is, and what it is
/// filed under.
pub struct Facts {
    pub image: Row,
    pub file: Row,
    pub folder: Option<Folder>,
    pub iptc: Option<Row>,
    pub exif: Option<Row>,
    pub place: Option<Row>,
    pub video: Option<Row>,
    pub develop: Option<Row>,
    pub xmp: XmpFields,
    /// Each face, and whom it is or might be.
    pub faces: Vec<(Row, Vec<Row>)>,
    pub filed: Vec<(&'static Tree, BTreeSet<i64>)>,
    /// Where the catalog is.
    pub catalog: Option<String>,
}

pub struct Folder {
    pub path: String,
    pub root: Option<Root>,
}

pub struct Root {
    /// The node of the photo's folder in it.
    pub folder: String,
    pub absolute: String,
    pub relative: Option<String>,
}

pub fn doc(
    source: &PhotoSource,
    zone: Option<&NamedZone>,
    facts: &Facts,
    known: &Known,
) -> PhotoDoc {
    let Facts {
        image, file, xmp, ..
    } = facts;
    let exif = |column| number(facts.exif.as_ref()?, column);
    let iptc = |column| said(facts.iptc.as_ref()?, column);
    // A value the row names, which Lightroom keeps once.
    let kept = |row: &Option<Row>, column, values: &'static Table| {
        let id = id(row.as_ref()?, column)?;
        said(known.get(values, &id.to_string())?, "value")
    };

    let capture = said(image, "captureTime").and_then(|t| capture_time(&t, xmp, zone));
    let geo = exif("hasGPS").filter(|n| *n == 1.0).and_then(|_| {
        let (latitude, longitude) = (exif("gpsLatitude")?, exif("gpsLongitude")?);
        geo::geo(latitude, longitude)
    });
    let size = Option::zip(number(image, "fileWidth"), number(image, "fileHeight"));
    let shown = shown(image, facts.develop.as_ref());

    let base = file.get("baseName").unwrap_or_default();
    let file_name = match said(file, "extension") {
        Some(extension) => format!("{base}.{extension}"),
        None => base.to_string(),
    };
    let folder = facts.folder.as_ref();
    let root = folder.and_then(|f| f.root.as_ref());
    let path = folder.map(|f| f.path.as_str()).unwrap_or_default();
    let in_folder = |root: &String| format!("{root}{path}{file_name}");

    let mut filed = Filed::default();
    for (face, named) in &facts.faces {
        let confirmed =
            |row: &&Row| number(row, "userPick") == Some(1.0) && !is_set(row, "userReject");
        for tag in named
            .iter()
            .filter(confirmed)
            .filter_map(|row| id(row, "tag"))
        {
            if let Some(person) = KEYWORD_TREE
                .path(known, tag)
                .and_then(|mut path| path.pop())
            {
                filed.people.push((person, corners(face)));
            }
        }
    }
    for (tree, entries) in &facts.filed {
        for path in entries.iter().filter_map(|id| tree.path(known, *id)) {
            filed.under(source, tree, path);
        }
    }
    let Filed {
        people,
        mut keywords,
        mut albums,
        mut places,
    } = filed;
    keywords.sort();
    keywords.dedup();
    albums.sort();
    albums.dedup();
    let person = |p: &Listed| source.uuid(KEYWORDS.name, p.id.to_string());
    places.extend(people.iter().map(|(p, _)| person(p)));
    // Someone with two faces in it is filed once.
    places.sort();
    places.dedup();

    let photo = NormalizedPhoto {
        uuid: source.uuid(source.photo, image.key()),
        source_id: source.source_id.clone(),
        kind: match image.get("fileFormat") {
            Some("VIDEO") => MediaKind::Video,
            _ => MediaKind::Photo,
        },
        title: xmp.title.clone(),
        headline: xmp.headline.clone(),
        caption: iptc("caption"),
        copyright: iptc("copyright"),
        creator: kept(&facts.place, "creatorRef", &CREATORS),
        captured_at: capture.as_ref().map(|c| c.at.clone()),
        offset_from: capture.as_ref().map(|c| c.from),
        edited_at_utc: number(image, "touchTime").and_then(time::apple_seconds_utc),
        camera: kept(&facts.exif, "cameraModelRef", &CAMERAS),
        lens: kept(&facts.exif, "lensRef", &LENSES),
        exposure: Exposure {
            iso: exif("isoSpeedRating"),
            // Lightroom keeps these two as APEX values.
            shutter_seconds: exif("shutterSpeed").map(|a| round(2f64.powf(-a), 6)),
            aperture: exif("aperture").map(|a| round(2f64.powf(a / 2.0), 1)),
            focal_length_mm: exif("focalLength"),
        },
        rating: number(image, "rating")
            .filter(|r| *r > 0.0)
            .map(|r| r as u8),
        pick: number(image, "pick").map(|p| p as i8),
        favorite: false,
        color_label: said(image, "colorLabels"),
        keywords,
        people: as_shown(people, shown.as_ref(), size),
        albums: Vec::new(),
        place: Place {
            location: kept(&facts.place, "locationRef", &LOCATIONS),
            city: kept(&facts.place, "cityRef", &CITIES),
            state: kept(&facts.place, "stateRef", &STATES),
            country: kept(&facts.place, "countryRef", &COUNTRIES),
        },
        geo,
        h3: geo
            .map(|g| geo::h3_cells(g.latitude, g.longitude))
            .unwrap_or_default(),
        width: number(image, "fileWidth").map(|w| w as u32),
        height: number(image, "fileHeight").map(|h| h as u32),
        duration_seconds: facts.video.as_ref().and_then(|v| number(v, "duration")),
        file_name: match said(image, "copyName") {
            Some(copy) => format!("{file_name} ({copy})"),
            None => file_name.clone(),
        },
        folder: Some(path.to_string()).filter(|path| !path.is_empty()),
        original: Original {
            absolute: root.map(|r| in_folder(&r.absolute)),
            relative_to_catalog: root.and_then(|r| r.relative.as_ref()).map(in_folder),
            shown,
        },
        pictures: Pictures::Lightroom {
            catalog: facts.catalog.clone(),
            image_id_local: id(image, "id_local").unwrap_or_default(),
            file_uuid: file.get("id_global").unwrap_or_default().to_string(),
        },
    };
    PhotoDoc {
        photo,
        albums,
        upstream_id: image.key().to_string(),
        within: root.map_or_else(|| source.library_uuid(), |r| r.folder.clone()),
        filed: places,
    }
}

/// What a photo is filed under, as its page and its node say it.
#[derive(Default)]
struct Filed {
    people: Vec<(Listed, Option<Rect>)>,
    keywords: Vec<Vec<String>>,
    albums: Vec<Vec<String>>,
    /// Each keyword and collection, by uuid.
    places: Vec<String>,
}

impl Filed {
    /// The last of `path`, an entry of `tree`: a person once, though they
    /// have a face in it too, and never a smart collection, which holds
    /// nothing.
    fn under(&mut self, source: &PhotoSource, tree: &Tree, mut path: Vec<Listed>) {
        let Some(it) = path.pop() else { return };
        if it.kind == kinds::LIGHTROOM_PERSON {
            if !self.people.iter().any(|(p, _)| p.id == it.id) {
                self.people.push((it, None));
            }
            return;
        }
        if it.kind == kinds::LIGHTROOM_SMART_COLLECTION {
            return;
        }
        self.places
            .push(source.uuid(tree.table.name, it.id.to_string()));
        let is_keyword = it.kind == kinds::LIGHTROOM_KEYWORD;
        let names = path.into_iter().chain([it]).map(|at| at.name).collect();
        match is_keyword {
            true => self.keywords.push(names),
            false => self.albums.push(names),
        }
    }
}

fn corners(face: &Row) -> Option<Rect> {
    Some(Rect {
        left: number(face, "tl_x")?,
        top: number(face, "tl_y")?,
        right: number(face, "br_x")?,
        bottom: number(face, "br_y")?,
    })
}

/// How Lightroom shows the original: its turn, as its previews are
/// turned, where none is upright, and its crop. `None` for a turn this
/// does not know, so the file's own EXIF turns it.
fn shown(image: &Row, develop: Option<&Row>) -> Option<Shown> {
    let code = said(image, "orientation");
    let code = code.as_deref().unwrap_or("AB");
    Some(Shown {
        turn: datalib_lightroom_previews::exif_orientation(code)?,
        crop: develop.and_then(|row| crop_of(row.get("text")?)),
    })
}

/// The people in a photo, each face placed on the picture as Lightroom
/// shows it. Lightroom keeps a face on the turned picture before the
/// crop, so a cropped photo's faces move with the crop; a face the crop
/// drops is kept as the person alone. An angled crop needs the stored
/// size, and a face is left unplaced without one.
fn as_shown(
    people: Vec<(Listed, Option<Rect>)>,
    shown: Option<&Shown>,
    size: Option<(f64, f64)>,
) -> Vec<Person> {
    let cropped = shown.and_then(|shown| Some((shown, shown.crop?)));
    let placed = |face: Rect| {
        let Some((shown, crop)) = cropped else {
            return Some(face);
        };
        let any = (crop.angle_degrees == 0.0).then_some((1.0, 1.0));
        face_as_shown(size.or(any)?, shown, face).ok().flatten()
    };
    let people = people.into_iter();
    let people = people.map(|(person, face)| Person {
        name: person.name,
        handle: person.handle,
        face: face.and_then(placed),
    });
    people.collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Capture {
    at: String,
    from: OffsetFrom,
}

/// When a photo was taken, with an offset: Lightroom's wall clock, which
/// the person may have edited, and the offset `captureTime` carries, else
/// the one the photo's XMP recorded, else the configured zone's, else UTC.
fn capture_time(capture: &str, xmp: &XmpFields, zone: Option<&NamedZone>) -> Option<Capture> {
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

fn civil(s: &str) -> Option<DateTime> {
    DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", s)
        .or_else(|_| DateTime::strptime("%Y-%m-%dT%H:%M:%S", s))
        .ok()
}

/// The `+hh:mm` a stamp ends in. A `Z` is `+00:00` only on `xmp:CreateDate`,
/// where Lightroom puts a video's QuickTime date, UTC by that format; on
/// any other stamp it says the clock is unknown (TRANSLATE.md §"The time a
/// photo was taken").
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
fn zone_offset(zone: &NamedZone, wall: &DateTime) -> String {
    let offset = match zone.from_local(*wall).offset() {
        AmbiguousOffset::Unambiguous { offset } | AmbiguousOffset::Fold { before: offset, .. } => {
            offset
        }
        AmbiguousOffset::Gap { .. } => Offset::UTC
            .to_timestamp(*wall)
            .map_or(Offset::UTC, |at| zone.offset_at(at)),
    };
    datalib_time::offset_rfc3339(offset)
}

fn round(v: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (v * scale).round() / scale
}

/// The crop in a photo's develop settings, the Lua table Lightroom keeps
/// them in (`s = { … CropLeft = 0.19, … }`, one setting a line); `None`
/// when it keeps every pixel unturned. Lightroom leaves out an edge at
/// its default (`CropTop` at 0, `CropRight` at 1), so a missing one is
/// that.
fn crop_of(settings: &str) -> Option<Crop> {
    let value = |name: &str, default: f64| -> f64 {
        settings
            .lines()
            .find_map(|line| {
                let (key, value) = line.trim().split_once(" = ")?;
                (key == name).then(|| value.trim_end_matches(',').parse().ok())?
            })
            .unwrap_or(default)
    };
    let crop = Crop {
        left: value("CropLeft", 0.0),
        top: value("CropTop", 0.0),
        right: value("CropRight", 1.0),
        bottom: value("CropBottom", 1.0),
        angle_degrees: value("CropAngle", 0.0),
    };
    let whole = Crop {
        left: 0.0,
        top: 0.0,
        right: 1.0,
        bottom: 1.0,
        angle_degrees: 0.0,
    };
    (crop != whole).then_some(crop)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let troi = |left, right| {
            let person = Listed {
                id: 209,
                kind: kinds::LIGHTROOM_PERSON,
                name: "Deanna Troi".into(),
                handle: None,
            };
            let face = Rect {
                left,
                top: 0.2,
                right,
                bottom: 0.4,
            };
            (person, Some(face))
        };
        let shown = |angle_degrees| Shown {
            turn: datalib_lightroom_previews::exif_orientation("AB").unwrap(),
            crop: Some(Crop {
                left: 0.5,
                top: 0.0,
                right: 1.0,
                bottom: 1.0,
                angle_degrees,
            }),
        };
        let placed = as_shown(
            vec![troi(0.6, 0.8), troi(0.1, 0.3)],
            Some(&shown(0.0)),
            None,
        );
        let face = placed[0].face.expect("a face the crop keeps");
        assert!((face.left - 0.2).abs() < 1e-9 && (face.right - 0.6).abs() < 1e-9);
        assert_eq!(placed[1].face, None, "a face the crop drops");
        assert_eq!(placed[1].name, "Deanna Troi");
        let angled = as_shown(vec![troi(0.6, 0.8)], Some(&shown(2.0)), None);
        assert_eq!(angled[0].face, None, "no stored size");
    }

    /// A real catalog's settings leave out an edge at its default: this
    /// crop's top is 0 and its bottom 1. Settings with no crop, or the
    /// whole picture, keep every pixel.
    #[test]
    fn a_crop_is_read_with_its_missing_edges_at_their_defaults() {
        let settings = "s = { AILook = {  },\n\tCropLeft = 0.191265,\n\tCropRight = 0.804775,\n\tExposure2012 = 0.35,\n}\n";
        assert_eq!(
            crop_of(settings),
            Some(Crop {
                left: 0.191265,
                top: 0.0,
                right: 0.804775,
                bottom: 1.0,
                angle_degrees: 0.0,
            })
        );
        assert_eq!(
            crop_of("s = { AILook = {  },\n\tExposure2012 = 0.35,\n}\n"),
            None
        );
        assert_eq!(
            crop_of("s = {\n\tCropAngle = 0,\n\tCropBottom = 1,\n\tCropLeft = 0,\n}\n"),
            None
        );
        assert_eq!(
            crop_of("s = {\n\tCropAngle = -2.5,\n}\n").map(|c| c.angle_degrees),
            Some(-2.5),
            "a straightened picture with no crop is a crop"
        );
    }

    /// A zone's offset before 1900 has seconds (Berlin's `+00:53:28`),
    /// which an RFC 3339 stamp cannot carry; it is written to the minute.
    #[test]
    fn a_configured_zone_s_old_offset_is_written_to_the_minute() {
        let berlin = NamedZone::get("Europe/Berlin").unwrap();
        assert_eq!(
            capture_time("1880-06-01T12:00:00", &XmpFields::default(), Some(&berlin)).map(|c| c.at),
            Some("1880-06-01T12:00:00+00:53".to_string())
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
}
