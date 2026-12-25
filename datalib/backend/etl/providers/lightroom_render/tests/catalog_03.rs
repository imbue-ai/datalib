//! Catalog 03 of lightroom_db_diff, mirrored the way the ingest step
//! mirrors it and read back as photos: what each photo's row, terms and
//! `NormalizedPhoto` say, checked against what the catalog holds.

use std::collections::BTreeMap;
use std::path::PathBuf;

use datalib_etl::doltlite_raw as dr;
use datalib_etl::progress::Progress;
use datalib_etl_lightroom::ingest::{self, FetchOptions, MirrorOptions};
use datalib_etl_lightroom_render::photo::{self, Built, Context};
use datalib_etl_lightroom_render::{read, tree};
use datalib_etl_render::pages::RenderUnitPages;
use datalib_photo_schema::{MediaKind, OffsetFrom, Pictures};
use datalib_schema::search_terms::SearchTermKind;

fn catalog() -> PathBuf {
    let p = PathBuf::from(
        std::env::var("LIGHTROOM_CATALOG_03").expect("LIGHTROOM_CATALOG_03 names the catalog"),
    );
    assert!(p.exists(), "catalog missing at {}", p.display());
    p
}

/// Catalog 03, mirrored the way the ingest step mirrors it and read back.
async fn load() -> read::Catalog {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("entities.doltlite_db");
    let pool = datalib_etl_lightroom::schema_raw::open(&store)
        .await
        .unwrap();
    ingest::fetch(FetchOptions {
        mirror_path: store.clone(),
        pool: Some(pool.clone()),
        options: MirrorOptions {
            stable_key_columns: vec!["id_global".to_string()],
            indexes: datalib_etl_lightroom::schema_raw::CATALOG_INDEXES,
            ..MirrorOptions::new(catalog())
        },
        progress: Progress::noop(),
    })
    .await
    .unwrap();
    dr::commit_run(&pool, "lightroom: catalog 03")
        .await
        .unwrap();
    pool.close().await;

    let reader = dr::open_reader(&store, None)
        .await
        .unwrap()
        .expect("a commit");
    let pool = reader.pool();
    let mut catalog = read::load_catalog(pool).await.unwrap();
    let mut ids = Vec::new();
    let mut pages = RenderUnitPages::walk(read::IMAGE_KEY, 1000);
    while let Some(page) = pages.next(pool).await.unwrap() {
        ids.extend(page);
    }
    read::load_page(pool, &mut catalog, &ids).await.unwrap();
    reader.close().await;
    assert!(catalog.xmp_mirrored);
    assert!(
        catalog
            .catalog_path
            .as_deref()
            .is_some_and(|p| p.ends_with("test_catalog_more_face_tags_gps_edit.lrcat")),
        "{:?}",
        catalog.catalog_path
    );
    catalog
}

/// Every photo, by file name.
async fn photos(zone: Option<&str>) -> BTreeMap<String, Built> {
    let catalog = load().await;
    let zone = zone.map(|z| datalib_time::NamedZone::get(z).unwrap());
    catalog
        .images
        .values()
        .map(|image| {
            let built = photo::build(
                image,
                &Context {
                    source_id: "lr",
                    catalog: catalog.catalog_path.as_deref(),
                    zone: zone.as_ref(),
                },
            );
            (built.photo.file_name.clone(), built)
        })
        .collect()
}

