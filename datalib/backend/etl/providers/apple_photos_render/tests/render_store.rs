//! Whatever order a library's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_apple_photos::joins::{Join, JoinTables};
use datalib_etl_apple_photos::schema_raw::PHOTOS_INDEXES;
use datalib_etl_apple_photos_render::organize::ApplePhotos;
use datalib_etl_organize_replay::{rendered, World};

/// The mirror's tables, as far as the render reads them.
const TABLES: &[&str] = &[
    "CREATE TABLE ZASSET (Z_PK INTEGER, ZUUID TEXT PRIMARY KEY, ZTRASHEDSTATE INTEGER, \
     ZKIND INTEGER, ZFAVORITE INTEGER, ZDATECREATED REAL, ZMODIFICATIONDATE REAL, \
     ZDURATION REAL, ZLATITUDE REAL, ZLONGITUDE REAL, ZWIDTH INTEGER, ZHEIGHT INTEGER, \
     ZDIRECTORY TEXT, ZFILENAME TEXT)",
    "CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZASSET INTEGER, \
     ZORIGINALFILENAME TEXT, ZTITLE TEXT, ZTIMEZONEOFFSET INTEGER, ZORIGINALWIDTH INTEGER, \
     ZORIGINALHEIGHT INTEGER)",
    "CREATE TABLE ZASSETDESCRIPTION (Z_PK INTEGER PRIMARY KEY, ZASSETATTRIBUTES INTEGER, \
     ZLONGDESCRIPTION TEXT)",
    "CREATE TABLE ZEXTENDEDATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZASSET INTEGER, ZISO INTEGER, \
     ZAPERTURE REAL, ZSHUTTERSPEED REAL, ZFOCALLENGTH REAL, ZCAMERAMAKE TEXT, \
     ZCAMERAMODEL TEXT, ZLENSMODEL TEXT)",
    "CREATE TABLE ZDETECTEDFACE (Z_PK INTEGER PRIMARY KEY, ZASSETFORFACE INTEGER, \
     ZPERSONFORFACE INTEGER, ZCENTERX REAL, ZCENTERY REAL, ZSIZE REAL)",
    "CREATE TABLE ZGENERICALBUM (Z_PK INTEGER, ZUUID TEXT PRIMARY KEY, ZKIND INTEGER, \
     ZTRASHEDSTATE INTEGER, ZPARENTFOLDER INTEGER, ZTITLE TEXT)",
    "CREATE TABLE ZKEYWORD (Z_PK INTEGER, ZUUID TEXT PRIMARY KEY, ZTITLE TEXT)",
    "CREATE TABLE ZPERSON (Z_PK INTEGER PRIMARY KEY, ZPERSONUUID TEXT, ZFULLNAME TEXT, \
     ZDISPLAYNAME TEXT)",
    "CREATE TABLE Z_1KEYWORDS (Z_1ASSETATTRIBUTES INTEGER, Z_52KEYWORDS INTEGER, \
     PRIMARY KEY (Z_1ASSETATTRIBUTES, Z_52KEYWORDS))",
    "CREATE TABLE Z_33ASSETS (Z_33ALBUMS INTEGER, Z_3ASSETS INTEGER, \
     PRIMARY KEY (Z_33ALBUMS, Z_3ASSETS))",
    "CREATE INDEX album_join_by_asset ON Z_33ASSETS (Z_3ASSETS)",
];

fn source() -> ApplePhotos {
    let join = |table: &str, photo: &str, other: &str| {
        Some(Join {
            table: table.into(),
            photo: photo.into(),
            other: other.into(),
        })
    };
    let joins = JoinTables {
        keywords: join("Z_1KEYWORDS", "Z_1ASSETATTRIBUTES", "Z_52KEYWORDS"),
        albums: join("Z_33ASSETS", "Z_3ASSETS", "Z_33ALBUMS"),
    };
    let bundle = "/Users/picard/Pictures/Enterprise.photoslibrary".to_string();
    ApplePhotos::new("tng".into(), Some(bundle), &joins)
}

