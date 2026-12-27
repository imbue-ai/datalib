//! Golden test of what the TNG account renders to.

use std::path::PathBuf;

use crate::support::{download, rendered};

fn fixture_dir() -> PathBuf {
    // Bazel sets `CHATGPT_FIXTURE_DIR` to a runfiles-relative path
    // and stages the fixture there via `data = [":tng_fixture"]`.
    // Cargo's `CARGO_MANIFEST_DIR` is the package source on disk.
    if let Ok(d) = std::env::var("CHATGPT_FIXTURE_DIR") {
        return PathBuf::from(d);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chatgpt_api")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renders_tng_fixture() {
    let root = tempfile::tempdir().unwrap();
    let raw = root.path().join("chatgpt_api/ingest");
    download(&fixture_dir(), &raw).await;
    let made = rendered(&raw).await;

    let mut bundle = String::new();
    for (uuid, body) in &made.pages {
        bundle.push_str(&format!("=== {uuid} ===\n{body}\n"));
    }
    insta::assert_snapshot!("tng_md_tree", bundle);
    let nodes = serde_json::to_string_pretty(&made.nodes).unwrap();
    insta::assert_snapshot!("tng_nodes", nodes);
}
