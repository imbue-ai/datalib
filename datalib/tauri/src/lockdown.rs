//! Lockdown, on macOS: two switches that hold a whole library to this
//! machine. One refuses every connection that does not stay on it; the
//! other refuses every write outside the library's folder but to Metal's
//! cache of compiled shaders and the map tiles. The shell starts
//! `datalib-http` inside a `sandbox-exec` profile that every process it
//! starts inherits, so the server, the runner, each step and each applet
//! are held alike. README.md, "Lockdown", says what each switch costs.
//!
//! Nothing here may reference `tauri`: `//datalib/tauri:lockdown_test`
//! compiles this file on its own.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Locks {
    pub network: bool,
    pub writes: bool,
}

impl Locks {
    pub fn any(self) -> bool {
        self.network || self.writes
    }

    /// Going from `self` to `next` opens a lock, which the person confirms.
    pub fn opens_from(self, next: Locks) -> bool {
        (self.network && !next.network) || (self.writes && !next.writes)
    }
}

pub fn file(config_dir: &Path) -> PathBuf {
    config_dir.join("lockdown.json")
}

/// Both off when the file is not there. A file that is there and does not
/// read is an error: the shell then opens the library with both on.
pub fn load(file: &Path) -> Result<Locks, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Locks::default()),
        Err(e) => return Err(format!("read {}: {e}", file.display())),
    };
    parse(&text).ok_or_else(|| {
        format!(
            "{} holds {text:?}, not {{\"network\": true|false, \"writes\": true|false}}",
            file.display()
        )
    })
}

fn parse(text: &str) -> Option<Locks> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(Locks {
        network: value.get("network")?.as_bool()?,
        writes: value.get("writes")?.as_bool()?,
    })
}

pub fn save(file: &Path, locks: Locks) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::json!({ "network": locks.network, "writes": locks.writes });
    std::fs::write(file, format!("{text:#}\n"))
}

/// Each refusal's report carries this, which is how the shell's `log stream`
/// finds them.
pub const TAG: &str = "datalib-lockdown:";

/// The devices any program writes as it runs: the step sandbox's list
/// (`datalib/backend/step_sandbox/src/sbpl.rs`), and the terminal a
/// program may have been started from. This crate links nothing of the
/// backend's.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/tty",
    "/dev/dtracehelper",
    "/dev/stdout",
    "/dev/stderr",
];

pub struct Profile {
    pub text: String,
    /// `-D NAME=VALUE` for each path the text names, so no path is spliced
    /// into the text.
    pub params: Vec<(String, OsString)>,
}

impl Profile {
    /// `sandbox-exec`'s arguments before the program.
    pub fn args(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        for (name, value) in &self.params {
            let mut d = OsString::from(format!("{name}="));
            d.push(value);
            args.push("-D".into());
            args.push(d);
        }
        args.push("-p".into());
        args.push(self.text.clone().into());
        args
    }
}

/// What the write lock leaves writable: the library's folder, its server
/// root when that is elsewhere, Metal's shader cache, and `map_tiles`, the
/// folder of OpenStreetMap tiles every library shares, when there is one.
/// Each is as macOS names it once every link is followed, since the profile
/// compares real paths.
pub fn writable(library: &Path, root: &Path, map_tiles: Option<PathBuf>) -> Vec<PathBuf> {
    let mut writable = vec![library.to_path_buf()];
    if !root.starts_with(library) {
        writable.push(root.to_path_buf());
    }
    #[cfg(target_os = "macos")]
    writable.extend(metal_cache_dir());
    writable.extend(map_tiles);
    writable
}

/// Where Metal keeps the shaders it compiled for a program that is not in
/// an app bundle, as the step sandbox finds it
/// (`datalib/backend/step_sandbox/src/macos.rs`). Refused it, every program
/// that embeds on the GPU compiles them again at each start, which takes
/// seconds.
#[cfg(target_os = "macos")]
fn metal_cache_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // Safety: `confstr` writes at most `buf.len()` bytes, its NUL included.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if len == 0 || len > buf.len() {
        return None;
    }
    let caches = Path::new(std::ffi::OsStr::from_bytes(&buf[..len - 1]));
    // The folder of caches is there from login; Metal's own may not be yet.
    Some(caches.canonicalize().ok()?.join("com.apple.metal"))
}

