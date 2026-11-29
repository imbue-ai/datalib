//! Golden of the Library tree with every level opened and what each place
//! holds, over `:ingested_tng` and the Lightroom fixture: each source that
//! holds places, its places as `GET /places` lists them, and under each
//! the threads, documents and photos `at:` finds there. The live bake
//! writes the same tree for a real library, counted rather than named
//! (`manual_e2e_live_sync_golden`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::library_tree::{self, Contents};

use crate::dolt_backend_integration::unique_db_path;
use crate::fixture_db_snapshot::fixture_db_path;
use crate::fixture_terms_snapshot::lightroom_index_path;

/// A data root holding a copy of `index`, where the applet reads it.
fn library(index: &Path) -> Arc<PathBuf> {
    let root = unique_db_path().parent().unwrap().to_path_buf();
    let to = datalib_core::layout::grid_index_db(&root);
    std::fs::create_dir_all(to.parent().unwrap()).expect("make the index's directory");
    std::fs::copy(index, &to).expect("copy the fixture's index");
    Arc::new(root)
}

async fn tree(index: &Path) -> String {
    let repo = DoltRepo::open(library(index)).await.expect("open the repo");
    library_tree::text(&repo, Contents::Named)
        .await
        .expect("read the tree")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_library_tree_is_as_recorded() {
    let tree = tree(&fixture_db_path()).await;
    assert!(!tree.contains("(no row)"), "an item with no row:\n{tree}");
    insta::assert_snapshot!("library_tree", tree);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lightroom_library_tree_is_as_recorded() {
    let tree = tree(&lightroom_index_path()).await;
    assert!(!tree.contains("(no row)"), "an item with no row:\n{tree}");
    insta::assert_snapshot!("lightroom_library_tree", tree);
}
