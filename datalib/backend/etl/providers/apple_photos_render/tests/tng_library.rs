//! The TNG Photos library, mirrored the way the ingest step mirrors it
//! and read back as photos: what each photo's row, terms and
//! `NormalizedPhoto` say, checked against what the fixture holds
//! (`tests/fixtures/make_apple_photos_library.py`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl_apple_photos::ingest::mirror;
use datalib_etl_apple_photos::joins::index_albums_by_photo;
use datalib_etl_apple_photos::processor::mirror_options;
use datalib_etl_apple_photos_config::ApplePhotosConfig;
use datalib_etl_apple_photos_render::organize::ApplePhotos;
use datalib_etl_organize::{Limits, NodeParts};
use datalib_etl_organize_replay::organize;
use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_photo_schema::{MediaKind, NormalizedPhoto, OffsetFrom, Pictures};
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

/// Every photo's node and every place, of the fixture as the ingest step
/// mirrors it.
async fn nodes() -> Vec<NodeParts> {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("entities.doltlite_db");
    let config = ApplePhotosConfig {
        library: Some(LocalPath { path: fixture_db() }),
        ..ApplePhotosConfig::default()
    };
    let pool = datalib_etl_apple_photos::schema_raw::open(&raw)
        .await
        .unwrap();
    mirror::run(&pool, &mirror_options(&config).unwrap(), &Progress::noop())
        .await
        .unwrap();
    index_albums_by_photo(&mut pool.acquire().await.unwrap())
        .await
        .unwrap();
    let at = dr::commit_run(&pool, "apple_photos: tng").await.unwrap();
    let at = at.expect("a commit");
    pool.close().await;
    let source = ApplePhotos::of_store("ap".into(), Some(BUNDLE.into()), &raw).unwrap();
    let out = dir.path().join("rendered");
    let report = organize(&source, &raw, &at, &out, Limits::default());
    assert_eq!(report.await.unwrap().failed, 0);
    let store = IndexedMarkdownStore::open_for_reading(&out, None).unwrap();
    let store = store.unwrap();
    let nodes = store.nodes_after("").unwrap();
    store.close();
    nodes
}

/// Every photo shown, by the name it was imported under.
async fn photos() -> BTreeMap<String, NodeParts> {
    let nodes = nodes().await.into_iter().filter(|n| n.document.is_some());
    nodes.map(|n| (photo(&n).file_name.clone(), n)).collect()
}

fn photo(node: &NodeParts) -> &NormalizedPhoto {
    &node.document.as_ref().expect("a document").photos[0]
}

fn terms(node: &NodeParts, kind: SearchTermKind) -> Vec<String> {
    let terms = node.row.supplied_terms().unwrap().into_iter();
    let of_kind: BTreeSet<String> = terms.filter(|t| t.kind == kind).map(|t| t.value).collect();
    of_kind.into_iter().collect()
}

/// The terms the people on the row give it.
fn pictured(b: &NodeParts) -> Vec<String> {
    let people = b.row.people().unwrap();
    let mut out: Vec<String> = people
        .iter()
        .filter_map(|p| p.term())
        .filter(|t| t.kind == SearchTermKind::Pictured)
        .map(|t| t.value)
        .collect();
    out.sort();
    out
}

/// The trashed photo is not shown; the video is a video.
#[tokio::test(flavor = "multi_thread")]
async fn every_photo_not_in_the_trash_is_shown() {
    let photos = photos().await;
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
    let video = photo(&photos["MOV_0015.mov"]);
    assert_eq!(video.kind, MediaKind::Video);
    assert_eq!(video.duration_seconds, Some(42.5));
    assert_eq!(photos["MOV_0015.mov"].row.kind, "Video");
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
    let photos = photos().await;
    let taken = |file: &str| {
        let p = photo(&photos[file]);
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
    let photos = photos().await;
    let b = &photos["IMG_0011.jpeg"];
    let p = photo(b);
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
    let photos = photos().await;
    let pixels = |file: &str, width: f64, height: f64| {
        let [person] = photo(&photos[file]).people.as_slice() else {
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
    let photos = photos().await;
    let troi = &photos["IMG_0013.heic"];
    assert_eq!(photo(troi).albums, ["Off duty › Ten Forward"]);
    assert_eq!(
        terms(troi, SearchTermKind::Collection),
        ["Off duty", "Off duty › Ten Forward", "Ten Forward"]
    );
    assert!(photo(troi).people.is_empty());
    let worf = &photos["IMG_0014.jpeg"];
    assert_eq!(
        terms(worf, SearchTermKind::Keyword),
        ["Bridge", "Red alert"]
    );
}

/// Every photo sits in the library, and every album, keyword and person it
/// is filed under is a place the library lists, the empty folder among them.
#[tokio::test(flavor = "multi_thread")]
async fn every_filing_points_at_a_listed_container() {
    let nodes = nodes().await;
    let named = |kind: &str| -> BTreeSet<&str> {
        let of_kind = nodes.iter().filter(|n| n.row.kind == kind);
        of_kind.filter_map(|n| n.row.name.as_deref()).collect()
    };
    let set = |names: [&'static str; 2]| BTreeSet::from(names);
    assert_eq!(
        named("Apple Photos Album"),
        set(["Bridge crew", "Ten Forward"])
    );
    assert_eq!(
        named("Apple Photos Folder"),
        set(["Away missions", "Off duty"])
    );
    assert_eq!(named("Apple Photos Keyword"), set(["Bridge", "Red alert"]));
    assert_eq!(
        named("Apple Photos Person"),
        set(["Data", "Jean-Luc Picard"])
    );
    let library = nodes.iter().find(|n| n.row.kind == "Apple Photos Library");
    let library = library.expect("the library");
    assert_eq!(library.row.name.as_deref(), Some("Tng"));
    for photo in nodes.iter().filter(|n| n.document.is_some()) {
        assert_eq!(photo.row.place_uuid.as_deref(), Some(library.uuid()));
        for f in &photo.filings {
            assert!(
                nodes.iter().any(|n| n.uuid() == f.under_uuid),
                "{:?} is filed under an unlisted place",
                photo.row.name
            );
        }
    }
}
