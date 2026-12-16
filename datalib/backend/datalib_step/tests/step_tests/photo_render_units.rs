//! Lightroom and Apple Photos against the real binary, synced twice with
//! one edit between: each photo is a render unit of its own, so the
//! second render builds only the photos the edit touched, and a photo
//! that left the catalog, or went to Photos' trash, loses its document.
//! Both used to read the whole store and render every photo on any
//! change.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use datalib_sql::{test_sql, test_sql_id, Sql};

/// `datalib-step run <args>` as `group/<function>`; its stdout.
fn step(root: &Path, group: &str, args: &[&str], params: serde_json::Value) -> String {
    let function = args[0];
    let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
        .arg("run")
        .args(args)
        .env("DATALIB_DAG_STEP", format!("{group}/{function}"))
        .env("DATALIB_DAG_PARAMS", params.to_string())
        .env("DATALIB_DAG_INPUTS", format!("{group}/ingest"))
        .env("DATALIB_DAG_DATA_ROOT", root)
        .env("DATALIB_CACHE_DIR", root.join("cache"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn datalib-step");
    assert!(
        out.status.success(),
        "{function}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The last value a step reported for the metric `name`, 0 if none.
fn metric(stdout: &str, name: &str) -> u64 {
    stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["event"] == "metric" && v["name"] == name)
        .filter_map(|v| v["value"].as_u64())
        .next_back()
        .unwrap_or(0)
}

/// How many documents a render step wrote.
fn rendered(stdout: &str) -> u64 {
    metric(stdout, "documents_rendered_total")
}

/// How many documents a render step removed.
fn removed(stdout: &str) -> u64 {
    metric(stdout, "documents_removed_total")
}

/// Runs `stmts` against a plain SQLite file, as the app that owns it would.
async fn edit(db: &Path, stmts: &[&str]) {
    // A Bazel runfile is read-only, and `fs::copy` keeps the mode.
    let mut perms = std::fs::metadata(db).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(db, perms).unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect(&format!("sqlite://{}", db.display()))
        .await
        .unwrap();
    for s in stmts {
        // Test: literal edits written by the test itself.
        Sql::dynamic(test_sql_id!(), *s)
            .query()
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
}

/// Each photo the render store holds, by file name, with its
/// `NormalizedPhoto` as JSON.
async fn photos(root: &Path, group: &str) -> Vec<(String, serde_json::Value)> {
    let store = root
        .join(group)
        .join("render_markdown/indexed_markdown.doltlite_db");
    let reader = datalib_etl::doltlite_raw::open_reader(&store, None)
        .await
        .unwrap()
        .expect("a render store with a main");
    let rows: Vec<(String, String)> = test_sql!(
        "SELECT json_extract(photo_json, '$.file_name'), photo_json \
           FROM source_photos ORDER BY 1"
    )
    .query_as()
    .fetch_all(reader.pool())
    .await
    .unwrap();
    reader.close().await;
    rows.into_iter()
        .map(|(name, json)| (name, serde_json::from_str(&json).unwrap()))
        .collect()
}

fn named<'a>(photos: &'a [(String, serde_json::Value)], file: &str) -> &'a serde_json::Value {
    &photos
        .iter()
        .find(|(name, _)| name == file)
        .unwrap_or_else(|| panic!("no {file} among {photos:#?}"))
        .1
}

const LIGHTROOM: &str = "tng_lightroom";

/// The TNG catalog, copied where a person keeps one, and ingested.
fn lightroom(root: &Path) -> PathBuf {
    let catalog = root.join("TngCatalog.lrcat");
    std::fs::copy(
        std::env::var_os("LIGHTROOM_TNG_CATALOG").expect("LIGHTROOM_TNG_CATALOG"),
        &catalog,
    )
    .unwrap();
    lightroom_ingest(root, &catalog);
    catalog
}

fn lightroom_ingest(root: &Path, catalog: &Path) {
    step(
        root,
        LIGHTROOM,
        &["ingest", "lightroom"],
        serde_json::json!({"catalog": {"path": catalog}}),
    );
}

fn lightroom_render(root: &Path) -> String {
    step(
        root,
        LIGHTROOM,
        &["render_markdown", "lightroom"],
        serde_json::json!({}),
    )
}

/// A star on one photo rendered all four again; the forward scan finds
/// Data's `Adobe_images` row, and a caption on Troi's `AgLibraryIPTC`
/// row, which names her by its `image`.
#[tokio::test]
async fn lightroom_renders_only_the_photo_an_edit_touched() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let catalog = lightroom(root);
    assert_eq!(rendered(&lightroom_render(root)), 4);

    edit(
        &catalog,
        &["UPDATE Adobe_images SET rating = 1 WHERE id_local = 102"],
    )
    .await;
    lightroom_ingest(root, &catalog);
    let out = lightroom_render(root);
    assert_eq!(rendered(&out), 1, "{out}");
    assert_eq!(
        named(&photos(root, LIGHTROOM).await, "data_at_ops.dng")["rating"],
        1
    );

    edit(
        &catalog,
        &["UPDATE AgLibraryIPTC SET caption = 'Counselor Troi, off duty.' WHERE image = 103"],
    )
    .await;
    lightroom_ingest(root, &catalog);
    let out = lightroom_render(root);
    assert_eq!(rendered(&out), 1, "{out}");
    assert_eq!(
        named(&photos(root, LIGHTROOM).await, "troi_ten_forward.jpg")["caption"],
        "Counselor Troi, off duty."
    );
}

/// A keyword's row belongs to no one photo; Picard's declares it, so
/// renaming it renders Picard and no one else.
#[tokio::test]
async fn lightroom_renders_the_photos_a_renamed_keyword_is_on() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let catalog = lightroom(root);
    lightroom_render(root);

    edit(
        &catalog,
        &["UPDATE AgLibraryKeyword SET name = 'Main bridge' WHERE id_local = 202"],
    )
    .await;
    lightroom_ingest(root, &catalog);
    let out = lightroom_render(root);
    assert_eq!(rendered(&out), 1, "{out}");
    let held = photos(root, LIGHTROOM).await;
    let keywords = &named(&held, "picard_ready_room.dng")["keywords"];
    assert!(keywords.to_string().contains("Main bridge"), "{keywords}");
}

