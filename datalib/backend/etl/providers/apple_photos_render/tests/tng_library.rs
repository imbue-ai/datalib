//! The TNG Photos library, mirrored the way the ingest step mirrors it
//! and read back as photos: what each photo's row, terms and
//! `NormalizedPhoto` say, checked against what the fixture holds
//! (`tests/fixtures/make_apple_photos_library.py`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl_apple_photos::ingest::mirror;
use datalib_etl_apple_photos::processor::mirror_options;
use datalib_etl_apple_photos_config::ApplePhotosConfig;
use datalib_etl_apple_photos_render::photo::{self, Built, Context};
use datalib_etl_apple_photos_render::read::{self, Library};
use datalib_etl_apple_photos_render::tree;
use datalib_etl_render::pages::RenderUnitPages;
use datalib_photo_schema::{MediaKind, OffsetFrom, Pictures};
use datalib_schema::search_terms::SearchTermKind;
use datalib_source_common::LocalPath;

const BUNDLE: &str = "/Users/picard/Pictures/Tng.photoslibrary";

fn fixture_db() -> PathBuf {
    let p = PathBuf::from(
        std::env::var("APPLE_PHOTOS_TNG_DB").expect("APPLE_PHOTOS_TNG_DB names the fixture"),
    );
    assert!(p.exists(), "library fixture missing at {}", p.display());
    p
}

/// The fixture, mirrored and read back at the commit the mirror made.
async fn load() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("entities.doltlite_db");
    let config = ApplePhotosConfig {
        library: Some(LocalPath { path: fixture_db() }),
        ..ApplePhotosConfig::default()
    };
    let pool = datalib_etl_apple_photos::schema_raw::open(&store)
        .await
        .unwrap();
    mirror::run(&pool, &mirror_options(&config).unwrap(), &Progress::noop())
        .await
        .unwrap();
    dr::commit_run(&pool, "apple_photos: tng").await.unwrap();
    pool.close().await;
    let reader = dr::open_reader(&store, None)
        .await
        .unwrap()
        .expect("a commit");
    let pool = reader.pool();
    let mut lib = read::load_library(pool).await.unwrap();
    let mut uuids = Vec::new();
    let mut pages = RenderUnitPages::walk(read::ASSET_KEY, 1000);
    while let Some(page) = pages.next(pool).await.unwrap() {
        uuids.extend(page);
    }
    read::load_page(pool, &mut lib, &uuids).await.unwrap();
    reader.close().await;
    lib
}

/// Every photo shown, by the name it was imported under.
fn photos(lib: &Library) -> BTreeMap<String, Built> {
    let ctx = Context {
        source_id: "ap",
        library: Some(BUNDLE),
    };
    lib.assets
        .values()
        .map(|a| {
            let built = photo::build(a, lib, &ctx);
            (built.photo.file_name.clone(), built)
        })
        .collect()
}

fn terms(b: &Built, kind: SearchTermKind) -> Vec<String> {
    let mut v: Vec<String> = b
        .row
        .as_ref()
        .expect("a row")
        .supplied_terms()
        .unwrap()
        .into_iter()
        .filter(|t| t.kind == kind)
        .map(|t| t.value)
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The terms the people on the row give it.
fn pictured(b: &Built) -> Vec<String> {
    let people = b.row.as_ref().expect("a row").people().unwrap();
    let mut out: Vec<String> = people
        .iter()
        .filter_map(|p| p.term())
        .filter(|t| t.kind == SearchTermKind::Pictured)
        .map(|t| t.value)
        .collect();
    out.sort();
    out
}

/// The trashed photo is not shown, and is counted; the video is a video.
#[tokio::test(flavor = "multi_thread")]
async fn every_photo_not_in_the_trash_is_shown() {
    let lib = load().await;
    let photos = photos(&lib);
    assert_eq!(
        photos.keys().collect::<Vec<_>>(),
        [
            "IMG_0011.jpeg",
            "IMG_0012.jpeg",
            "IMG_0013.heic",
            "IMG_0014.jpeg",
            "IMG_0017.jpeg",
            "IMG_0018.jpeg",
            "MOV_0015.mov"
        ]
    );
    assert_eq!(lib.in_trash.len(), 1);
    let video = &photos["MOV_0015.mov"].photo;
    assert_eq!(video.kind, MediaKind::Video);
    assert_eq!(video.duration_seconds, Some(42.5));
    assert_eq!(photos["MOV_0015.mov"].row.as_ref().unwrap().kind, "Video");
}

/// A photo from before standard time is on the clock Photos recorded for
/// it, not its zone's clock today (#2346): Data's, in San Francisco in
/// August 1893, on -08:00 where the zone is on -07:00 in summer now; and
/// one at La Barre in 1890, on Paris mean time, +00:09:21, which has
/// seconds. Each was taken at noon. RFC 3339 has no seconds in an offset,
/// so the stamp rounds Paris's to +00:09: noon on its own clock is kept,
/// and the instant it names is 21 seconds after Photos' (11:50:39 UTC).
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_older_than_standard_time_is_on_the_clock_photos_recorded() {
    let lib = load().await;
    let photos = photos(&lib);
    let taken = |file: &str| {
        let p = &photos[file].photo;
        assert_eq!(p.offset_from, Some(OffsetFrom::Library), "{file}");
        p.captured_at.clone().unwrap()
    };
    assert_eq!(taken("IMG_0017.jpeg"), "1893-08-15T12:00:00-08:00");
    assert_eq!(taken("IMG_0018.jpeg"), "1890-06-01T12:00:00+00:09");
}

/// Picard's photo: its title, caption, camera, keyword, album, the person
/// whose face is in it, its heart, its place on the globe and the time on
/// the clock Photos recorded; the import it came in is no album.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_says_what_the_library_holds() {
    let lib = load().await;
    let photos = photos(&lib);
    let b = &photos["IMG_0011.jpeg"];
    let p = &b.photo;
    assert_eq!(p.title.as_deref(), Some("Picard, ready room"));
    assert_eq!(
        p.caption.as_deref(),
        Some("The captain's ready room, before the briefing.")
    );
    assert_eq!(p.camera.as_deref(), Some("Tricorder Mk VII"));
    assert_eq!(p.exposure.iso, Some(400.0));
    assert_eq!(p.exposure.aperture, Some(2.8));
    assert_eq!((p.width, p.height), (Some(6000), Some(4000)));
    assert!(p.favorite);
    assert_eq!(p.offset_from, Some(OffsetFrom::Library));
    assert_eq!(p.captured_at.as_deref(), Some("2364-03-08T17:55:00-07:00"));
    assert!(p.geo.is_some());
    assert_eq!(p.h3.len(), 4);
    assert_eq!(p.albums, ["Bridge crew"]);
    assert_eq!(terms(b, SearchTermKind::Keyword), ["Bridge"]);
    assert_eq!(p.people[0].name, "Jean-Luc Picard");
    assert_eq!(
        pictured(b),
        ["apple_photos:c1d2e3f4-0081-4000-8000-000000000081"]
    );
    assert_eq!(terms(b, SearchTermKind::Collection), ["Bridge crew"]);
    assert_eq!(
        terms(b, SearchTermKind::UpstreamId),
        ["1A2B3C4D-0001-4000-8000-000000000001"]
    );
    assert!(terms(b, SearchTermKind::TimeZone).is_empty());
    match &p.pictures {
        Pictures::ApplePhotos {
            library,
            directory,
            uuid,
        } => {
            assert_eq!(library.as_deref(), Some(BUNDLE));
            assert_eq!(directory, "1");
            assert_eq!(uuid, "1A2B3C4D-0001-4000-8000-000000000001");
        }
        other => panic!("an Apple Photos photo's pictures are its library's: {other:?}"),
    }
    assert_eq!(
        p.original.absolute.as_deref(),
        Some(
            "/Users/picard/Pictures/Tng.photoslibrary/originals/1/\
             1A2B3C4D-0001-4000-8000-000000000001.jpeg"
        )
    );
}

