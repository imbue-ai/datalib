//! The protected folder a library can live in on macOS: Datalib's app
//! group container, which another app (Terminal, an AI agent's shell,
//! Finder) can open only after the person says yes. What it is and what
//! is still unknown about it: README.md, "A protected library".
//!
//! Only this folder guards a library's sign-ins. Any program can get the
//! keychain key by running the app's Node, so a change that lets the store
//! be read from outside gives away the sign-ins.
//!
//! Nothing here may reference `tauri`: `//datalib/tauri:protected_test`
//! compiles this file on its own.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The app group `Datalib.entitlements` names. macOS lets an app into a
/// group container without asking only when the group's name starts
/// with the Team ID that signed the app: Imbue's.
pub const GROUP_ID: &str = "LDDYAR29MP.com.imbue.datalib";

/// Where macOS keeps the group container for an app that is not
/// sandboxed. Only the app's own call to macOS creates it
/// (`NSFileManager::containerURLForSecurityApplicationGroupIdentifier`).
pub fn container(home: &Path) -> PathBuf {
    home.join("Library").join("Group Containers").join(GROUP_ID)
}

pub fn libraries_dir(container: &Path) -> PathBuf {
    container.join("Libraries")
}

/// macOS keeps other apps out of a group container from version 15 on.
/// Before that the folder is an ordinary one, open to every program running
/// as the person, so it must not be offered as protected.
pub fn macos_guards_the_container(major_version: isize) -> bool {
    major_version >= 15
}

/// `root` is inside the container, judged by where both paths lead once
/// every `..` and link is followed. A root that cannot be followed counts
/// as inside; nothing is inside a container that is not there.
pub fn is_protected(root: &Path, container: &Path) -> bool {
    let container = match container.canonicalize() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    root.canonicalize()
        .map_or(true, |root| root.starts_with(container))
}

/// The folder a protected library named `input` goes in. Only a plain
/// name: a protected library cannot go in a folder the person picks.
/// `None` for an empty field or anything else.
pub fn resolve_name(input: &str, libraries_dir: &Path) -> Option<PathBuf> {
    let name = input.trim();
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('~')
        && !name.contains('/');
    plain.then(|| libraries_dir.join(name))
}

/// The folder a protected library's temp files go in. The server clears it
/// when it starts, since macOS only clears its own temp dir.
pub fn temp_dir(root: &Path) -> PathBuf {
    root.join("system").join("tmp")
}