/// A photo removed from the catalog loses its document on a render that
/// reads only what changed.
#[tokio::test]
async fn lightroom_drops_a_photo_removed_from_the_catalog() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let catalog = lightroom(root);
    lightroom_render(root);

    edit(
        &catalog,
        &[
            "DELETE FROM AgLibraryKeywordImage WHERE image = 104",
            "DELETE FROM AgLibraryCollectionImage WHERE image = 104",
            "DELETE FROM Adobe_images WHERE id_local = 104",
        ],
    )
    .await;
    lightroom_ingest(root, &catalog);
    let out = lightroom_render(root);
    assert_eq!(removed(&out), 1, "{out}");
    assert_eq!(rendered(&out), 0, "{out}");
    let left: Vec<String> = photos(root, LIGHTROOM)
        .await
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        left,
        [
            "data_at_ops.dng",
            "picard_ready_room.dng",
            "troi_ten_forward.jpg"
        ]
    );
}

const PHOTOS: &str = "tng_photos";

/// The TNG Photos library as real files under `dir`, ingested; its
/// bundle.
fn apple_photos(dir: &Path, root: &Path) -> PathBuf {
    let db = PathBuf::from(std::env::var_os("APPLE_PHOTOS_TNG_DB").expect("APPLE_PHOTOS_TNG_DB"));
    let bundle = dir.join("Tng.photoslibrary");
    crate::apple_photos_pictures::copy_tree(db.parent().unwrap().parent().unwrap(), &bundle);
    apple_photos_ingest(root, &bundle);
    bundle
}

