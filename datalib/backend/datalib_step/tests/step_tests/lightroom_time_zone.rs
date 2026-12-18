//! The TNG Lightroom catalog against the real binary: each of its photos
//! keeps its time zone one of the ways Lightroom keeps one, and Troi's
//! keeps none, as most older cameras' do, so a source that names no
//! `capture_time_zone` reads it as UTC.
use datalib_sql::test_sql;
use std::path::Path;
use std::process::{Command, Stdio};

const GROUP: &str = "tng_lightroom";

fn step(root: &Path, function: &str, params: serde_json::Value) {
    let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
        .args(["run", function, "lightroom"])
        .env("DATALIB_DAG_STEP", format!("{GROUP}/{function}"))
        .env("DATALIB_DAG_PARAMS", params.to_string())
        .env("DATALIB_DAG_INPUTS", format!("{GROUP}/ingest"))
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
}

/// The render's `capture_time_assumed_utc` problems: whether each is in a
/// photo's document, and what it says.
async fn assumed_utc(root: &Path) -> Vec<(bool, String)> {
    let store = root
        .join(GROUP)
        .join("render_markdown/indexed_markdown.doltlite_db");
    let reader = datalib_etl::doltlite_raw::open_reader(&store, None)
        .await
        .unwrap()
        .expect("a render store with a main");
    let rows: Vec<(bool, String)> = test_sql!(
        "SELECT n.document_uuid IS NOT NULL, n.name \
           FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid \
          WHERE p.code = 'capture_time_assumed_utc' ORDER BY p.scope_key"
    )
    .query_as()
    .fetch_all(reader.pool())
    .await
    .unwrap();
    reader.close().await;
    rows
}

/// Each photo's time and where its offset came from, by file name, as the
/// render store's `source_photos` keeps them.
async fn captured(root: &Path) -> Vec<(String, String, String)> {
    let store = root
        .join(GROUP)
        .join("render_markdown/indexed_markdown.doltlite_db");
    let reader = datalib_etl::doltlite_raw::open_reader(&store, None)
        .await
        .unwrap()
        .expect("a render store with a main");
    let rows: Vec<(String, String, String)> = test_sql!(
        "SELECT json_extract(photo_json, '$.file_name'), \
                json_extract(photo_json, '$.captured_at'), \
                json_extract(photo_json, '$.offset_from') \
           FROM source_photos ORDER BY 1"
    )
    .query_as()
    .fetch_all(reader.pool())
    .await
    .unwrap();
    reader.close().await;
    rows
}

fn ingest(root: &Path) {
    let catalog = root.join("TngCatalog.lrcat");
    std::fs::copy(
        std::env::var_os("LIGHTROOM_TNG_CATALOG").expect("LIGHTROOM_TNG_CATALOG"),
        &catalog,
    )
    .unwrap();
    step(
        root,
        "ingest",
        serde_json::json!({"catalog": {"path": catalog}}),
    );
}

/// Lightroom keeps a photo's offset on the XMP's `exif:DateTimeOriginal`
/// (Picard), on `photoshop:DateCreated` alone for an IPTC date (Data), or
/// in `captureTime` itself for a file whose only date is a modify date
/// (Worf); each photo is read at its own offset and says where it came
/// from, and Troi's, kept nowhere, is read as UTC.
#[tokio::test]
async fn each_photo_says_where_its_offset_came_from() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    ingest(root);
    step(root, "render_markdown", serde_json::json!({}));
    let row =
        |file: &str, at: &str, from: &str| (file.to_string(), at.to_string(), from.to_string());
    assert_eq!(
        captured(root).await,
        [
            row(
                "data_at_ops.dng",
                "2364-03-12T09:41:30-07:00",
                "date_created"
            ),
            row(
                "picard_ready_room.dng",
                "2364-03-12T09:15:00-07:00",
                "date_time_original"
            ),
            row(
                "troi_ten_forward.jpg",
                "2364-03-13T20:02:11+00:00",
                "assumed_utc"
            ),
            row(
                "worf_tactical.dng",
                "2364-03-14T06:00:00+02:00",
                "capture_time"
            ),
        ]
    );
}

/// A photo read as UTC carries its own warning, naming the setting that
/// clears it, so a render of only the photos that changed keeps each
/// one's right; the source names a zone and every warning goes.
#[tokio::test]
async fn a_photo_read_as_utc_carries_a_warning() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    ingest(root);

    step(root, "render_markdown", serde_json::json!({}));
    let rows = assumed_utc(root).await;
    assert_eq!(rows.len(), 1, "Troi's alone: {rows:#?}");
    let (in_a_document, says) = &rows[0];
    assert!(in_a_document);
    assert_eq!(
        says,
        "created_at was trimmed by the rule capture_time_assumed_utc: the photo records no time zone and the source names none \
         (`capture_time_zone`), so its time is read as UTC"
    );

    step(
        root,
        "render_markdown",
        serde_json::json!({"capture_time_zone": "America/Los_Angeles"}),
    );
    assert_eq!(assumed_utc(root).await, []);
}
