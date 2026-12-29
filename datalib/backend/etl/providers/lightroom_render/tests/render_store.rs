//! Whatever order a catalog's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_lightroom::schema_raw::CATALOG_INDEXES;
use datalib_etl_lightroom_render::organize::Lightroom;
use datalib_etl_organize_replay::{rendered, World};

/// The mirror's tables, as far as the render reads them. One with an
/// `id_global` is keyed by it.
const TABLES: &[(&str, &str)] = &[
    (
        "Adobe_images",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, rootFile INTEGER, captureTime, touchTime, \
         rating, pick, colorLabels, fileFormat, fileWidth, fileHeight, orientation, copyName",
    ),
    (
        "AgLibraryFile",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, baseName, extension, folder INTEGER",
    ),
    (
        "AgLibraryFolder",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, pathFromRoot, rootFolder INTEGER",
    ),
    (
        "AgLibraryRootFolder",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, absolutePath, relativePathFromCatalog",
    ),
    (
        "AgLibraryKeyword",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, keywordType, name, parent INTEGER",
    ),
    (
        "Adobe_AdditionalMetadata",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, image INTEGER, xmp",
    ),
    (
        "AgLibraryKeywordImage",
        "id_local INTEGER PRIMARY KEY, image INTEGER, tag INTEGER",
    ),
    (
        "AgLibraryFace",
        "id_local INTEGER PRIMARY KEY, image INTEGER, tl_x, tl_y, br_x, br_y",
    ),
    (
        "AgLibraryKeywordFace",
        "id_local INTEGER PRIMARY KEY, face INTEGER, tag INTEGER, userPick, userReject",
    ),
    (
        "AgLibraryCollection",
        "id_local INTEGER PRIMARY KEY, creationId, name, parent INTEGER, systemOnly",
    ),
    (
        "AgLibraryPublishedCollection",
        "id_local INTEGER PRIMARY KEY, creationId, name, parent INTEGER, systemOnly",
    ),
    (
        "AgLibraryCollectionImage",
        "id_local INTEGER PRIMARY KEY, image INTEGER, collection INTEGER",
    ),
    (
        "AgLibraryPublishedCollectionImage",
        "id_local INTEGER PRIMARY KEY, image INTEGER, collection INTEGER",
    ),
    (
        "AgLibraryIPTC",
        "id_local INTEGER PRIMARY KEY, image INTEGER, caption, copyright",
    ),
    (
        "AgVideoInfo",
        "id_local INTEGER PRIMARY KEY, image INTEGER, duration",
    ),
    (
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image INTEGER, text",
    ),
    (
        "AgHarvestedExifMetadata",
        "id_local INTEGER PRIMARY KEY, image INTEGER, hasGPS, gpsLatitude, gpsLongitude, \
         isoSpeedRating, shutterSpeed, aperture, focalLength, cameraModelRef INTEGER, \
         lensRef INTEGER",
    ),
    (
        "AgHarvestedIptcMetadata",
        "id_local INTEGER PRIMARY KEY, image INTEGER, locationRef INTEGER, cityRef INTEGER, \
         stateRef INTEGER, countryRef INTEGER, creatorRef INTEGER",
    ),
    (
        "AgInternedExifCameraModel",
        "id_local INTEGER PRIMARY KEY, value",
    ),
    ("AgInternedExifLens", "id_local INTEGER PRIMARY KEY, value"),
    (
        "AgInternedIptcLocation",
        "id_local INTEGER PRIMARY KEY, value",
    ),
    ("AgInternedIptcCity", "id_local INTEGER PRIMARY KEY, value"),
    ("AgInternedIptcState", "id_local INTEGER PRIMARY KEY, value"),
    (
        "AgInternedIptcCountry",
        "id_local INTEGER PRIMARY KEY, value",
    ),
    (
        "AgInternedIptcCreator",
        "id_local INTEGER PRIMARY KEY, value",
    ),
    (
        "Adobe_variablesTable",
        "id_local INTEGER, id_global TEXT PRIMARY KEY, name, value",
    ),
];

