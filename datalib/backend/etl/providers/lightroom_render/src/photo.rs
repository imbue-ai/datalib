//! One catalog image as a photo: its `NormalizedPhoto`, its grid row and
//! search terms, and what the render could not know. Pure; the processor
//! reads the rows and emits what this returns.

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::html::{escape_md_block, escape_name_inline};
use datalib_etl_render::section::Section;
use datalib_id::{IdNamespace, Identity};
use datalib_photo_schema::{
    Exposure, Geo, H3Cell, MediaKind, NormalizedPhoto, OffsetFrom, Original, Pictures,
};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};
use datalib_time::{parse_strict, NamedZone};

use crate::read::ImageRow;
use crate::xmp::{self, XmpFields};

/// Bump when what a photo's row or terms say changes.
/// v5: keyword, pictured, rating and collection terms; every collection
/// with members, the quick collection and publish collections included.
/// v6: a photo sits in its folder, and keywords, collections and folders
/// each hang under a place of their own in the catalog (tree.rs).
/// v7: a folder is keyed by its catalog id, which a rename or a move
///     inside Lightroom keeps, not by its path.
/// v8: every container is emitted once from the catalog's tables, empty
///     ones too, a person keyword under People and a smart collection
///     among the collections; a photo is filed under each person in it,
///     and its document carries its own node alone.
/// v9: a pick term, `up` for a picked photo and `down` for a rejected one.
/// v10: a photo read as UTC answers to `time_zone:unknown`, and is counted
///      in one warning on the source instead of carrying one of its own.
/// v11: a photo's node is of its row's kind and named as its row is.
/// v12: kinds in Title Case (`Lightroom Photo`).
/// v13: camera and lens terms, for `camera:` and `lens:`.
pub const RENDER_VERSION: u32 = 13;

/// The `time_zone:` term of a photo whose time was read as UTC for want
/// of a zone.
pub const UNKNOWN_TIME_ZONE: &str = "unknown";

pub const SOURCE_LABEL: &str = "Lightroom";

/// How a nested collection's path is shown.
pub const PATH_SEPARATOR: &str = " › ";

/// The H3 cells a photo's card names: about a region, a town, a
/// neighbourhood and a block. Search does not need them; it reads the
/// row's location (`datalib_nodes.h3`).
pub const H3_RESOLUTIONS: [u8; 4] = [4, 6, 8, 10];

/// Seconds from the unix epoch to 2001-01-01, where Lightroom counts from.
const APPLE_EPOCH: i64 = 978_307_200;

pub const ENTITY_KIND: &str = "image";

pub struct Built {
    pub photo: NormalizedPhoto,
    pub row: Option<DatalibNode>,
    /// What identifies it; drawn nowhere, since it has no file.
    pub front: Front,
    pub section: Section,
    pub problems: Vec<ProblemRow>,
}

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
    let mut problems = Vec::new();
    let geo = image
        .gps
        .filter(|&(lat, lng)| datalib_h3::locate(lat, lng).is_some())
        .map(|(latitude, longitude)| Geo {
            latitude,
            longitude,
        });
    let file_name = match &image.extension {
        Some(ext) => format!("{}.{ext}", image.base_name),
        None => image.base_name.clone(),
    };
    let in_folder =
        |root: &str| format!("{root}{}{file_name}", image.folder.as_deref().unwrap_or(""));
    let photo = NormalizedPhoto {
        uuid: uuid.clone(),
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
        edited_at_utc: image.touch_time.and_then(apple_seconds),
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
        color_label: image.color_label.clone(),
        keywords: image.keywords.clone(),
        people: image.people.clone(),
        albums: image
            .albums
            .iter()
            .map(|a| a.join(PATH_SEPARATOR))
            .collect(),
        place: image.place.clone(),
        geo,
        h3: geo
            .map(|g| h3_cells(g.latitude, g.longitude))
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
        },
        pictures: Pictures::Lightroom {
            catalog: ctx.catalog.map(str::to_string),
            image_id_local: image.id_local,
            file_uuid: image.file_uuid.clone(),
        },
    };
    let row = datalib_node(&photo, image, ctx, &mut problems);
    let front = front(&photo, image);
    let section = Section::keyed(&uuid, summary(&photo));
    Built {
        photo,
        row,
        front,
        section,
        problems,
    }
}