fn terms(b: &Built, kind: SearchTermKind) -> Vec<String> {
    let row = b.row.as_ref().expect("a row");
    let mut out: Vec<String> = row
        .supplied_terms()
        .unwrap()
        .into_iter()
        .filter(|t| t.kind == kind)
        .map(|t| t.value)
        .collect();
    out.sort();
    out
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

#[tokio::test(flavor = "multi_thread")]
async fn every_photo_becomes_a_document_row() {
    let photos = photos(None).await;
    assert_eq!(photos.len(), 7, "{:?}", photos.keys().collect::<Vec<_>>());
    for (name, b) in &photos {
        let row = b
            .row
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: {:?}", b.problems));
        assert!(row.is_document);
        assert_eq!(row.kind, "Photo");
        assert_eq!(row.item_count, Some(1));
        assert_eq!(row.document_uuid.as_deref(), Some(row.uuid.as_str()));
        assert_eq!(row.image, Some(format!("datalib:photo/{}", row.uuid)));
        assert_eq!(b.photo.kind, MediaKind::Photo);
    }
}

/// The Golden Gate photo: its offset from the XMP, its title only the
/// XMP holds, Lightroom's own place names, which are no search term, the
/// cells of its fix, its
/// exposure out of APEX, its keyword and album.
#[tokio::test(flavor = "multi_thread")]
async fn the_golden_gate_photo_says_what_the_catalog_holds() {
    let photos = photos(None).await;
    let b = &photos["GoldenGateBridge-001.jpg"];
    let p = &b.photo;
    assert_eq!(p.captured_at.as_deref(), Some("2007-01-01T16:41:39-08:00"));
    assert_eq!(p.offset_from, Some(OffsetFrom::DateTimeOriginal));
    assert_eq!(p.title.as_deref(), Some("Golden Gate Bridge 001"));
    assert_eq!(p.headline.as_deref(), Some("Golden Gate Bridge"));
    assert_eq!(
        p.caption.as_deref(),
        Some("The Golden Gate Bridge in San Francisco, CA at sunset.  Taken from Marin.")
    );
    assert_eq!(p.place.city.as_deref(), Some("San Francisco"));
    assert_eq!(p.place.location.as_deref(), Some("Golden Gate Bridge"));
    assert_eq!(p.camera.as_deref(), Some("DSC-W100"));
    assert_eq!(p.exposure.aperture, Some(2.8));
    let shutter = p.exposure.shutter_seconds.unwrap();
    assert!((shutter - 1.0 / 400.0).abs() < 1e-5, "{shutter}");
    assert_eq!(p.color_label.as_deref(), Some("Red"));
    assert_eq!(p.albums, ["Landmarks"]);
    assert!(p.keywords.contains(&vec!["golden gate bridge".to_string()]));
    let geo = p.geo.expect("a fix");
    assert!((geo.latitude - 37.8275).abs() < 1e-3);
    assert_eq!(p.h3.len(), 4);
    assert!(b.problems.is_empty(), "{:?}", b.problems);

    let row = b.row.as_ref().unwrap();
    assert_eq!(row.name.as_deref(), Some("Golden Gate Bridge 001"));
    assert_eq!(row.created_at, p.captured_at);
    assert_eq!(
        row.touched_at, p.captured_at,
        "newest taken, not newest edited"
    );
    assert!(row
        .modified_at
        .as_deref()
        .is_some_and(|m| m.starts_with("2026-11-02")));
    assert_eq!(
        row.h3,
        datalib_h3::locate(geo.latitude, geo.longitude).map(datalib_h3::stored)
    );
    let every_term: Vec<String> = row
        .supplied_terms()
        .unwrap()
        .into_iter()
        .map(|t| t.value)
        .collect();
    let located = row.h3.expect("a location");
    assert!(
        !every_term.contains(&"San Francisco".to_string()),
        "a place is found by its location and its document, not a term: {every_term:?}"
    );
    for cell in &p.h3 {
        assert!(
            !every_term.contains(&cell.cell),
            "cells are not terms: {every_term:?}"
        );
        let cell = datalib_h3::parse(&cell.cell).unwrap();
        assert!(datalib_h3::finest_range(cell).contains(&located));
    }
    assert!(terms(b, SearchTermKind::Label).contains(&"Landmarks".to_string()));

    match &p.pictures {
        Pictures::Lightroom { file_uuid, .. } => {
            assert_eq!(file_uuid, "90A53874-ACC1-45EE-A843-81BFFE893F0A")
        }
        other => panic!("a Lightroom photo's pictures are Lightroom's: {other:?}"),
    }
    assert!(p
        .original
        .relative_to_catalog
        .as_deref()
        .is_some_and(|r| r.ends_with("test_photos/GoldenGateBridge-001.jpg")));
}

/// People tagged on faces carry their rectangles and are pictured; a
/// keyword's parents are keywords and labels too; the quick collection
/// is a collection; the rating is a term.
#[tokio::test(flavor = "multi_thread")]
async fn faces_keyword_trees_and_albums() {
    let photos = photos(None).await;
    let band = &photos["1_Live_Krone_2013_dth_1.jpg"].photo;
    let mut names: Vec<&str> = band.people.iter().map(|p| p.name.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "Andreas Meurer",
            "Andreas von Holst",
            "Campino",
            "Michael Breitkopf",
            "Ritchie"
        ]
    );
    assert!(band.people.iter().all(|p| p.face.is_some()));
    assert_eq!(band.creator.as_deref(), Some("Schlappal"));
    assert_eq!(band.offset_from, Some(OffsetFrom::CreateDate));
    assert_eq!(band.albums, ["Helden", "Quick Collection"]);
    let band_row = &photos["1_Live_Krone_2013_dth_1.jpg"];
    let found_by = pictured(band_row);
    assert_eq!(found_by.len(), names.len(), "each their own: {found_by:?}");
    assert!(
        found_by.iter().all(|h| h.starts_with("lightroom:")),
        "by the uuid of their keyword: {found_by:?}"
    );
    assert_eq!(
        terms(band_row, SearchTermKind::Collection),
        ["Helden", "Quick Collection"]
    );
    assert_eq!(terms(band_row, SearchTermKind::Rating), ["3"]);
    assert_eq!(
        terms(&photos["GoldenGateBridge-001.jpg"], SearchTermKind::Rating),
        Vec::<String>::new(),
        "unrated"
    );

    let king = &photos["Martin_Luther_King,_Jr..jpg"];
    assert!(king.photo.keywords.contains(&vec![
        "Nobelpris".to_string(),
        "Nobelpristagare".to_string(),
        "Fred".to_string()
    ]));
    let labels = terms(king, SearchTermKind::Label);
    for label in ["Nobelpris", "Fred", "Martin Luther King Jr.", "Helden"] {
        assert!(labels.contains(&label.to_string()), "{label}: {labels:?}");
    }
    let keywords = terms(king, SearchTermKind::Keyword);
    for keyword in ["Nobelpris", "Nobelpristagare", "Fred"] {
        assert!(
            keywords.contains(&keyword.to_string()),
            "{keyword}: {keywords:?}"
        );
    }
    assert!(
        !keywords.contains(&"Martin Luther King Jr.".to_string()),
        "a person is pictured, not a keyword: {keywords:?}"
    );
    assert_eq!(terms(king, SearchTermKind::Rating), ["5"]);
}