async fn world() -> World<ApplePhotos> {
    let tables = TABLES.iter().map(|t| t.to_string());
    let indexes = PHOTOS_INDEXES.iter().map(|ix| ix.create_sql());
    World::new(source(), &tables.chain(indexes).collect::<Vec<_>>()).await
}

const PHOTO: &str = "INSERT INTO ZASSET (Z_PK, ZUUID, ZWIDTH, ZHEIGHT, ZDIRECTORY, ZFILENAME) \
                     VALUES (1, 'IMG-1', 600, 400, '1', 'IMG-1.jpeg')";

/// The tree but for the library itself and its sections.
fn filed(tree: BTreeSet<String>) -> Vec<String> {
    let own = ["Apple Photos Library", "Apple Photos Section"];
    let rest = tree.into_iter();
    rest.filter(|line| !own.iter().any(|kind| line.starts_with(kind)))
        .collect()
}

/// The page of the only photo there is.
async fn page(world: &World<ApplePhotos>) -> String {
    let made = rendered(&source(), world.raw_dir()).await.unwrap();
    let mut pages = made.pages.into_values();
    let page = pages.next().expect("a page");
    assert!(pages.next().is_none(), "one photo");
    page
}

/// Each row that says something of a photo comes after it, and is on its
/// page once it does; its name is its title, else its file's.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_is_what_its_rows_come_to_say() {
    let world = world().await;
    let tree = filed(world.after(&[PHOTO]).await);
    assert_eq!(tree, ["Photo IMG-1.jpeg < Enterprise"]);
    let tree = world.after(&["UPDATE ZASSET SET ZDATECREATED = 0"]).await;
    assert!(
        tree.iter().any(|line| line.starts_with("Problem")
            && line.contains("capture_time_assumed_utc")
            && line.ends_with("< IMG-1.jpeg")),
        "{tree:?}"
    );
    assert!(page(&world)
        .await
        .contains("Taken: 2001-01-01T00:00:00+00:00"));

    let named = "INSERT INTO ZADDITIONALASSETATTRIBUTES (Z_PK, ZASSET, ZORIGINALFILENAME, \
                 ZTITLE, ZTIMEZONEOFFSET) VALUES (11, 1, 'risa.jpeg', 'Risa', 3600)";
    let captioned = "INSERT INTO ZASSETDESCRIPTION VALUES (21, 11, 'Two moons.')";
    let tree = filed(world.after(&[captioned, named]).await);
    assert_eq!(tree, ["Photo Risa < Enterprise"]);
    let said = page(&world).await;
    assert!(said.contains("Taken: 2001-01-01T01:00:00+01:00"), "{said}");
    assert!(said.contains("File: risa.jpeg"), "{said}");
    assert!(said.contains("Two moons."), "{said}");

    world
        .after(&["UPDATE ZASSETDESCRIPTION SET ZLONGDESCRIPTION = 'One moon.'"])
        .await;
    assert!(page(&world).await.contains("One moon."));
    let trashed = "UPDATE ZASSET SET ZTRASHEDSTATE = 1";
    assert!(filed(world.after(&[trashed]).await).is_empty());
    let kept = "UPDATE ZASSET SET ZTRASHEDSTATE = 0";
    assert_eq!(filed(world.after(&[kept]).await), tree);
    assert!(filed(world.after(&["DELETE FROM ZASSET"]).await).is_empty());
}