fn apple_photos_ingest(root: &Path, bundle: &Path) {
    step(
        root,
        PHOTOS,
        &["ingest", "apple_photos"],
        serde_json::json!({"library": {"path": bundle}}),
    );
}

fn apple_photos_render(root: &Path, bundle: &Path) -> String {
    step(
        root,
        PHOTOS,
        &["render_markdown", "apple_photos"],
        serde_json::json!({"library_path": bundle}),
    )
}

fn photos_db(bundle: &Path) -> PathBuf {
    bundle.join("database/Photos.sqlite")
}

/// A heart on one photo, a title on another's attributes row and a
/// keyword renamed: each renders the photos it is about and no other.
#[tokio::test]
async fn apple_photos_renders_only_the_photos_an_edit_touched() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("root");
    let bundle = apple_photos(d.path(), &root);
    let out = apple_photos_render(&root, &bundle);
    assert_eq!(rendered(&out), 7, "{out}");

    edit(
        &photos_db(&bundle),
        &["UPDATE ZASSET SET ZFAVORITE = 1 WHERE Z_PK = 2"],
    )
    .await;
    apple_photos_ingest(&root, &bundle);
    let out = apple_photos_render(&root, &bundle);
    assert_eq!(rendered(&out), 1, "{out}");
    let data = "IMG_0012.jpeg";
    assert_eq!(named(&photos(&root, PHOTOS).await, data)["favorite"], true);

    edit(
        &photos_db(&bundle),
        &["UPDATE ZADDITIONALASSETATTRIBUTES SET ZTITLE = 'Data, at ops' WHERE ZASSET = 2"],
    )
    .await;
    apple_photos_ingest(&root, &bundle);
    let out = apple_photos_render(&root, &bundle);
    assert_eq!(rendered(&out), 1, "{out}");
    assert_eq!(
        named(&photos(&root, PHOTOS).await, data)["title"],
        "Data, at ops"
    );

    // "Red alert" is on Worf's photo alone.
    edit(
        &photos_db(&bundle),
        &["UPDATE ZKEYWORD SET ZTITLE = 'Yellow alert' WHERE Z_PK = 402"],
    )
    .await;
    apple_photos_ingest(&root, &bundle);
    let out = apple_photos_render(&root, &bundle);
    assert_eq!(rendered(&out), 1, "{out}");
    let worf = "IMG_0014.jpeg";
    let held = photos(&root, PHOTOS).await;
    let keywords = &named(&held, worf)["keywords"];
    assert!(keywords.to_string().contains("Yellow alert"), "{keywords}");
}

/// A photo put in Recently Deleted loses its document, and one taken out
/// of it gets one, on renders that read only what changed.
#[tokio::test]
async fn apple_photos_drops_a_photo_put_in_the_trash() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("root");
    let bundle = apple_photos(d.path(), &root);
    apple_photos_render(&root, &bundle);
    let troi = "IMG_0013.heic";
    let out_of_focus = "IMG_0016.jpeg";
    let held = |photos: &[(String, serde_json::Value)], file: &str| {
        photos.iter().any(|(name, _)| name == file)
    };
    let before = photos(&root, PHOTOS).await;
    assert!(held(&before, troi) && !held(&before, out_of_focus));

    edit(
        &photos_db(&bundle),
        &[
            "UPDATE ZASSET SET ZTRASHEDSTATE = 1 WHERE Z_PK = 3",
            "UPDATE ZASSET SET ZTRASHEDSTATE = 0 WHERE Z_PK = 6",
        ],
    )
    .await;
    apple_photos_ingest(&root, &bundle);
    let out = apple_photos_render(&root, &bundle);
    assert_eq!(rendered(&out), 1, "{out}");
    assert_eq!(removed(&out), 1, "{out}");
    let after = photos(&root, PHOTOS).await;
    assert!(!held(&after, troi), "{after:#?}");
    assert!(held(&after, out_of_focus), "{after:#?}");
    assert_eq!(after.len(), before.len());
}
