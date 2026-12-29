//! Golden test of what the TNG export renders to.

use std::path::{Path, PathBuf};

use datalib_etl_claude::ingest::export::{ingest, IngestOptions};
use datalib_etl_claude_render::organize::Claude;
use datalib_etl_organize_replay::{self as organize_replay, Rendered};

fn fixture_dir() -> PathBuf {
    if let Ok(d) = std::env::var("CLAUDE_FIXTURE_DIR") {
        return PathBuf::from(d);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_export")
}

/// The fixture as a person would have it, unpacked: the tree bazel stages
/// is links, and an export's reader does not follow one.
pub(crate) fn unpacked_fixture() -> tempfile::TempDir {
    fn copy(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let dest = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy(&entry.path(), &dest);
            } else {
                std::fs::copy(entry.path(), &dest).unwrap();
            }
        }
    }
    let unpacked = tempfile::tempdir().expect("a directory for the fixture");
    copy(&fixture_dir(), unpacked.path());
    unpacked
}

async fn ingest_fixture(raw: &Path) {
    let db =
        datalib_etl_claude::ingest::RawDb::open(&datalib_etl_claude::ingest::db::db_path_for(raw))
            .await
            .expect("open raw store");
    let export = unpacked_fixture();
    ingest(IngestOptions {
        db: db.clone(),
        input_path: export.path().to_path_buf(),
        now: "2026-09-04T00:00:00-07:00".to_string(),
        when_deleted_upstream: Default::default(),
        progress: Default::default(),
        control: Default::default(),
    })
    .await
    .expect("ingest the TNG export");

    // Commit what the ingest wrote, the way the processor's
    // `RawStoreSession` does in production. Render pins HEAD, so an
    // uncommitted row is invisible to it.
    //
    // On the handle the ingest already holds: reopening here would be a
    // second live connection to the store, and one of the two commits
    // would fail with `commit conflict`.
    datalib_etl::store_handle::RawStoreHandle::commit_all(&db, "test: claude ingest")
        .await
        .expect("commit the ingest");
    // Closed, not dropped: whatever reads this store next is a second
    // connection until this one is actually gone.
    db.close().await;
}

/// Render the raw store in `raw`, a step's directory, as the source whose
/// directory that one is in.
pub(crate) async fn rendered(raw: &Path) -> Rendered {
    let files_in = datalib_etl::blob_cas::step_of_tree(raw);
    let source = Claude {
        source_id: files_in.split('/').next().unwrap().to_string(),
        files_in,
        max_project_doc_bytes: Some(128 * 1024),
    };
    organize_replay::rendered(&source, raw)
        .await
        .expect("render")
}

#[tokio::test(flavor = "multi_thread")]
async fn renders_tng_fixture() {
    let root = tempfile::tempdir().expect("raw");
    let raw = root.path().join("claude_export/ingest");
    std::fs::create_dir_all(&raw).unwrap();
    ingest_fixture(&raw).await;
    let made = rendered(&raw).await;

    let mut bundle = String::new();
    for (uuid, body) in &made.pages {
        bundle.push_str(&format!("=== {uuid} ===\n{body}\n"));
    }
    insta::assert_snapshot!("tng_md_tree", bundle);
    let nodes = serde_json::to_string_pretty(&made.nodes).unwrap();
    insta::assert_snapshot!("tng_nodes", nodes);

    // The `stellar_cartography` project carries no `created_at` or
    // `updated_at`, a real shape: neither it nor what it says of itself
    // has a date, never a made-up epoch.
    let of = Some("70000002-1701-4d00-8000-000000000702");
    let undated = made.nodes.iter().filter(|n| n.upstream_id.as_deref() == of);
    let dates: Vec<_> = undated.map(|n| &n.created_at).collect();
    assert!(dates.len() > 1, "a project and its sections");
    assert!(dates.iter().all(|d| d.is_none()), "{dates:?}");
}