fn source(has_xmp: bool) -> Lightroom {
    Lightroom::new("tng".into(), None, None, has_xmp)
}

async fn world(has_xmp: bool) -> World<Lightroom> {
    let tables = TABLES.iter();
    let tables = tables.map(|(name, columns)| format!("CREATE TABLE {name} ({columns})"));
    let indexes = CATALOG_INDEXES.iter().map(|ix| ix.create_sql());
    World::new(source(has_xmp), &tables.chain(indexes).collect::<Vec<_>>()).await
}

const PHOTO: &str = "INSERT INTO Adobe_images (id_local, id_global, rootFile) \
                     VALUES (101, 'IMAGE-101', 11)";
const FILE: &str = "INSERT INTO AgLibraryFile VALUES (11, 'FILE-11', 'risa', 'dng', 1)";

/// Where Lightroom last had the catalog open, which names it.
const OPENED: &str = "INSERT INTO Adobe_variablesTable VALUES (1, 'VAR-1', \
                      'Adobe_lastScannedCatalogPath', '/Users/picard/Enterprise.lrcat')";

/// The tree but for the catalog itself and its sections.
fn filed(tree: BTreeSet<String>) -> Vec<String> {
    let own = ["Lightroom Catalog", "Lightroom Section"];
    let rest = tree.into_iter();
    rest.filter(|line| !line.is_empty() && !own.iter().any(|kind| line.starts_with(kind)))
        .collect()
}

/// The page of the only photo there is.
async fn page(world: &World<Lightroom>) -> String {
    let made = rendered(&source(true), world.raw_dir()).await.unwrap();
    let mut pages = made.pages.into_values();
    let page = pages.next().expect("a page");
    assert!(pages.next().is_none(), "one photo");
    page
}

/// Each row that says something of a photo comes after it, and is on its
/// page once it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_is_what_its_rows_come_to_say() {
    let world = world(true).await;
    let no_file = filed(world.after(&[PHOTO]).await);
    assert!(no_file.is_empty(), "{no_file:?}");
    world.after(&[FILE]).await;
    let tree = filed(world.after(&[OPENED]).await);
    assert_eq!(tree, ["Photo risa.dng < Enterprise"]);

    let caption = "INSERT INTO AgLibraryIPTC VALUES (801, 101, 'Two moons.', NULL)";
    let place = "INSERT INTO AgHarvestedIptcMetadata (id_local, image, cityRef) \
                 VALUES (1101, 101, 921)";
    let city = "INSERT INTO AgInternedIptcCity VALUES (921, 'Suraya Bay')";
    let zoned = "UPDATE Adobe_images SET captureTime = '2364-03-14T06:00:00+02:00'";
    world.after(&[caption, place, zoned]).await;
    let said = page(&world).await;
    assert!(said.contains("Two moons."), "{said}");
    assert!(said.contains("2364-03-14T06:00:00+02:00"), "{said}");
    assert!(!said.contains("Suraya Bay"), "{said}");
    world.after(&[city]).await;
    assert!(page(&world).await.contains("Suraya Bay"));

    let copy = "UPDATE Adobe_images SET copyName = 'Copy 1', captureTime = '2364-03-14T06:00:00'";
    let tree = filed(world.after(&[copy]).await);
    assert_eq!(tree[0], "Photo risa.dng (Copy 1) < Enterprise");
    assert!(tree[1].contains("capture_time_assumed_utc"), "{tree:?}");
    assert!(tree[1].contains("`capture_time_zone`"), "{tree:?}");
    assert!(filed(world.after(&["DELETE FROM Adobe_images"]).await).is_empty());
}