/// `writable` is [`writable`]'s. The network lock leaves what stays on this machine:
/// a unix socket (an applet's, the gateway's) and localhost, which the app's
/// window reaches the server on. Name lookups are refused too, so a lookup
/// cannot carry data out.
pub fn profile(locks: Locks, writable: &[PathBuf]) -> Profile {
    let mut text = String::from("(version 1)\n(allow default)\n");
    let mut params = Vec::new();
    if locks.network {
        text.push_str(&format!(
            r#"(deny network-outbound (with message "{TAG}"))
(allow network-outbound (remote unix-socket) (remote ip "localhost:*"))
(deny network-outbound (remote unix-socket (path-literal "/private/var/run/mDNSResponder")) (with message "{TAG}"))
(deny mach-lookup (global-name "com.apple.dnssd.service") (with message "{TAG}"))
"#
        ));
    }
    if locks.writes {
        let devices: String = DEVICES
            .iter()
            .map(|d| format!(" (literal \"{d}\")"))
            .collect();
        let allowed: String = writable
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let name = format!("WRITABLE{i}");
                params.push((name.clone(), path.clone().into_os_string()));
                format!(" (subpath (param \"{name}\"))")
            })
            .collect();
        text.push_str(&format!(
            "(deny file-write* (with message \"{TAG}\"))\n\
             (allow file-write*{devices} (subpath \"/dev/fd\") (regex #\"^/dev/ttys[0-9]+$\"){allowed})\n"
        ));
    }
    Profile { text, params }
}

/// What the server is started with beside the profile. Under either lock
/// the runner holds no step itself: macOS cannot start a sandbox inside
/// one. Under the write lock the temp folder and the file fingerprint cache
/// move into the library; the machine's model and runtime cache stays
/// where it is, read but not written.
pub fn server_env(locks: Locks, root: &Path) -> Vec<(&'static str, OsString)> {
    if !locks.any() {
        return Vec::new();
    }
    // `datalib_env::DATALIB_OUTER_SANDBOX`: this crate links nothing of
    // the backend's.
    let mut env = vec![("DATALIB_OUTER_SANDBOX", OsString::from("1"))];
    if locks.writes {
        env.push(("TMPDIR", temp_dir(root).into_os_string()));
        env.push(("DATALIB_CACHE_DIR", fingerprint_dir(root).into_os_string()));
    }
    env
}

/// The folders [`server_env`] names, which the shell makes before it starts
/// the server. The temp folder is the one a protected library uses
/// (`protected::temp_dir`).
pub fn folders(locks: Locks, root: &Path) -> Vec<PathBuf> {
    if !locks.writes {
        return Vec::new();
    }
    vec![temp_dir(root), fingerprint_dir(root)]
}

fn temp_dir(root: &Path) -> PathBuf {
    root.join("system").join("tmp")
}

fn fingerprint_dir(root: &Path) -> PathBuf {
    root.join("system").join("fingerprint_cache")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub program: String,
    /// The call and its object: `file-write-create /Users/…/a.txt`,
    /// `network-outbound 93.184.215.14:443`.
    pub what: String,
}

/// The refusal in a report's `eventMessage`: `Sandbox: <name>(<pid>)
/// deny(1) <call>`, perhaps after `<n> duplicate report(s) for `, then a
/// newline and the tag. `None` for any other message.
pub fn refusal(message: &str) -> Option<Refusal> {
    let (report, tag) = message.split_once('\n')?;
    if tag.trim() != TAG {
        return None;
    }
    let report = match report.split_once(" for Sandbox: ") {
        Some((repeats, rest)) if repeats.contains("duplicate report") => rest,
        _ => report.strip_prefix("Sandbox: ")?,
    };
    let (who, call) = report.split_once(" deny(")?;
    let (_, what) = call.split_once(") ")?;
    let program = &who[..who.rfind('(')?];
    Some(Refusal {
        program: program.to_string(),
        what: what.to_string(),
    })
}

/// The refusals since the library opened: how many, and the latest few.
#[derive(Debug, Default)]
pub struct Refusals {
    pub count: u64,
    pub latest: VecDeque<Refusal>,
}

const KEPT: usize = 20;

