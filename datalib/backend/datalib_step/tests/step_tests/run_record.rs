//! Every download leaves its row in `sync_runs`, against the real binary
//! over the SMS fixture.
use std::process::{Command, Stdio};

use serde_json::Value;

/// Only the sources that opened a row themselves wrote one, and a source
/// that reads files, as SMS does, wrote none: its store could not say
/// when it last ran, how that ended, or with what params.
#[test]
fn a_download_that_reads_files_leaves_its_row_with_its_params() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let fixture = crate::sms_fixture_in(root);
    let params = serde_json::json!({ "backup": { "path": fixture } });
    let out = Command::new(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"))
        .env("DATALIB_DAG_PARAMS", params.to_string())
        .env("DATALIB_DAG_STEP", "phone/ingest")
        .args(["run", "ingest", "sms_backup_restore"])
        .env("DATALIB_DAG_DATA_ROOT", root)
        .env("DATALIB_CACHE_DIR", root.join("cache"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn datalib-step");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let store = datalib_etl::raw_layout::entities_db(&root.join("phone/ingest"));
    let rows = crate::interrupt::doltlite(&store, "SELECT status, config FROM sync_runs");
    let [row] = rows.as_slice() else {
        panic!("one run, one row: {rows:?}");
    };
    let (status, config) = row.split_once('|').unwrap();
    assert_eq!(status, "ok");
    assert_eq!(serde_json::from_str::<Value>(config).unwrap(), params);
}
