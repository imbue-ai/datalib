//! Canonical `data_root` layout — the single source of truth for the
//! well-known directory names, shared by the writer (sync / config) and the
//! reader (the http server) so they can't drift.

use std::path::{Path, PathBuf};

/// The one reserved top-level directory: everything that isn't a source
/// stanza lives under here.
pub const SYSTEM_DIR: &str = "system";

/// A folder under a source's `render_markdown/`: a document filed here is
/// in the grid and opens like any other, and free-text search skips it,
/// because each source's part of the search index ignores this folder.
pub const UNINDEXED_DIR: &str = "unindexed";

/// The top-level tree holding the grid index and the search index. Owned
/// end to end by the `unified_grid_and_search_index` applet and the steps
/// that write it; nothing in `datalib-http` or `datalib-pipeline` reads what is
/// under here.
pub const UNIFIED_GRID_AND_SEARCH_INDEX_DIR: &str = "unified_grid_and_search_index";
/// What [`UNIFIED_GRID_AND_SEARCH_INDEX_DIR`] was called before, newest
/// first. A launch moves the one it finds to the current name.
pub const RETIRED_INDEX_DIRS: [&str; 2] = ["unified_document_index", "unified_index"];
/// The `unified_grid_and_search_index` step's tree (the grid index's
/// file), relative to [`UNIFIED_GRID_AND_SEARCH_INDEX_DIR`]. Named after the
/// step's function, like every tree a step writes, and so the group's name
/// twice.
pub const INDEX_STEP_DIR: &str = "unified_grid_and_search_index";
/// What [`INDEX_STEP_DIR`] was called while the step's function was
/// `grid_index`. A launch moves it to the current name.
pub const RETIRED_INDEX_STEP_DIR: &str = "grid_index";
/// The top-level tree holding the time-series index, beside the
/// document indexes. Owned by the `time_series_index` step that writes
/// it and the time-series applet that reads it.
pub const UNIFIED_TIME_SERIES_INDEX_DIR: &str = "unified_time_series_index";
/// The `time_series_index` step's tree, relative to
/// [`UNIFIED_TIME_SERIES_INDEX_DIR`]. Named after the step's function.
pub const TIME_SERIES_INDEX_DIR: &str = "time_series_index";
/// A time-series store's file, in a source's `render_time_series` tree
/// and in [`TIME_SERIES_INDEX_DIR`] alike.
pub const TIME_SERIES_DB: &str = "time_series.doltlite_db";
/// The top-level tree of the apps whose state a person curates, one
/// directory per app (`datalib_contacts/`). Nothing can rebuild it, and no
/// reset or removal of a source touches it.
pub const CURATED_DIR: &str = "datalib_curated";
/// The grid index inside [`INDEX_STEP_DIR`]: plain SQLite, in WAL mode.
pub const GRID_DB: &str = "db.sqlite";
/// The inference cache's directory, relative to
/// [`UNIFIED_GRID_AND_SEARCH_INDEX_DIR`]: every source's `embed` writes it,
/// and `unified_grid_and_search_index` deletes the vectors no chunk names.
/// The search index's tables are in the grid index's file.
pub const SEARCH_INDEX_DIR: &str = "search_index";

/// A download step's raw store, inside its tree: entity tables,
/// per-provider CAS edge tables and the shared sync bookkeeping.
pub const ENTITIES_DB: &str = "entities.doltlite_db";
/// The content-addressed blob store beside [`ENTITIES_DB`]: one
/// `cas_objects` table keyed by blake3 hash, in a plain SQLite file.
pub const BLOBS_DB: &str = "blobs.sqlite";