/// An album is under its folders, and a photo in it says so by its whole
/// path; a folder renamed, or gone, is so on both.
#[tokio::test(flavor = "multi_thread")]
async fn an_album_is_under_its_folders() {
    let world = world().await;
    let filing = "INSERT INTO Z_33ASSETS VALUES (52, 1)";
    let album = "INSERT INTO ZGENERICALBUM VALUES (52, 'TEN', 2, 0, 53, 'Ten Forward')";
    let tree = filed(world.after(&[PHOTO, filing, album]).await);
    assert_eq!(
        tree,
        ["Photo IMG-1.jpeg < Enterprise"],
        "its folder is not there"
    );

    let folder = "INSERT INTO ZGENERICALBUM VALUES (53, 'OFF', 4000, 0, 50, 'Off duty')";
    let top = "INSERT INTO ZGENERICALBUM VALUES (50, 'TOP', 3999, 0, NULL, NULL)";
    let import = "INSERT INTO ZGENERICALBUM VALUES (54, 'IN', 1506, 0, 50, 'Import')";
    let tree = filed(world.after(&[folder, top, import]).await);
    assert_eq!(
        tree,
        [
            "Apple Photos Album Ten Forward < Off duty",
            "Apple Photos Folder Off duty < Albums",
            "IMG-1.jpeg @ Ten Forward",
            "Photo IMG-1.jpeg < Enterprise",
        ]
    );
    assert!(page(&world)
        .await
        .contains("Albums: Off duty › Ten Forward"));

    let renamed = "UPDATE ZGENERICALBUM SET ZTITLE = 'Shore leave' WHERE Z_PK = 53";
    let tree = filed(world.after(&[renamed]).await);
    assert_eq!(tree[1], "Apple Photos Folder Shore leave < Albums");
    assert!(page(&world)
        .await
        .contains("Albums: Shore leave › Ten Forward"));

    let loops = "UPDATE ZGENERICALBUM SET ZPARENTFOLDER = 53 WHERE Z_PK = 53";
    let tree = filed(world.after(&[loops]).await);
    assert_eq!(tree, ["Photo IMG-1.jpeg < Enterprise"]);
    assert!(!page(&world).await.contains("Albums:"));
}

/// A photo is filed under its keywords and the people in it. Someone nobody
/// named is not in it until they are named, and two faces of one person are
/// one of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_photo_is_filed_under_its_keywords_and_people() {
    let world = world().await;
    let start = [
        PHOTO,
        "INSERT INTO ZADDITIONALASSETATTRIBUTES (Z_PK, ZASSET) VALUES (11, 1)",
        "INSERT INTO Z_1KEYWORDS VALUES (11, 401)",
        "INSERT INTO ZDETECTEDFACE VALUES (71, 1, 81, 0.5, 0.5, 0.1), \
         (72, 1, 81, 0.2, 0.2, 0.2)",
        "INSERT INTO ZPERSON VALUES (81, 'C1D2E3F4-0081-4000-8000-000000000081', NULL, NULL)",
    ];
    let tree = filed(world.after(&start).await);
    assert_eq!(tree, ["Photo IMG-1.jpeg < Enterprise"]);

    let named = "UPDATE ZPERSON SET ZDISPLAYNAME = 'Data'";
    let keyword = "INSERT INTO ZKEYWORD VALUES (401, 'KW', 'Bridge')";
    let tree = filed(world.after(&[named, keyword]).await);
    assert_eq!(
        tree,
        [
            "Apple Photos Keyword Bridge < Keywords",
            "Apple Photos Person Data < People",
            "IMG-1.jpeg @ Bridge",
            "IMG-1.jpeg @ Data",
            "Photo IMG-1.jpeg < Enterprise",
        ]
    );
    let said = page(&world).await;
    assert_eq!(said.matches("[Data](").count(), 1, "{said}");
    assert!(said.contains("Keywords: Bridge"), "{said}");

    let gone = ["DELETE FROM Z_1KEYWORDS", "DELETE FROM ZDETECTEDFACE"];
    let tree = filed(world.after(&gone).await);
    assert!(!tree.iter().any(|line| line.contains('@')), "{tree:?}");
    assert!(!page(&world).await.contains("Bridge"));
}
