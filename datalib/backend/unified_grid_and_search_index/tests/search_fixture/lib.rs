//! The TNG fixture's data root for tests that search it: its rendered
//! documents, its grid index with the search index's tables, the vectors
//! its chunks were embedded as, and the Bazel-fetched embedding model, so
//! nothing reaches for the network. A test target that links this takes
//! `SEARCH_FIXTURE_DATA` and `SEARCH_FIXTURE_ENV` from `search_fixture.bzl`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A runfile named by an `$(rlocationpath …)` the BUILD file passed in.
fn runfile_from_env(var: &str) -> PathBuf {
    let rel = std::env::var(var)
        .unwrap_or_else(|_| panic!("{var} unset: is SEARCH_FIXTURE_ENV on the test rule?"));
    let r = runfiles::Runfiles::create().expect("runfiles");
    let p = r
        .rlocation(&rel)
        .unwrap_or_else(|| panic!("{var}={rel} not in runfiles"));
    assert!(p.exists(), "{var}={rel} resolved to a missing path {p:?}");
    p
}

/// A file the fixture built, copied to `to` and made writable: the
/// runfiles tree is read-only, and SQLite opens a database read-write.
fn copy_writable(var: &str, to: &Path) {
    std::fs::create_dir_all(to.parent().expect("a file has a directory")).expect("mkdir");
    std::fs::copy(runfile_from_env(var), to).unwrap_or_else(|e| panic!("copy {var}: {e}"));
    let mut perms = std::fs::metadata(to).expect("stat").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(to, perms).expect("chmod");
}

/// A models folder (`datalib_runtime::models::models_dir`) holding the
/// Bazel-fetched embedding model, one per test process. The model is
/// linked in, not copied, and the folder is writable, because verifying
/// the model writes a stamp beside it.
pub fn models_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().expect("a models folder");
        let at = dir
            .path()
            .join(datalib_runtime::models::EMBED_MODELS[0].relative_path());
        std::fs::create_dir_all(at.parent().expect("a model's folder")).expect("mkdir");
        std::os::unix::fs::symlink(runfile_from_env("SEARCH_FIXTURE_EMBED_MODEL_RLOC"), &at)
            .expect("link the model");
        dir
    })
    .path()
    .to_path_buf()
}

/// The fixture's rendered documents, grid index, search index and
/// vectors, under `dst`. A search of it embeds its query with the model
/// in [`models_dir`].
pub fn materialize_root(dst: &Path) {
    let status = Command::new("tar")
        .arg("-xf")
        .arg(runfile_from_env("SEARCH_FIXTURE_RENDERED_RLOC"))
        .arg("-C")
        .arg(dst)
        .arg("--strip-components=1")
        .status()
        .expect("spawn tar");
    assert!(
        status.success(),
        "extracting the rendered tree failed: {status}"
    );
    copy_writable(
        "SEARCH_FIXTURE_GRID_RLOC",
        &datalib_runtime::layout::grid_index_db(dst),
    );
    datalib_search_index::vector_file::copy_cache(
        &runfile_from_env("SEARCH_FIXTURE_VECTORS_RLOC"),
        &datalib_runtime::layout::inference_cache_db(dst),
    )
    .expect("copy the inference cache and its vectors file");
}

/// The fixture's grid index as its sync left it, before any search
/// index step wrote into it: a root no keyword pass has run on.
pub fn copy_grid_index(dst: &Path) {
    copy_writable(
        "SEARCH_FIXTURE_PLAIN_GRID_RLOC",
        &datalib_runtime::layout::grid_index_db(dst),
    );
}

/// A root holding only the grid index a source synced on its own wrote
/// (`tests/fixtures/tng_source.bzl`), named by `var`'s `$(rlocationpath …)`.
pub fn materialize_index_root(var: &str, dst: &Path) {
    copy_writable(var, &datalib_runtime::layout::grid_index_db(dst));
}
