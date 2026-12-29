//! What a step or an applet may write, on a mac and on Windows: its
//! library, its temp folder, Datalib's own folders outside the library and
//! Metal's cache of compiled shaders, but not the files that say what the
//! library runs or who may reach its server.
//!
//! Not each step's own folder alone: reading a store writes beside it
//! (doltlite's `.<name>-lock`, SQLite's `-shm` and `-wal`), so a render
//! writes in its ingest's folder and the index step in every render's.
//! Measured on the TNG library's sync on macOS 26.7.

use std::path::{Path, PathBuf};

use datalib_config::Network;
use datalib_runtime::layout;

use crate::Writes;

/// Who is held. An applet reads the gateway's secret; a step may not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Step,
    Applet,
}

impl Writes {
    /// What a process of `data_root`'s library may write and read.
    /// `extra` is what its parent names for it to write: a step's own
    /// folder, an applet's socket folder.
    pub fn for_library(
        data_root: &Path,
        held: Held,
        network: Network,
        extra: &[PathBuf],
    ) -> Writes {
        let system = layout::system_dir(data_root);
        let config = datalib_config::root_config_path(data_root);
        let mut allowed = vec![data_root.to_path_buf()];
        // Windows gives a held process a temp folder of its own.
        #[cfg(not(windows))]
        allowed.push(std::env::temp_dir());
        allowed.extend(datalib_runtime::cache::cache_dir());
        allowed.extend(datalib_runtime::cache::fingerprint_cache_dir().ok());
        #[cfg(target_os = "macos")]
        allowed.extend(crate::macos::metal_cache_dir());
        // Its sign-ins, which latchkey refreshes as it sends a request.
        if network == Network::Any {
            allowed.extend(datalib_runtime::cache::latchkey_dir());
        }
        // Windows lets a held process make nothing directly in the library's
        // own folder (`plan.rs`), so what it would make there is made first.
        #[cfg(windows)]
        allowed.push(match held {
            Held::Step => layout::unified_grid_and_search_index_dir(data_root),
            Held::Applet => layout::curated_dir(data_root),
        });
        allowed.extend(extra.iter().cloned());
        let token = system.join("api-token");
        let secret = system.join("applet-secret");
        let supervisor = system.join(layout::SUPERVISOR_DB);
        let mut refused = vec![
            config.clone(),
            sibling(&config, ".bak"),
            sibling(&config, ".orig"),
            data_root.join(layout::BIN_DIR_REL),
            data_root.join(layout::PACKAGES_DIR_REL),
            layout::library_id_file(data_root),
            token.clone(),
            secret.clone(),
        ];
        refused.extend(["", "-wal", "-shm", "-journal"].map(|s| sibling(&supervisor, s)));
        let mut unreadable = vec![token];
        if held == Held::Step {
            unreadable.push(secret);
        }
        Writes {
            who: format!("{held:?} of {}", crate::real_path(data_root).display()),
            ..Writes::real(&allowed, &refused, &unreadable)
        }
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library's own folder is written whole, but not what says what it
    /// runs (its config, its programs, its packages), what the server
    /// alone writes, or how anything reaches the server; and only an
    /// applet reads the gateway's secret.
    #[test]
    fn a_library_is_written_but_not_what_runs_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        let real = |rel: &str| crate::real_path(&root.join(rel));
        let step = Writes::for_library(&root, Held::Step, Network::None, &[]);
        assert!(step.allowed.contains(&crate::real_path(&root)), "{step:#?}");
        #[cfg(not(windows))]
        assert!(step
            .allowed
            .contains(&crate::real_path(&std::env::temp_dir())));
        for rel in [
            "config.toml",
            "config.toml.bak",
            "system/bin",
            "system/packages",
            "system/supervisor.sqlite",
            "system/supervisor.sqlite-wal",
            "system/api-token",
            "system/library-id",
        ] {
            assert!(step.refused.contains(&real(rel)), "{rel}: {step:#?}");
        }
        assert_eq!(
            step.unreadable,
            [real("system/api-token"), real("system/applet-secret")]
        );
        let applet = Writes::for_library(&root, Held::Applet, Network::None, &[]);
        assert_eq!(applet.unreadable, [real("system/api-token")]);
        assert_ne!(applet.who, step.who);
    }

    /// Metal's cache is written, and nothing else in the folder of caches
    /// it shares with every other program.
    #[cfg(target_os = "macos")]
    #[test]
    fn metals_cache_is_the_only_one_of_the_users_caches_written() {
        let dir = tempfile::tempdir().unwrap();
        let metal = crate::real_path(&crate::macos::metal_cache_dir().unwrap());
        let caches = metal.parent().unwrap();
        assert!(caches.is_dir(), "{caches:?}");
        for held in [Held::Step, Held::Applet] {
            let w = Writes::for_library(dir.path(), held, Network::None, &[]);
            let within: Vec<_> = w.allowed.iter().filter(|p| p.starts_with(caches)).collect();
            assert_eq!(within, [&metal], "{w:#?}");
            assert!(!w.allowed.iter().any(|p| caches.starts_with(p)), "{w:#?}");
        }
    }

    /// The folder a parent made for its child, and latchkey's for one with
    /// the network, are written too.
    #[test]
    fn a_process_also_writes_what_its_parent_made_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("sock");
        let w = Writes::for_library(
            dir.path(),
            Held::Applet,
            Network::None,
            std::slice::from_ref(&socket),
        );
        assert!(w.allowed.contains(&crate::real_path(&socket)), "{w:#?}");
        if let Some(latchkey) = datalib_runtime::cache::latchkey_dir() {
            let latchkey = crate::real_path(&latchkey);
            assert!(!w.allowed.contains(&latchkey), "{w:#?}");
            let any = Writes::for_library(dir.path(), Held::Applet, Network::Any, &[]);
            assert!(any.allowed.contains(&latchkey), "{any:#?}");
        }
    }
}