/// The disk timeseries — bytes under each tree of the root, and the free
/// space on its disk — relative to `system/`. Plain SQLite: nothing ever
/// committed it, so doltlite's history bought it nothing, and a stock
/// `sqlite3` reads it.
pub const DISK_STATS_DB: &str = "disk_stats.sqlite";
pub const REMOTE_MEDIA_DB: &str = "remote_media.doltlite_db";
/// What the server's retired remote-media proxy kept: one file per URL it
/// fetched, named by its sha256. Nothing writes it; a download reads it.
pub const REMOTE_MEDIA_DIR: &str = "remote_media";
/// The map tiles the places map drew, as OpenStreetMap served them, with
/// what upstream said about each: plain SQLite, written only by the
/// server (`http/src/map_tiles/`).
pub const OPEN_STREET_MAP_CACHE_DB: &str = "open_street_map_cache.sqlite";
/// Where a build before [`OPEN_STREET_MAP_CACHE_DB`] kept the tiles, one
/// `<z>/<x>/<y>.png` each. The server moves them into the store at boot.
pub const MAP_TILES_DIR: &str = "map_tiles";
/// Whether the places map may fetch those tiles at all: `{"on": bool}`,
/// beside the tiles so that deleting them keeps it.
pub const MAP_TILES_SETTING: &str = "map_tiles.json";
/// The run store's own directory, relative to `system/`: the store and
/// the WAL SQLite keeps beside it are then one tree to whatever
/// measures disk, and one watch to whatever watches it.
pub const RUNS_DIR: &str = "runs";
/// The run store — every run's step states, log lines and metrics, and
/// the app's own log — relative to [`RUNS_DIR`]. Plain SQLite.
pub const RUNS_DB: &str = "runs.sqlite";
/// [`RUNS_DIR`] relative to the data root, for whatever keys trees by
/// that string — the usage walker, the Manage rows.
pub const RUNS_DIR_REL: &str = "system/runs";
/// The supervisor's store, relative to `system/`: open requests, the
/// steps turned off, and what the loop decided about them. Plain SQLite,
/// and the UI and the CLI steer one root at once by writing rows into
/// its `requests`, `turned_off` and `jobs` tables (`dag/README.md`
/// §"The record").
pub const SUPERVISOR_DB: &str = "supervisor.sqlite";
/// The server's exclusive claim on this root, relative to `system/`.
/// Held with `flock(2)` for the life of the process; its contents are
/// advisory, naming the holder so a refused server can say where the
/// running one is.
pub const LOCK_FILE: &str = "lock";
/// This library's id, relative to `system/`: one uuid on one line,
/// minted the first time a server opens the library and never changed.
/// A copied `datalib:` link carries it (`datalib/backend/uri/README.md`),
/// and the desktop app reads it to find which library a link is for.
pub const LIBRARY_ID_FILE: &str = "library-id";
/// The packages this root's config lists, unpacked, relative to the
/// data root: one directory per package, named by its pinned manifest
/// hash (`docs/dev/packages.md`).
pub const PACKAGES_DIR_REL: &str = "system/packages";

/// The library's own programs, relative to the data root. A step's or an
/// applet's bare `command` is looked up here after `binary_dir` and
/// before `PATH`, so a program a library runs travels with it.
pub const BIN_DIR_REL: &str = "system/bin";

/// Where a package pinned at `manifest_sha256` is unpacked, relative to
/// the data root. A step's `command` resolves its program in here; the
/// hash is in the path, so an update changes the step's argv and with
/// it the step's fingerprint.
pub fn package_dir_rel(manifest_sha256: &str) -> String {
    let short = manifest_sha256.get(..16).unwrap_or(manifest_sha256);
    format!("{PACKAGES_DIR_REL}/{short}")
}

// The top-level directories no step may write live with the code that
// enforces them: `datalib_config::RESERVED_DIRS`, checked on the
// path every entry point already takes. `datalib-pipeline` deliberately
// doesn't depend on this crate, so the policy lives where it is applied
// and the path constants stay here.

pub fn system_dir(data_root: &Path) -> PathBuf {
    data_root.join(SYSTEM_DIR)
}

pub fn curated_dir(data_root: &Path) -> PathBuf {
    data_root.join(CURATED_DIR)
}

pub fn unified_grid_and_search_index_dir(data_root: &Path) -> PathBuf {
    data_root.join(UNIFIED_GRID_AND_SEARCH_INDEX_DIR)
}

pub fn index_step_dir(data_root: &Path) -> PathBuf {
    unified_grid_and_search_index_dir(data_root).join(INDEX_STEP_DIR)
}

/// `data_root/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`: the
/// datalib_nodes/documents/edges index. Resolved from `data_root` alone by
/// both the step that writes it and the applet that reads it, so this
/// helper is the contract between them.
pub fn grid_index_db(data_root: &Path) -> PathBuf {
    index_step_dir(data_root).join(GRID_DB)
}

pub fn unified_time_series_index_dir(data_root: &Path) -> PathBuf {
    data_root.join(UNIFIED_TIME_SERIES_INDEX_DIR)
}

/// `data_root/unified_time_series_index/time_series_index/time_series.doltlite_db`:
/// every source's time series. Resolved from `data_root` alone by the
/// step that writes it and the applet that reads it.
pub fn time_series_index_db(data_root: &Path) -> PathBuf {
    unified_time_series_index_dir(data_root)
        .join(TIME_SERIES_INDEX_DIR)
        .join(TIME_SERIES_DB)
}

/// The inference cache: each chunk's vector, in a file of its own so it
/// outlives the search index and the grid index it shares a file with.
/// The vectors themselves are in the vectors file beside it
/// (`datalib_search_index::vector_file`).
pub fn inference_cache_db(data_root: &Path) -> PathBuf {
    unified_grid_and_search_index_dir(data_root)
        .join(SEARCH_INDEX_DIR)
        .join("inference_cache.sqlite")
}

pub fn disk_stats_db(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(DISK_STATS_DB)
}

pub fn remote_media_db(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(REMOTE_MEDIA_DB)
}

pub fn remote_media_dir(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(REMOTE_MEDIA_DIR)
}

pub fn open_street_map_cache_db(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(OPEN_STREET_MAP_CACHE_DB)
}