/// Make the temp folder and write a file in it. A library on an attached
/// volume can stat fine and still refuse every open, so only a write
/// shows that the server will be let in.
pub fn reach(root: &Path) -> std::io::Result<()> {
    let dir = temp_dir(root);
    std::fs::create_dir_all(&dir)?;
    let probe = dir.join(".datalib-reach");
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

/// macOS refuses a path it guards with `EPERM`. A file's own permissions
/// refuse with `EACCES`.
pub fn refused_by_macos(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(1)
}

/// Where the web view keeps its disk cache. The server tells it to store
/// nothing from a protected library, but an earlier build's responses can
/// still be here, outside the folder. Only a cache: nothing is lost.
pub fn web_cache(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Caches")
        .join("com.imbue.datalib")
        .join("WebKit")
        .join("NetworkCache")
}

/// The variables a protected library's server starts with, which every
/// program it runs inherits. `root` is the real path of the folder its
/// server runs against, and `library` the library's own folder, which is
/// `root` unless the library is also encrypted. The keychain item is named
/// for `library`, since every encrypted library's `root` has one name. latchkey
/// makes the store in the library and its key in the keychain the first
/// time it needs them, so a library starts signed in to nothing and has
/// nothing to do with `~/.latchkey`. A temp file holds what the library
/// holds: a web response, a decrypted database, a browser's sign-in state.
pub fn server_env(root: &Path, library: &Path) -> Vec<(&'static str, OsString)> {
    vec![
        (
            "LATCHKEY_DIRECTORY",
            root.join("system").join("latchkey").into_os_string(),
        ),
        ("LATCHKEY_KEYRING_SERVICE_NAME", keychain_item(library)),
        // `datalib_env::DATALIB_PROTECTED_LIBRARY`: this crate links nothing
        // of the backend's.
        ("DATALIB_PROTECTED_LIBRARY", "1".into()),
        ("TMPDIR", temp_dir(root).into_os_string()),
    ]
}

fn keychain_item(library: &Path) -> OsString {
    let mut name = OsString::from("Datalib Latchkey - ");
    name.push(library.file_name().unwrap_or_default());
    name
}

/// The `PATH` the server gets once there is a protected folder: the
/// system's folders, which only an administrator can write. Not the login
/// shell's, which would run the person's dotfiles as a child of the app,
/// and whose Homebrew and nvm folders any program can write.
pub const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Whether the server gets `name` from the app's own environment once
/// there is a protected folder. The app's children can read that folder,
/// and any program can launch the app with an environment of its choosing
/// (`open --env`, `launchctl setenv`), so only variables that say how to
/// write text and where the clock is pass. Left out on purpose: `DATALIB_*`
/// and `LATCHKEY_*`, which choose programs and switch the network hold off;
/// the CA and proxy variables, which would let a program read the traffic;
/// `MODAL_*`, which names the server embeddings go to; `NODE_OPTIONS` and
/// `DYLD_*`, which load code; and a source's own secret variables, which a
/// protected library's steps no longer see.
pub fn server_inherits(name: &str) -> bool {
    const NAMED: &[&str] = &[
        "USER",
        "LOGNAME",
        "TMPDIR",
        "TZ",
        "LANG",
        "LANGUAGE",
        "__CF_USER_TEXT_ENCODING",
        "RUST_LOG",
        "RUST_BACKTRACE",
        "RUST_LIB_BACKTRACE",
    ];
    NAMED.contains(&name) || name.starts_with("LC_")
}

pub const SECURITY_TOOL: &str = "/usr/bin/security";

/// What `SECURITY_TOOL` is run with to remove a deleted library's item.
/// `encryption-key` is the account latchkey files every item under.
pub fn delete_keychain_item_args(library: &Path) -> Vec<OsString> {
    vec![
        "delete-generic-password".into(),
        "-s".into(),
        keychain_item(library),
        "-a".into(),
        "encryption-key".into(),
    ]
}

/// `SECURITY_TOOL` exits 44 when there is no such item: a library that
/// never signed in to anything has none.
pub fn keychain_item_is_gone(exit_code: Option<i32>) -> bool {
    matches!(exit_code, Some(0 | 44))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaching_a_library_leaves_its_temp_folder_empty() {
        let root = tempfile::tempdir().unwrap();
        reach(root.path()).unwrap();
        let left: Vec<_> = std::fs::read_dir(temp_dir(root.path())).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// A folder whose own permissions refuse is not the dialog's doing, and
    /// must keep its own error rather than advice to relaunch.
    #[test]
    fn only_eperm_is_macos_refusing() {
        assert!(refused_by_macos(&std::io::Error::from_raw_os_error(1)));
        assert!(!refused_by_macos(&std::io::Error::from_raw_os_error(13)));
        assert!(!refused_by_macos(&std::io::Error::other("no code")));
    }

    /// A program that launches the app chooses its environment, so none of
    /// the variables that pick a program, load code or route traffic may
    /// reach the server once there is a protected folder.
    #[test]
    fn the_server_inherits_only_how_to_write_text_and_the_clock() {
        for kept in [
            "LANG", "LC_ALL", "LC_CTYPE", "TZ", "TMPDIR", "USER", "RUST_LOG",
        ] {
            assert!(server_inherits(kept), "{kept}");
        }
        for refused in [
            "PATH",
            "HOME",
            "SHELL",
            "DATALIB_HTTP_BIN",
            "DATALIB_BINARY_DIR",
            "DATALIB_STEP_SANDBOX",
            "DATALIB_CHILD_ENV",
            "LATCHKEY_DIRECTORY",
            "NODE_OPTIONS",
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "HTTPS_PROXY",
            "https_proxy",
            "MODAL_SERVER_URL",
            "DYLD_INSERT_LIBRARIES",
            "PLAYWRIGHT_BROWSERS_PATH",
            "WHATSAPP_BACKUP_DECRYPTION_KEY",
            "lang",
        ] {
            assert!(!server_inherits(refused), "{refused}");
        }
    }

    /// 10 is what macOS reports to a program built against a very old SDK,
    /// whatever it really is; that reads as unguarded, the safe way round.
    #[test]
    fn only_macos_15_and_later_guard_the_container() {
        for unguarded in [10, 13, 14] {
            assert!(!macos_guards_the_container(unguarded), "{unguarded}");
        }
        for guarded in [15, 26, 27] {
            assert!(macos_guards_the_container(guarded), "{guarded}");
        }
    }

    #[test]
    fn the_container_is_named_for_the_team_prefixed_group() {
        assert_eq!(
            container(Path::new("/Users/x")),
            PathBuf::from("/Users/x/Library/Group Containers/LDDYAR29MP.com.imbue.datalib")
        );
    }

    /// The latchkey store goes in the container for a library in it,
    /// and only for one, judged by where the path really leads: a `..`
    /// or a link can make a path's text say either.
    #[cfg(unix)]
    #[test]
    fn only_a_root_inside_the_container_is_protected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let c = container(home);
        let mail = libraries_dir(&c).join("Mail");
        let outside = home.join("Datalib/Mail");
        std::fs::create_dir_all(&mail).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(
            home.join("Library/Group Containers/LDDYAR29MP.com.imbue.datalib-other/Mail"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&mail, home.join("Datalib/into")).unwrap();
        std::os::unix::fs::symlink(&outside, libraries_dir(&c).join("out")).unwrap();

        assert!(is_protected(&mail, &c));
        assert!(is_protected(&c.join("Libraries/../Libraries/Mail"), &c));
        assert!(
            is_protected(&home.join("Datalib/into"), &c),
            "a link from outside into the container"
        );
        assert!(!is_protected(&outside, &c));
        assert!(!is_protected(
            &c.join("Libraries/../../../../Datalib/Mail"),
            &c
        ));
        assert!(
            !is_protected(&libraries_dir(&c).join("out"), &c),
            "a link in the container to a library outside it"
        );
        assert!(!is_protected(
            &home.join("Library/Group Containers/LDDYAR29MP.com.imbue.datalib-other/Mail"),
            &c
        ));
        assert!(
            is_protected(&libraries_dir(&c).join("Missing"), &c),
            "a path that cannot be followed counts as protected"
        );
        assert!(
            !is_protected(&mail, &container(&home.join("nobody"))),
            "nothing is in a container that is not there"
        );
    }

    /// The folder has to match the bundle identifier, or clearing it clears
    /// nothing and the old responses stay.
    #[test]
    fn the_web_cache_is_under_the_apps_identifier() {
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains(r#""identifier": "com.imbue.datalib""#));
        assert_eq!(
            web_cache(Path::new("/Users/x")),
            PathBuf::from("/Users/x/Library/Caches/com.imbue.datalib/WebKit/NetworkCache")
        );
    }

    #[test]
    fn a_protected_library_takes_a_plain_name_only() {
        let dir = Path::new("/c/Libraries");
        assert_eq!(resolve_name(" Mail ", dir), Some(dir.join("Mail")));
        assert_eq!(
            resolve_name("Photo archive", dir),
            Some(dir.join("Photo archive"))
        );
        for not_a_name in ["", "  ", ".", "..", "~", "~/Work", "/Volumes/A", "a/b"] {
            assert_eq!(resolve_name(not_a_name, dir), None, "{not_a_name:?}");
        }
    }

    /// Each library gets its own store and its own keychain item, so
    /// signing in to one reaches no other, and neither names `~/.latchkey`
    /// or latchkey's shared `latchkey` item.
    #[test]
    fn a_protected_library_has_its_own_store_and_keychain_item() {
        let library = Path::new("/c/Libraries/Photo archive");
        let env = server_env(library, library);
        assert_eq!(
            env,
            [
                (
                    "LATCHKEY_DIRECTORY",
                    OsString::from("/c/Libraries/Photo archive/system/latchkey")
                ),
                (
                    "LATCHKEY_KEYRING_SERVICE_NAME",
                    OsString::from("Datalib Latchkey - Photo archive")
                ),
                ("DATALIB_PROTECTED_LIBRARY", OsString::from("1")),
                (
                    "TMPDIR",
                    OsString::from("/c/Libraries/Photo archive/system/tmp")
                ),
            ]
        );
        let mail = Path::new("/c/Libraries/Mail");
        assert_ne!(env, server_env(mail, mail));
    }

    /// An encrypted library's server runs against the volume attached at
    /// `<library>/data`. Its sign-ins and temp files go on the volume, and
    /// its keychain item is still named for the library: named for `data`,
    /// every such library would share one item.
    #[test]
    fn a_protected_encrypted_library_keeps_its_store_on_the_volume() {
        let library = Path::new("/c/Libraries/Photo archive");
        let env = server_env(&library.join("data"), library);
        assert_eq!(
            env,
            [
                (
                    "LATCHKEY_DIRECTORY",
                    OsString::from("/c/Libraries/Photo archive/data/system/latchkey")
                ),
                (
                    "LATCHKEY_KEYRING_SERVICE_NAME",
                    OsString::from("Datalib Latchkey - Photo archive")
                ),
                ("DATALIB_PROTECTED_LIBRARY", OsString::from("1")),
                (
                    "TMPDIR",
                    OsString::from("/c/Libraries/Photo archive/data/system/tmp")
                ),
            ]
        );
        let item = &delete_keychain_item_args(library)[2];
        assert_eq!(*item, env[1].1);
    }

    /// Deleting a library removes the item it was given and no other, so
    /// its sign-ins cannot be opened from any copy of its files.
    #[test]
    fn a_deleted_library_removes_the_item_its_server_was_given() {
        let root = Path::new("/c/Libraries/Photo archive");
        let given = server_env(root, root)
            .into_iter()
            .find(|(name, _)| *name == "LATCHKEY_KEYRING_SERVICE_NAME")
            .unwrap()
            .1;
        let args = delete_keychain_item_args(root);
        assert_eq!(
            args[..3],
            ["delete-generic-password".into(), "-s".into(), given]
        );
        assert_eq!(args[3..], ["-a".into(), OsString::from("encryption-key")]);
    }

    /// A library that never signed in has no item to remove, which is not
    /// a failure; anything else leaves the key behind, which is.
    #[test]
    fn only_a_removed_or_absent_item_counts_as_gone() {
        assert!(keychain_item_is_gone(Some(0)));
        assert!(keychain_item_is_gone(Some(44)));
        assert!(!keychain_item_is_gone(Some(1)));
        assert!(!keychain_item_is_gone(None));
    }
}