impl Refusals {
    pub fn record(&mut self, refusal: Refusal) {
        self.count += 1;
        if self.latest.len() == KEPT {
            self.latest.pop_front();
        }
        self.latest.push_back(refusal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: Locks = Locks {
        network: true,
        writes: true,
    };

    #[test]
    fn a_missing_file_is_both_off_and_a_bad_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let f = file(dir.path());
        assert_eq!(load(&f), Ok(Locks::default()));
        std::fs::write(&f, "{\"network\": \"yes\"}").unwrap();
        assert!(load(&f).unwrap_err().contains("not {\"network\""));
        save(&f, BOTH).unwrap();
        assert_eq!(load(&f), Ok(BOTH));
    }

    #[test]
    fn only_opening_a_lock_is_confirmed() {
        let off = Locks::default();
        let network = Locks {
            network: true,
            writes: false,
        };
        assert!(!off.opens_from(BOTH));
        assert!(!network.opens_from(BOTH));
        assert!(BOTH.opens_from(network));
        assert!(network.opens_from(off));
    }

    /// A path reaches the profile only as a parameter, so a quote or a
    /// parenthesis in a folder's name cannot change what it says.
    #[test]
    fn a_library_is_a_parameter_never_text() {
        let library = PathBuf::from("/Users/p/My \"Lib\" (2)");
        let p = profile(BOTH, std::slice::from_ref(&library));
        assert!(!p.text.contains("/Users/"), "{}", p.text);
        assert!(
            p.text.contains("(subpath (param \"WRITABLE0\"))"),
            "{}",
            p.text
        );
        let args = p.args();
        assert_eq!(args[0], "-D");
        let mut want = OsString::from("WRITABLE0=");
        want.push(&library);
        assert_eq!(args[1], want);
        assert_eq!(args[2], "-p");
    }

    /// Metal's cache and the shared map tiles are written under the write
    /// lock, and nothing else in the folders of caches they are in.
    #[cfg(target_os = "macos")]
    #[test]
    fn two_caches_are_the_only_folders_outside_the_library_written() {
        let metal = metal_cache_dir().unwrap();
        assert!(metal.ends_with("com.apple.metal"), "{metal:?}");
        let caches = metal.parent().unwrap();
        assert_eq!(caches, caches.canonicalize().unwrap(), "a real path");
        let library = Path::new("/Users/p/lib.datalib");
        let inside = writable(library, &library.join("root"), None);
        assert_eq!(inside, [library, &metal]);
        let elsewhere = Path::new("/Volumes/open");
        assert_eq!(
            writable(library, elsewhere, None),
            [library, elsewhere, &metal]
        );
        let tiles = Path::new("/Users/p/Library/Caches/imbue/openstreetmap-tiles");
        assert_eq!(
            writable(library, library, Some(tiles.to_path_buf())),
            [library, &metal, tiles]
        );
        let args = profile(BOTH, &inside).args();
        let mut want = OsString::from("WRITABLE1=");
        want.push(&metal);
        assert!(args.contains(&want), "{args:?}");
    }

    /// Each lock writes only its own rules, and every refusal is tagged.
    #[test]
    fn each_lock_is_its_own_rules() {
        let network = profile(
            Locks {
                network: true,
                writes: false,
            },
            &[],
        )
        .text;
        assert!(network.contains("(deny network-outbound"));
        assert!(!network.contains("file-write"));
        let writes = profile(
            Locks {
                network: false,
                writes: true,
            },
            &[PathBuf::from("/l")],
        )
        .text;
        assert!(writes.contains("(deny file-write*"));
        assert!(!writes.contains("network"));
        for text in [network, writes] {
            for deny in text.lines().filter(|l| l.starts_with("(deny")) {
                assert!(
                    deny.contains(&format!("(with message \"{TAG}\")")),
                    "{deny}"
                );
            }
        }
    }

    #[test]
    fn the_write_lock_moves_the_temp_folder_and_the_fingerprints_into_the_library() {
        let root = Path::new("/lib");
        assert!(server_env(Locks::default(), root).is_empty());
        let network_only = server_env(
            Locks {
                network: true,
                writes: false,
            },
            root,
        );
        assert_eq!(
            network_only,
            [("DATALIB_OUTER_SANDBOX", OsString::from("1"))]
        );
        let both = server_env(BOTH, root);
        assert!(both.contains(&("TMPDIR", OsString::from("/lib/system/tmp"))));
        assert!(both.contains(&(
            "DATALIB_CACHE_DIR",
            OsString::from("/lib/system/fingerprint_cache")
        )));
        let made = folders(BOTH, root);
        for (name, value) in &both[1..] {
            assert!(made.contains(&PathBuf::from(value)), "{name} is not made");
        }
    }

    #[test]
    fn a_report_is_read_only_with_the_tag() {
        let r = refusal(&format!(
            "Sandbox: datalib_step(812) deny(1) file-write-create /Users/p/x.txt\n{TAG}"
        ))
        .unwrap();
        assert_eq!(r.program, "datalib_step");
        assert_eq!(r.what, "file-write-create /Users/p/x.txt");
        let repeated = refusal(&format!(
            "2 duplicate reports for Sandbox: curl(9) deny(1) network-outbound 1.2.3.4:443\n{TAG}"
        ))
        .unwrap();
        assert_eq!(repeated.what, "network-outbound 1.2.3.4:443");
        assert_eq!(
            refusal("Sandbox: curl(9) deny(1) network-outbound 1.2.3.4:443\ndatalib-hold:3"),
            None
        );
    }

    #[test]
    fn the_latest_refusals_are_kept_and_all_are_counted() {
        let mut r = Refusals::default();
        for i in 0..(KEPT + 5) {
            r.record(Refusal {
                program: "p".into(),
                what: i.to_string(),
            });
        }
        assert_eq!(r.count, (KEPT + 5) as u64);
        assert_eq!(r.latest.len(), KEPT);
        assert_eq!(r.latest.front().unwrap().what, "5");
    }
}