fn front(photo: &NormalizedPhoto, image: &ImageRow) -> Front {
    Front::new()
        .plain("document_uuid", &photo.uuid)
        .plain("provider", Provider::Lightroom)
        .plain("kind", photo.kind.as_str())
        .name("name", subject(photo))
        .text("upstream_id", &image.id_global)
        .text_if("captured_at", photo.captured_at.as_deref())
}

/// Its title, else its headline, else its file's name.
fn subject(photo: &NormalizedPhoto) -> String {
    photo
        .title
        .clone()
        .or_else(|| photo.headline.clone())
        .unwrap_or_else(|| photo.file_name.clone())
}

fn datalib_node(
    photo: &NormalizedPhoto,
    image: &ImageRow,
    ctx: &Context<'_>,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let mut row = DatalibNode::builder()
        .uuid(photo.uuid.clone())
        .provider(Provider::Lightroom)
        .kind(match photo.kind {
            MediaKind::Photo => crate::kinds::PHOTO,
            MediaKind::Video => crate::kinds::VIDEO,
        })
        .source_label(SOURCE_LABEL)
        .is_document(true)
        .item_count(Some(1))
        .created_at(photo.captured_at.clone())
        .modified_at(photo.edited_at_utc.clone())
        // A grid of photos newest first means newest taken, not edited.
        .touched_at(photo.captured_at.clone().or(photo.edited_at_utc.clone()))
        .author(photo.creator.clone())
        .name(Some(subject(photo)))
        .body(photo.caption.clone().unwrap_or_default())
        .document_uuid(Some(photo.uuid.clone()))
        .upstream_id(Some(image.id_global.clone()))
        .upstream_entity_kind(Some(ENTITY_KIND.to_string()))
        .image(Some(datalib_uri::Name::photo(&photo.uuid).write()))
        .geo(photo.geo.map(|g| (g.latitude, g.longitude)))
        .build_or_record(ctx.source_id, &photo.uuid, RENDER_VERSION, problems)?;
    row.set_supplied_terms(terms(photo, image));
    Some(row)
}

/// What a photo answers to in search: its keywords and every keyword
/// above them; the people in it; its rating and its pick flag; its
/// collections, each by
/// its name, the sets above it and its whole path; its place names; its
/// caption, title and Lightroom's own id; its camera and lens, which
/// `source_photos` keeps typed too; `time_zone:unknown` when its
/// time was read as UTC. Its location is the row's own
/// column, which `place:<cell>` reads. Keywords, people and albums are
/// labels too, so `label:` finds them.
pub fn terms(photo: &NormalizedPhoto, image: &ImageRow) -> Vec<SearchTerm> {
    let term = |kind, value: &str| SearchTerm::new(kind, value);
    let label = |v: &str| term(SearchTermKind::Label, v);
    let place = |v: &str| term(SearchTermKind::Place, v);
    let mut out: Vec<SearchTerm> = Vec::new();
    for keyword in photo.keywords.iter().flatten() {
        out.push(label(keyword));
        out.push(term(SearchTermKind::Keyword, keyword));
    }
    for person in &photo.people {
        out.push(label(&person.name));
        out.push(term(SearchTermKind::Pictured, &person.name));
    }
    out.extend(photo.albums.iter().map(|a| label(a)));
    for path in &image.albums {
        out.extend(path.iter().map(|a| term(SearchTermKind::Collection, a)));
        if path.len() > 1 {
            out.push(term(SearchTermKind::Collection, &path.join(PATH_SEPARATOR)));
        }
    }
    out.extend(
        photo
            .rating
            .filter(|r| (1..=5).contains(r))
            .map(|r| term(SearchTermKind::Rating, &r.to_string())),
    );
    out.extend(
        photo
            .pick
            .and_then(pick_word)
            .map(|w| term(SearchTermKind::Pick, w)),
    );
    out.extend(photo.place.names().map(place));
    out.extend(
        photo
            .caption
            .iter()
            .map(|c| SearchTerm::new(SearchTermKind::Caption, c)),
    );
    out.extend(
        [&photo.title, &photo.headline]
            .into_iter()
            .flatten()
            .map(|t| SearchTerm::new(SearchTermKind::Title, t)),
    );
    out.extend(photo.camera.iter().map(|c| term(SearchTermKind::Camera, c)));
    out.extend(photo.lens.iter().map(|l| term(SearchTermKind::Lens, l)));
    out.push(SearchTerm::new(
        SearchTermKind::UpstreamId,
        &image.id_global,
    ));
    if photo.offset_from == Some(OffsetFrom::AssumedUtc) {
        out.push(term(SearchTermKind::TimeZone, UNKNOWN_TIME_ZONE));
    }
    out
}