/// A photo whose metadata records no offset is read as UTC, answers to
/// `time_zone:unknown` and carries a warning naming the setting, until
/// the source names a zone.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_with_no_recorded_offset_uses_the_configured_zone() {
    let assumed = photos(None).await;
    let hesse = &assumed["Hermann_Hesse_2.jpg"];
    assert_eq!(hesse.photo.offset_from, Some(OffsetFrom::AssumedUtc));
    let rules: Vec<_> = hesse.problems.iter().map(|p| p.rule.as_deref()).collect();
    assert_eq!(
        rules,
        [Some(datalib_etl_photo_common::problems::ASSUMED_UTC_RULE)]
    );
    assert!(
        hesse.problems[0].sample.contains("`capture_time_zone`"),
        "{}",
        hesse.problems[0].sample
    );
    assert_eq!(
        terms(hesse, SearchTermKind::TimeZone),
        [datalib_etl_photo_common::problems::UNKNOWN_TIME_ZONE]
    );

    let configured = photos(Some("Europe/Berlin")).await;
    let hesse = &configured["Hermann_Hesse_2.jpg"];
    assert_eq!(hesse.photo.offset_from, Some(OffsetFrom::ConfiguredZone));
    assert_eq!(
        hesse.photo.captured_at.as_deref(),
        Some("2020-06-01T01:49:28+02:00")
    );
    assert!(hesse.problems.is_empty());
    assert!(terms(hesse, SearchTermKind::TimeZone).is_empty());
}

/// Every folder the catalog lists is keyed by its `AgLibraryFolder` id,
/// which a rename keeps, and every photo sits in one of them. Catalog 03
/// keeps its photos in their root folders, so this checks that a root is
/// keyed by its own folder row, not by its `AgLibraryRootFolder` row,
/// which Lightroom replaced between catalogs 01, 02 and 03.
#[tokio::test(flavor = "multi_thread")]
async fn every_folder_is_keyed_by_its_catalog_id() {
    let catalog = load().await;
    let folders: Vec<_> = tree::containers("lr", &catalog.containers, None)
        .into_iter()
        .filter(|n| n.kind == "Lightroom Folder")
        .collect();
    assert!(!folders.is_empty(), "the catalog lists folders");
    for f in &folders {
        let table = f.upstream_entity_kind.as_deref();
        assert!(
            table == Some(tree::FOLDER_TABLE),
            "{:?} is not keyed by its AgLibraryFolder row",
            f.name,
        );
    }
    for image in catalog.images.values() {
        let at = tree::of("lr", image, None).own.parent_uuid;
        assert!(
            folders.iter().any(|f| Some(&f.uuid) == at.as_ref()),
            "{} sits in no listed folder",
            image.base_name
        );
    }
}
