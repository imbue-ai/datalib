//! The folders outside a library that Datalib's programs write, shared by
//! every data root on this host: where pinned fetches are kept (Node
//! runtimes, model files), the fingerprint cache's folder, and latchkey's.
//! A step's sandbox lets it write these (`datalib_step_sandbox`).

use std::ffi::OsString;
use std::path::PathBuf;

use datalib_env::HOME;

/// `None` when neither `$XDG_CACHE_HOME` nor the home folder is set.
pub fn cache_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(xdg) if !xdg.is_empty() => PathBuf::from(xdg),
        _ => PathBuf::from(std::env::var_os(HOME)?).join(".cache"),
    };
    Some(base.join("datalib"))
}

/// Where the fingerprint cache lives (`datalib_etl_files::fingerprint_cache`):
/// `$DATALIB_CACHE_DIR`, else `$XDG_CACHE_HOME/datalib`, else the
/// platform's cache folder's `datalib`. `Err` says why there is none.
pub fn fingerprint_cache_dir() -> Result<PathBuf, String> {
    fingerprint_cache_dir_from(|key| std::env::var_os(key), cfg!(target_os = "macos"))
}

fn fingerprint_cache_dir_from(
    var: impl Fn(&str) -> Option<OsString>,
    macos: bool,
) -> Result<PathBuf, String> {
    if let Some(dir) = var("DATALIB_CACHE_DIR") {
        return Ok(PathBuf::from(dir));
    }
    // Bazel sets TEST_TMPDIR for every test and the processes it spawns.
    // What follows is the developer's real cache, where every sandbox path
    // a test scans would stay as a dead row.
    if var("TEST_TMPDIR").is_some() {
        return Err(
            "DATALIB_CACHE_DIR is not set under a bazel test (TEST_TMPDIR is): \
             point it at a directory under $TEST_TMPDIR rather than writing \
             sandbox paths into this host's fingerprint cache"
                .into(),
        );
    }
    if let Some(dir) = var("XDG_CACHE_HOME") {
        return Ok(PathBuf::from(dir).join("datalib"));
    }
    let home = var(HOME)
        .map(PathBuf::from)
        .ok_or("neither DATALIB_CACHE_DIR, XDG_CACHE_HOME nor the home folder is set")?;
    let base = if macos {
        home.join("Library").join("Caches")
    } else {
        home.join(".cache")
    };
    Ok(base.join("datalib"))
}

/// latchkey's own directory: `$LATCHKEY_DIRECTORY`, else `~/.latchkey`.
pub fn latchkey_dir() -> Option<PathBuf> {
    latchkey_dir_from(
        std::env::var_os("LATCHKEY_DIRECTORY"),
        std::env::var_os(HOME),
    )
}

fn latchkey_dir_from(dir: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    match dir.filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => Some(PathBuf::from(home.filter(|h| !h.is_empty())?).join(".latchkey")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn the_fingerprint_cache_is_in_a_cache_dir_not_a_data_root() {
        // Host state must not land somewhere that gets synced or copied.
        let resolve = |pairs: &[(&str, &str)], macos| fingerprint_cache_dir_from(env(pairs), macos);
        assert_eq!(
            resolve(
                &[("DATALIB_CACHE_DIR", "/tmp/explicit"), (HOME, "/h")],
                true
            )
            .unwrap(),
            PathBuf::from("/tmp/explicit")
        );
        assert_eq!(
            resolve(&[("XDG_CACHE_HOME", "/tmp/xdg"), (HOME, "/h")], true).unwrap(),
            PathBuf::from("/tmp/xdg/datalib")
        );
        assert_eq!(
            resolve(&[(HOME, "/h")], true).unwrap(),
            PathBuf::from("/h/Library/Caches/datalib")
        );
        assert_eq!(
            resolve(&[(HOME, "/h")], false).unwrap(),
            PathBuf::from("/h/.cache/datalib")
        );
    }

    /// Guards the leak that left ~190k dead sandbox rows in a developer's
    /// real cache: a bazel test must name its own cache directory.
    #[test]
    fn a_bazel_test_must_name_its_fingerprint_cache_dir() {
        let under_test = [
            ("TEST_TMPDIR", "/t"),
            (HOME, "/h"),
            ("XDG_CACHE_HOME", "/x"),
        ];
        let err = fingerprint_cache_dir_from(env(&under_test), true).unwrap_err();
        assert!(err.contains("DATALIB_CACHE_DIR"), "{err}");

        let named = [("TEST_TMPDIR", "/t"), ("DATALIB_CACHE_DIR", "/t/cache")];
        assert_eq!(
            fingerprint_cache_dir_from(env(&named), true).unwrap(),
            PathBuf::from("/t/cache")
        );
    }

    #[test]
    fn latchkeys_directory_is_its_variable_else_under_home() {
        let some = |s: &str| Some(OsString::from(s));
        assert_eq!(
            latchkey_dir_from(some("/lk"), some("/home/picard")),
            Some(PathBuf::from("/lk"))
        );
        assert_eq!(
            latchkey_dir_from(some(""), some("/home/picard")),
            Some(PathBuf::from("/home/picard/.latchkey"))
        );
        assert_eq!(latchkey_dir_from(None, None), None);
    }
}
