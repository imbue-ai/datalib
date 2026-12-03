//! The TNG Lightroom catalog against the real binary: its photos of Troi
//! and Worf carry a bare clock reading and no zone, as most older
//! cameras' do, so a source that names no `capture_time_zone` reads them
//! as UTC.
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

/// The render's `capture_time_assumed_utc` rows, as `(scope_kind, sample)`.
async fn assumed_utc(root: &Path) -> Vec<(String, String)> {
    let store = root
        .join(GROUP)
        .join("render_markdown/indexed_markdown.doltlite_db");
    let reader = datalib_etl::doltlite_raw::open_reader(&store, None)
        .await
        .unwrap()
        .expect("a render store with a main");
    let rows: Vec<(String, String)> = test_sql!(
        "SELECT scope_kind, sample FROM problems \
         WHERE rule = 'capture_time_assumed_utc' ORDER BY scope_key"
    )
    .query_as()
    .fetch_all(reader.pool())
    .await
    .unwrap();
    reader.close().await;
    rows
}

/// A warning on every photo read as UTC made Lightroom's Manage count
/// the number of such photos, over a hundred thousand on one library,
/// for one setting the source lacks. It is one warning on the source,
/// counting them, and naming the setting that clears it.
#[tokio::test]
async fn photos_read_as_utc_are_one_warning_on_the_source() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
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

    step(root, "render_markdown", serde_json::json!({}));
    let rows = assumed_utc(root).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let (scope_kind, sample) = &rows[0];
    assert_eq!(scope_kind, "entity");
    assert!(
        sample.starts_with("2 photos record no time zone"),
        "{sample}"
    );
    assert!(sample.contains("`capture_time_zone`"), "{sample}");
    assert!(sample.contains("`time_zone:unknown`"), "{sample}");

    step(
        root,
        "render_markdown",
        serde_json::json!({"capture_time_zone": "America/Los_Angeles"}),
    );
    assert_eq!(assumed_utc(root).await, []);
}