pub fn map_tiles_dir(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(MAP_TILES_DIR)
}

pub fn map_tiles_setting(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(MAP_TILES_SETTING)
}

pub fn library_id_file(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(LIBRARY_ID_FILE)
}

pub fn lock_file(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(LOCK_FILE)
}

pub fn supervisor_db(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(SUPERVISOR_DB)
}

pub fn runs_dir(data_root: &Path) -> PathBuf {
    system_dir(data_root).join(RUNS_DIR)
}

pub fn runs_db(data_root: &Path) -> PathBuf {
    runs_dir(data_root).join(RUNS_DB)
}

#[cfg(test)]
mod runs_layout_tests {
    use super::*;

    /// The one spelled-out relative path agrees with the parts it is
    /// assembled from everywhere else.
    #[test]
    fn the_relative_runs_dir_is_the_joined_parts() {
        assert_eq!(runs_dir(Path::new("")), Path::new(RUNS_DIR_REL));
    }
}

/// Create `data_root` readable by its owner only, if it does not exist.
/// Missing parents are created with the process's default mode: they
/// are not ours to restrict, and only the root holds the mirror. The mode is not re-applied to a root that already exists.
pub fn create_data_root(data_root: &Path) -> std::io::Result<()> {
    if data_root.is_dir() {
        return Ok(());
    }
    if let Some(parent) = data_root.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(data_root)
}

/// Take group and other access off an existing `data_root`, which holds
/// a person's whole mirror. Roots made before new ones were created
/// owner-only, or made by something that did not ask, open this way.
pub fn restrict_data_root(data_root: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(data_root)?.permissions().mode();
        if mode & 0o077 != 0 {
            std::fs::set_permissions(data_root, std::fs::Permissions::from_mode(mode & 0o700))?;
        }
    }
    #[cfg(not(unix))]
    let _ = data_root;
    Ok(())
}

/// Body of the `CACHEDIR.TAG` file in a cache outside every library (the
/// bundled runtime's). The first line is the spec's magic, which `restic`,
/// `borg` and `tar --exclude-caches` recognize; see
/// <https://bford.info/cachedir/>. Nothing inside a library is tagged: a
/// library put back without a tree that the loop's store
/// (`system/supervisor.sqlite`) says is up to date stays without it
/// (`docs/user/backing_up.md`).
pub const CACHEDIR_TAG_BODY: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
    # This directory is a cache: datalib fetches what it holds again when\n\
    # it is missing. Safe for backups to skip.\n\
    # See https://bford.info/cachedir/\n";

pub const CACHEDIR_TAG: &str = "CACHEDIR.TAG";

/// Drop a `CACHEDIR.TAG` into `dir` (if `dir` exists and the tag is absent),
/// so `--exclude-caches` backups skip it. Best-effort: the tag is a backup
/// hint, never load-bearing.
pub fn mark_cache(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    let tag = dir.join(CACHEDIR_TAG);
    if !tag.exists() {
        let _ = std::fs::write(&tag, CACHEDIR_TAG_BODY);
    }
}

/// Remove the `CACHEDIR.TAG` an earlier build put in `dir`, a tree inside
/// a library.
pub fn unmark_cache(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(dir.join(CACHEDIR_TAG)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cachedir_tag_body_has_spec_signature() {
        // The first line must be the exact magic or `--exclude-caches` tools
        // won't recognize it.
        assert!(CACHEDIR_TAG_BODY.starts_with("Signature: 8a477f597d28d172789f06886806bc55\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_new_data_root_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("lib").join("root");
        create_data_root(&root).unwrap();
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // Idempotent, and an existing root is left alone.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_data_root(&root).unwrap();
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_root_others_can_read_is_made_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let td = tempfile::tempdir().unwrap();
        let root = td.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        restrict_data_root(&root).unwrap();
        assert_eq!(mode(&root), 0o700);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).unwrap();
        restrict_data_root(&root).unwrap();
        assert_eq!(
            mode(&root),
            0o500,
            "the owner's own bits are left as they are"
        );
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn mark_cache_writes_tag_once_and_skips_missing() {
        let td = tempfile::tempdir().unwrap();
        let derived = td.path().join("render_markdown");

        // Missing dir: no-op, no panic, nothing created.
        mark_cache(&derived);
        assert!(!derived.exists());

        std::fs::create_dir_all(&derived).unwrap();
        mark_cache(&derived);
        let tag = derived.join("CACHEDIR.TAG");
        assert!(tag.is_file());
        assert!(std::fs::read_to_string(&tag)
            .unwrap()
            .starts_with("Signature: 8a477f597d28d172789f06886806bc55"));

        // Idempotent: a second call doesn't clobber a user-edited tag.
        std::fs::write(&tag, "custom").unwrap();
        mark_cache(&derived);
        assert_eq!(std::fs::read_to_string(&tag).unwrap(), "custom");
    }
}