/// A named person's box is round their face, read by the shape of the
/// picture Photos shows: Picard's is a landscape, Data's a portrait.
#[tokio::test(flavor = "multi_thread")]
async fn a_named_face_has_its_box() {
    let lib = load().await;
    let photos = photos(&lib);
    let pixels = |file: &str, width: f64, height: f64| {
        let [person] = photos[file].photo.people.as_slice() else {
            panic!("one person is in {file}");
        };
        let r = person.face.expect("a face");
        let edges = [
            r.left * width,
            r.top * height,
            r.right * width,
            r.bottom * height,
        ];
        (person.name.as_str(), edges.map(|v| v.round() as i64))
    };
    assert_eq!(
        pixels("IMG_0011.jpeg", 6000.0, 4000.0),
        ("Jean-Luc Picard", [2100, 2320, 2820, 3040])
    );
    assert_eq!(
        pixels("IMG_0012.jpeg", 4000.0, 6000.0),
        ("Data", [1780, 3900, 2380, 4500])
    );
}

/// An album in a folder is named by its path; a face Photos grouped under
/// a person nobody named names no one.
#[tokio::test(flavor = "multi_thread")]
async fn a_nested_album_has_its_path_and_an_unnamed_face_no_person() {
    let lib = load().await;
    let photos = photos(&lib);
    let troi = &photos["IMG_0013.heic"];
    assert_eq!(troi.photo.albums, ["Off duty › Ten Forward"]);
    assert_eq!(
        terms(troi, SearchTermKind::Collection),
        ["Off duty", "Off duty › Ten Forward", "Ten Forward"]
    );
    assert!(troi.photo.people.is_empty());
    let worf = &photos["IMG_0014.jpeg"];
    assert_eq!(
        terms(worf, SearchTermKind::Keyword),
        ["Bridge", "Red alert"]
    );
}

/// Every photo's row is its node, sitting in the library, and every
/// album, keyword and person it is filed under is a container the library
/// lists, the empty folder among them.
#[tokio::test(flavor = "multi_thread")]
async fn every_filing_points_at_a_listed_container() {
    let lib = load().await;
    let nodes = tree::containers("ap", &lib, Some("Tng"));
    let named = |kind: &str| -> Vec<String> {
        let mut v: Vec<String> = nodes
            .iter()
            .filter(|n| n.kind == kind)
            .filter_map(|n| n.name.clone())
            .collect();
        v.sort();
        v
    };
    assert_eq!(named("Apple Photos Album"), ["Bridge crew", "Ten Forward"]);
    assert_eq!(named("Apple Photos Folder"), ["Away missions", "Off duty"]);
    assert_eq!(named("Apple Photos Keyword"), ["Bridge", "Red alert"]);
    assert_eq!(named("Apple Photos Person"), ["Data", "Jean-Luc Picard"]);
    for asset in lib.assets.values() {
        let t = tree::of("ap", asset, &lib);
        assert_eq!(t.own.place_uuid, Some(tree::library_uuid("ap")));
        for f in &t.filings {
            assert!(
                nodes.iter().any(|n| n.uuid == f.under_uuid),
                "{} files under an unlisted container",
                asset.uuid
            );
        }
    }
}