/// Every level of a folder's path is a folder, though the catalog has no
/// row for one; and a level it comes to have a row for is that row's from
/// then on.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_sits_in_its_folder() {
    let world = world(true).await;
    let folder = "INSERT INTO AgLibraryFolder VALUES (1, 'FOLDER-1', 'Enterprise/Bridge/', 5)";
    let tree = filed(world.after(&[OPENED, PHOTO, FILE, folder]).await);
    assert_eq!(tree, ["Photo risa.dng < Enterprise"], "no root folder yet");

    let root =
        "INSERT INTO AgLibraryRootFolder VALUES (5, 'ROOT-5', '/Users/picard/Pictures/', NULL)";
    let all = [
        "Lightroom Folder Bridge < Enterprise",
        "Lightroom Folder Enterprise < Pictures",
        "Lightroom Folder Pictures < Folders",
        "Photo risa.dng < Bridge",
    ];
    assert_eq!(filed(world.after(&[root]).await), all);

    let above = "INSERT INTO AgLibraryFolder VALUES (2, 'FOLDER-2', 'Enterprise/', 5), \
                 (3, 'FOLDER-3', '', 5)";
    assert_eq!(filed(world.after(&[above]).await), all);
    let made = rendered(&source(true), world.raw_dir()).await.unwrap();
    for (id, name) in [("FOLDER-2", "Enterprise"), ("FOLDER-3", "Pictures")] {
        let node = made.node("Lightroom Folder", id);
        assert_eq!(node.name.as_deref(), Some(name));
    }

    let moved = "UPDATE AgLibraryFolder SET pathFromRoot = 'Holodeck/' WHERE id_local = 1";
    assert_eq!(
        filed(world.after(&[moved]).await),
        [
            "Lightroom Folder Enterprise < Pictures",
            "Lightroom Folder Holodeck < Pictures",
            "Lightroom Folder Pictures < Folders",
            "Photo risa.dng < Holodeck",
        ]
    );
}

/// A photo is filed under its keywords, each by the keywords above it, and
/// under whoever is in it: by a face someone confirmed, or by the keyword.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_is_filed_under_its_keywords_and_people() {
    let world = world(true).await;
    let start = [
        OPENED,
        PHOTO,
        FILE,
        "INSERT INTO AgLibraryKeywordImage VALUES (301, 101, 202), (302, 101, 207)",
        "INSERT INTO AgLibraryFace VALUES (401, 101, 0.4, 0.2, 0.6, 0.5), \
         (402, 101, 0.1, 0.2, 0.2, 0.5)",
        "INSERT INTO AgLibraryKeywordFace VALUES (501, 401, 207, 1, NULL), \
         (502, 402, 208, NULL, NULL)",
        "INSERT INTO AgLibraryKeyword VALUES (200, 'KW-200', NULL, NULL, NULL), \
         (202, 'KW-202', NULL, 'Bridge', 204), \
         (207, 'D1E2F3A4-0207-4000-8000-000000000207', 'person', 'Jean-Luc Picard', 200), \
         (208, 'D1E2F3A4-0208-4000-8000-000000000208', 'person', 'Data', 200)",
    ];
    let mut expected = vec![
        "Lightroom Keyword Bridge < Keywords",
        "Lightroom Person Data < People",
        "Lightroom Person Jean-Luc Picard < People",
        "Photo risa.dng < Enterprise",
        "risa.dng @ Bridge",
        "risa.dng @ Jean-Luc Picard",
    ];
    assert_eq!(filed(world.after(&start).await), expected);

    let places = "INSERT INTO AgLibraryKeyword VALUES (204, 'KW-204', NULL, 'Places', 200)";
    let confirmed = "UPDATE AgLibraryKeywordFace SET userPick = 1 WHERE id_local = 502";
    expected[0] = "Lightroom Keyword Bridge < Places";
    expected.insert(1, "Lightroom Keyword Places < Keywords");
    expected.insert(6, "risa.dng @ Data");
    assert_eq!(filed(world.after(&[places, confirmed]).await), expected);
    let said = page(&world).await;
    assert!(said.contains("Keywords: Places &gt; Bridge"), "{said}");
    assert!(said.contains("Jean-Luc Picard"), "{said}");

    let renamed = "UPDATE AgLibraryKeyword SET name = 'Rooms' WHERE id_local = 204";
    world.after(&[renamed]).await;
    let said = page(&world).await;
    assert!(said.contains("Keywords: Rooms &gt; Bridge"), "{said}");

    let twice = "UPDATE AgLibraryKeywordFace SET tag = 207 WHERE id_local = 502";
    let tree = filed(world.after(&[twice]).await);
    assert!(!tree.contains(&"risa.dng @ Data".to_string()), "{tree:?}");
    assert!(
        tree.contains(&"risa.dng @ Jean-Luc Picard".to_string()),
        "{tree:?}"
    );

    let theirs = "UPDATE AgLibraryKeywordFace SET tag = 208 WHERE id_local = 502";
    let tree = filed(world.after(&[theirs]).await);
    assert!(tree.contains(&"risa.dng @ Data".to_string()), "{tree:?}");
    let rejected = "UPDATE AgLibraryKeywordFace SET userReject = 1 WHERE id_local = 502";
    let tree = filed(world.after(&[rejected]).await);
    assert!(!tree.contains(&"risa.dng @ Data".to_string()), "{tree:?}");
}

