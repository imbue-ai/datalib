//! Snapshot of the TNG fixture's `backend_index.sqlite` contents.

use std::path::PathBuf;

use datalib_store_dump::{dump, store_as_jsonl, Keep};
use serde_json::{json, Map, Value};

pub(crate) fn fixture_db_path() -> PathBuf {
    if let Ok(r) = runfiles::Runfiles::create() {
        if let Some(candidate) = r.rlocation("_main/tests/fixtures/ingested/backend_index.sqlite") {
            if candidate.exists() {
                return candidate;
            }
        }
    }
    let cargo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let bazel_bin = cargo_root
        .join("../../../bazel-bin/tests/fixtures/ingested/backend_index.sqlite")
        .canonicalize()
        .unwrap_or_else(|_| {
            panic!(
                "fixture backend_index.sqlite not found. Run \
                 `bazelisk build //tests/fixtures:ingested_tng` first."
            )
        });
    bazel_bin
}

/// A local file's own path is the build sandbox's.
fn stable_source_url(url: &str) -> String {
    match url.strip_prefix("file://") {
        Some(rest) => format!("file://…/{}", rest.rsplit('/').next().unwrap_or(rest)),
        None => url.to_string(),
    }
}

/// What a row says beside the text it stands for: a document's text is the
/// render preview's to show, and the terms have a snapshot of their own
/// (`fixture_terms_snapshot`). A row's text is in its `body_hash_blake3`.
const NOT_SHOWN: &[&str] = &["preview", "front", "supplied_terms"];

/// `row` as the snapshot has it. A field that is not there is null; one
/// that is empty is written `""`.
fn shown(row: &Map<String, Value>) -> Value {
    let cells = row
        .iter()
        .filter(|(k, v)| !v.is_null() && !NOT_SHOWN.contains(&k.as_str()));
    let cells = cells.map(|(k, v)| {
        let v = match (k.as_str(), v.as_str()) {
            ("source_url", Some(url)) => json!(stable_source_url(url)),
            ("body_hash_blake3" | "text_hash_blake3", Some(hash)) => {
                json!(hash.get(..16).unwrap_or(hash))
            }
            _ => v.clone(),
        };
        (k.clone(), v)
    });
    Value::Object(cells.collect())
}

/// Dumped as `//datalib/backend/dag:manual_e2e_live_sync_golden` (the
/// sync of real accounts into goldens) dumps its stores. `git diff
/// --word-diff` shows which field of a row moved.
#[tokio::test]
async fn snapshot_grid_rows_and_documents() {
    let path = fixture_db_path().canonicalize().expect("the fixture index");
    let dump = dump(&path, |t| match t {
        "grid_rows" | "documents" => Keep::Rows,
        _ => Keep::Nothing,
    })
    .await;
    let rows = |t: &str| {
        dump[t]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
    };
    let snapshot = json!({
        "grid_rows": rows("grid_rows").map(shown).collect::<Vec<_>>(),
        "documents": rows("documents").map(shown).collect::<Vec<_>>(),
    });
    insta::assert_snapshot!("fixture_backend_index", store_as_jsonl(&snapshot));
}