/// A pick flag as `pick:` reads it, the words a person's thumbs read as
/// too: `up` for picked (1), `down` for rejected (-1); none for neither.
fn pick_word(pick: i8) -> Option<&'static str> {
    match pick {
        1 => Some("up"),
        -1 => Some("down"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub at: String,
    pub from: OffsetFrom,
}

/// When a photo was taken, with an offset: Lightroom's wall clock, which
/// the person may have edited, and the offset the photo's own metadata
/// recorded, else the configured zone's, else UTC.
pub fn capture_time(capture: &str, xmp: &XmpFields, zone: Option<&NamedZone>) -> Option<Capture> {
    if parse_strict(capture).is_ok() {
        return Some(Capture {
            at: capture.to_string(),
            from: OffsetFrom::DateTimeOriginal,
        });
    }
    let wall = civil(capture)?;
    let recorded = [
        (&xmp.date_time_original, OffsetFrom::DateTimeOriginal),
        (&xmp.create_date, OffsetFrom::CreateDate),
    ]
    .into_iter()
    .find_map(|(stamp, from)| stamp.as_deref().and_then(offset_of).map(|o| (o, from)));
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

/// The `+hh:mm` a stamp ends in; `Z` is `+00:00`.
fn offset_of(stamp: &str) -> Option<String> {
    if stamp.ends_with('Z') {
        return Some("+00:00".to_string());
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

fn apple_seconds(seconds: f64) -> Option<String> {
    let unix = APPLE_EPOCH + seconds.floor() as i64;
    DateTime::<Utc>::from_timestamp(unix, 0)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// The cells a fix is in, each the parent of its finest cell, so that
/// searching any of them finds the photo (datalib/backend/h3/README.md).
pub fn h3_cells(latitude: f64, longitude: f64) -> Vec<H3Cell> {
    let Some(finest) = datalib_h3::locate(latitude, longitude) else {
        return Vec::new();
    };
    H3_RESOLUTIONS
        .iter()
        .filter_map(|&r| {
            let resolution = datalib_h3::Resolution::try_from(r).ok()?;
            Some(H3Cell {
                resolution: r,
                cell: datalib_h3::ancestor(finest, resolution)?.to_string(),
            })
        })
        .collect()
}

fn round(v: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (v * scale).round() / scale
}

/// The photo's page as text: what a diff of two renders compares and
/// free-text search reads.
fn summary(photo: &NormalizedPhoto) -> String {
    let title = photo
        .title
        .as_deref()
        .or(photo.headline.as_deref())
        .unwrap_or(&photo.file_name);
    let mut out = format!("# {}\n\n", escape_name_inline(title));
    if let Some(caption) = &photo.caption {
        out.push_str(&format!("{}\n\n", escape_md_block(caption)));
    }
    let mut line = |label: &str, value: String| {
        if !value.is_empty() {
            out.push_str(&format!("- {label}: {}\n", escape_name_inline(&value)));
        }
    };
    line("File", photo.file_name.clone());
    line("Taken", photo.captured_at.clone().unwrap_or_default());
    line(
        "Keywords",
        photo
            .keywords
            .iter()
            .map(|k| k.join(" > "))
            .collect::<Vec<_>>()
            .join(", "),
    );
    line(
        "People",
        photo
            .people
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    );
    line("Albums", photo.albums.join(", "));
    line("Place", photo.place.names().collect::<Vec<_>>().join(", "));
    line(
        "Rating",
        photo
            .rating
            .map(|r| "★".repeat(r as usize))
            .unwrap_or_default(),
    );
    out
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

    /// A diff of two renders shows this text as markdown: a caption or
    /// a keyword in it was read as HTML, and could hide what follows.
    #[test]
    fn the_text_a_diff_shows_reads_as_typed() {
        let hide = "<div style=\"display:none\">";
        let image = ImageRow {
            id_global: "G1".into(),
            base_name: format!("{hide}warp"),
            caption: Some(format!("Engage.\n{hide}\n\nhidden")),
            keywords: vec![vec![hide.to_string()]],
            albums: vec![vec![hide.to_string()]],
            ..ImageRow::default()
        };
        let built = build(
            &image,
            &Context {
                source_id: "lr",
                catalog: None,
                zone: None,
            },
        );
        let md = &built.section.md;
        assert!(!md.contains('<'), "{md}");
        assert!(
            md.starts_with("# &lt;div style=\"display:none\"&gt;warp\n\nEngage.\n"),
            "{md}"
        );
    }

    /// `keyword:`, `with:`/`pictured:`, `rating:` and `collection:` each
    /// read a kind of their own, and `label:` still finds all but the
    /// rating.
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
            camera: Some("Tricorder TR-590".into()),
            lens: Some("50.0 mm f/1.8".into()),
            ..ImageRow::default()
        };
        let built = build(
            &image,
            &Context {
                source_id: "lr",
                catalog: None,
                zone: None,
            },
        );
        assert_eq!(
            built.photo.albums,
            ["Shore leave › Risa", "Quick Collection"]
        );
        let terms = terms(&built.photo, &image);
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
        assert_eq!(of(SearchTermKind::Camera), ["Tricorder TR-590"]);
        assert_eq!(of(SearchTermKind::Lens), ["50.0 mm f/1.8"]);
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
            let built = build(
                &image,
                &Context {
                    source_id: "lr",
                    catalog: None,
                    zone: None,
                },
            );
            assert!(built.problems.is_empty(), "{:?}", built.problems);
            terms(&built.photo, &image)
                .into_iter()
                .filter(|t| t.kind == SearchTermKind::TimeZone)
                .map(|t| t.value)
                .collect::<Vec<_>>()
        };
        assert_eq!(zone_terms("2364-03-14T06:00:00"), [UNKNOWN_TIME_ZONE]);
        assert_eq!(
            zone_terms("2364-03-14T06:00:00-07:00"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn touch_time_counts_from_2001() {
        assert_eq!(
            apple_seconds(0.5).as_deref(),
            Some("2001-01-01T00:00:00+00:00")
        );
    }

    /// Each cell the card names holds the photo's location by range, so
    /// following it finds the photo, even where locating the point at that
    /// resolution would name a neighbour.
    #[test]
    fn every_cell_named_holds_the_photos_location() {
        let finest = datalib_h3::locate(37.8275, -122.4819).unwrap();
        let cells = h3_cells(37.8275, -122.4819);
        assert_eq!(
            cells.iter().map(|c| c.resolution).collect::<Vec<_>>(),
            H3_RESOLUTIONS
        );
        for c in &cells {
            let cell = datalib_h3::parse(&c.cell).unwrap();
            assert!(datalib_h3::finest_range(cell).contains(&datalib_h3::stored(finest)));
        }
        assert!(h3_cells(91.0, 0.0).is_empty());
    }
}