/// A photo is in its collections, by the sets they are in, and in a publish
/// service's. The quick collection is one; what else Lightroom keeps for
/// itself is hidden; and a smart collection holds nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_is_in_its_collections() {
    let world = world(true).await;
    let start = [
        OPENED,
        PHOTO,
        FILE,
        "INSERT INTO AgLibraryCollectionImage VALUES (651, 101, 602), (652, 101, 603), \
         (653, 101, 604), (654, 101, 605)",
        "INSERT INTO AgLibraryPublishedCollectionImage VALUES (751, 101, 602)",
        "INSERT INTO AgLibraryCollection VALUES (602, '', 'Risa', 601, 0), \
         (603, '', 'quick collection', NULL, 1), (605, '', 'last import', NULL, 1), \
         (604, 'com.adobe.ag.library.smart_collection', 'Five stars', NULL, 0)",
        "INSERT INTO AgLibraryPublishedCollection VALUES (602, '', 'Newsletter', NULL, 0)",
    ];
    let mut expected = vec![
        "Lightroom Collection Quick Collection < Collections",
        "Lightroom Collection Risa < Collections",
        "Lightroom Published Collection Newsletter < Collections",
        "Lightroom Smart Collection Five stars < Collections",
        "Photo risa.dng < Enterprise",
        "risa.dng @ Newsletter",
        "risa.dng @ Quick Collection",
        "risa.dng @ Risa",
    ];
    assert_eq!(filed(world.after(&start).await), expected);

    let set = "INSERT INTO AgLibraryCollection VALUES (601, '', 'Away missions', NULL, 0)";
    expected[1] = "Lightroom Collection Risa < Away missions";
    expected.insert(0, "Lightroom Collection Away missions < Collections");
    assert_eq!(filed(world.after(&[set]).await), expected);
    let said = page(&world).await;
    assert!(said.contains("Away missions › Risa"), "{said}");

    let loops = "UPDATE AgLibraryCollection SET parent = 602 WHERE id_local = 601";
    let tree = filed(world.after(&[loops]).await);
    assert!(tree.contains(&"risa.dng @ Risa".to_string()), "{tree:?}");
}

/// A mirror made with `skip_xmp` says what it cannot know, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_without_xmp_says_so() {
    let world = world(false).await;
    world.after(&[PHOTO, FILE]).await;
    let problems = world.problems().await.into_iter().collect::<Vec<_>>();
    assert_eq!(
        problems,
        ["deliberate_loss of Adobe_AdditionalMetadata:xmp"]
    );
}
