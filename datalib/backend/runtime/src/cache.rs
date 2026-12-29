//! The folders outside a library that Datalib's programs write, shared by
//! every data root on this host: where pinned fetches are kept (Node
//! runtimes, model files), the fingerprint cache's folder, latchkey's, and
//! the map tiles'. A step's sandbox lets it write all but the last
//! (`datalib_step_sandbox`), which only the server writes.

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

/// Names the map tiles' folder, for a container and for tests.
pub const MAP_TILES_DIR_ENV: &str = "DATALIB_MAP_TILES_DIR";

/// Where OpenStreetMap's tiles are kept: `$DATALIB_MAP_TILES_DIR`, else
/// `imbue/openstreetmap-tiles` in the user's cache folder. That name is no
/// one app's, since any map app of ours reads and writes the same tiles. A
/// mac's folder does not follow `XDG_CACHE_HOME`, which an app opened from
/// Finder never sees and one started in a shell may. `Err` says why there
/// is none.
pub fn map_tiles_dir() -> Result<PathBuf, String> {
    map_tiles_dir_from(|key| std::env::var_os(key), cfg!(target_os = "macos"))
}

fn map_tiles_dir_from(
    var: impl Fn(&str) -> Option<OsString>,
    macos: bool,
) -> Result<PathBuf, String> {
    let var = |key: &str| var(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = var(MAP_TILES_DIR_ENV) {
        return Ok(dir);
    }
    if var("TEST_TMPDIR").is_some() {
        return Err(format!(
            "{MAP_TILES_DIR_ENV} is not set under a bazel test (TEST_TMPDIR is): point it \
             at a directory under $TEST_TMPDIR rather than writing into this host's map tiles"
        ));
    }
    let home = || var(HOME).ok_or_else(|| format!("neither {MAP_TILES_DIR_ENV} nor {HOME} is set"));
    let base = if macos {
        home()?.join("Library").join("Caches")
    } else {
        match var("XDG_CACHE_HOME") {
            Some(xdg) => xdg,
            None => home()?.join(".cache"),
        }
    };
    Ok(base.join("imbue").join("openstreetmap-tiles"))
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

    /// Another app finds the same folder by the same rule, so what the rule
    /// gives is pinned here.
    #[test]
    fn the_map_tiles_are_in_a_folder_no_one_app_owns() {
        let dir = |pairs: &[(&str, &str)], macos| map_tiles_dir_from(env(pairs), macos);
        let shell = [(HOME, "/h"), ("XDG_CACHE_HOME", "/x")];
        for finder_or_shell in [&shell[..1], &shell[..]] {
            assert_eq!(
                dir(finder_or_shell, true).unwrap(),
                PathBuf::from("/h/Library/Caches/imbue/openstreetmap-tiles")
            );
        }
        assert_eq!(
            dir(&shell[..1], false).unwrap(),
            PathBuf::from("/h/.cache/imbue/openstreetmap-tiles")
        );
        assert_eq!(
            dir(&shell, false).unwrap(),
            PathBuf::from("/x/imbue/openstreetmap-tiles")
        );
        let own = [(HOME, "/h"), (MAP_TILES_DIR_ENV, "/lib/system/tiles")];
        assert_eq!(dir(&own, true).unwrap(), PathBuf::from("/lib/system/tiles"));
        let test = [(HOME, "/h"), ("TEST_TMPDIR", "/t")];
        assert!(dir(&test, true).unwrap_err().contains(MAP_TILES_DIR_ENV));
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
