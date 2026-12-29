//! Holds a step's or an applet's process, and everything it starts, to
//! what its config entry's `network` allows and, on a mac and on Windows, to
//! the folders it may write ([`Writes`]), and on a mac and on Linux reports
//! each thing a held process tried and was refused. No platform's way
//! needs a privilege, and a child inherits it and cannot drop it.
//!
//! - **macOS**: the command runs under `/usr/bin/sandbox-exec` with a
//!   profile (`sbpl.rs`) that refuses every write outside the folders it
//!   names and, for `network = "none"`, every socket but a unix one and
//!   the name resolver's unix socket and Mach service, so a name does not
//!   resolve. Each refusal carries a tag naming this start, which the
//!   kernel's report of it repeats; one `log stream` per process reads the
//!   reports back (`macos.rs`). macOS cannot put a sandbox inside another,
//!   so where the runner is told one already holds it
//!   (`DATALIB_OUTER_SANDBOX`, Bazel's in a test) the command runs as it
//!   is, and nothing is reported.
//! - **Linux**: a seccomp filter, installed between fork and exec, stops
//!   creating any socket but a unix one, and `io_uring_setup`, since an
//!   io_uring can create a socket without the `socket` call. The filter
//!   hands each such call to a thread of the parent, which records it and
//!   refuses it (`linux.rs`). Needs Linux 5.8.
//!
//! - **Windows**: an AppContainer for `network = "none"`, which also reads
//!   nothing outside the library and Datalib's own folders, and a lowered
//!   integrity level for the rest. Nothing is reported (`windows.rs`).
//!
//! A refused call fails with `EPERM` ("Operation not permitted"; on Windows
//! "Access is denied"), and the process carries on however it handles that.
//!
//! The holds are on by default on a mac and on Windows and off on Linux, where Datalib
//! often runs in a container whose kernel refuses the filter: gVisor,
//! which Modal's sandboxes run on, refuses the seccomp listener with
//! `EINVAL`. `DATALIB_STEP_SANDBOX` ([`Holds::from_env`]) says otherwise.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_config::Network;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as imp;
mod library;
#[cfg_attr(not(windows), allow(dead_code))]
mod plan;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod sbpl;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

pub use library::Held;

/// What a held process may write, on a mac and on Windows. Each path is real (no link
/// left in it, `/tmp` as `/private/tmp`), since the kernel matches the
/// path a file is reached by after following links.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Writes {
    /// Folders it may write anything under.
    pub allowed: Vec<PathBuf>,
    /// Files and folders it may not write even inside an allowed folder.
    pub refused: Vec<PathBuf>,
    /// Files whose contents it may not read; it may still see they are there.
    pub unreadable: Vec<PathBuf>,
    /// Whose these are: Windows makes one container for each.
    pub who: String,
}

impl Writes {
    /// Each path made real, the part that does not exist yet kept as
    /// written below the part that does.
    pub fn real(allowed: &[PathBuf], refused: &[PathBuf], unreadable: &[PathBuf]) -> Writes {
        let all = |paths: &[PathBuf]| paths.iter().map(|p| real_path(p)).collect();
        Writes {
            allowed: all(allowed),
            refused: all(refused),
            unreadable: all(unreadable),
            who: String::new(),
        }
    }
}

/// `path` with its links followed, as far as it exists.
pub fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// What one process is held to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub network: Network,
    /// Not held on Linux.
    pub writes: Writes,
}

/// Whether the runner itself already runs inside a sandbox, which only a
/// mac needs to know: it cannot start one inside another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outer {
    No,
    Sandboxed,
}

impl Outer {
    /// [`Outer::Sandboxed`] where `DATALIB_OUTER_SANDBOX` is set.
    pub fn from_env() -> Outer {
        match std::env::var_os(datalib_env::DATALIB_OUTER_SANDBOX) {
            Some(_) => Outer::Sandboxed,
            None => Outer::No,
        }
    }
}

/// Whether a hold is made at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// Every step and applet is held on a mac and on Windows; on Linux, one whose
    /// `network` is `"none"`.
    On,
    /// Nothing is held, whatever its `network`, and nothing is reported.
    Off,
}

impl Holds {
    /// On on a mac and on Windows, off on Linux.
    pub const DEFAULT: Holds = if cfg!(any(target_os = "macos", windows)) {
        Holds::On
    } else {
        Holds::Off
    };

    /// The line the runner and the server log once when
    /// `DATALIB_STEP_SANDBOX=off` turns the holds off.
    pub const OFF_NOTE: &str = "DATALIB_STEP_SANDBOX=off: every step and applet starts as it is, \
                                whatever its `network`, and no refused attempt is reported";

    /// What `DATALIB_STEP_SANDBOX` says: `on` holds, `off` does not, unset
    /// is [`Holds::DEFAULT`], and anything else is an error naming the
    /// value.
    pub fn from_env() -> Result<Holds, String> {
        Holds::parse(std::env::var_os(datalib_env::DATALIB_STEP_SANDBOX).as_deref())
    }

    /// Whether `DATALIB_STEP_SANDBOX` itself turns the holds off, which is
    /// worth a line in the log; off by default is not.
    pub fn turned_off_by_env() -> bool {
        std::env::var_os(datalib_env::DATALIB_STEP_SANDBOX).is_some_and(|v| v == "off")
    }

    /// [`Holds::from_env`] over the variable's value.
    pub fn parse(value: Option<&std::ffi::OsStr>) -> Result<Holds, String> {
        match value {
            None => Ok(Holds::DEFAULT),
            Some(v) if v == "on" => Ok(Holds::On),
            Some(v) if v == "off" => Ok(Holds::Off),
            Some(v) => Err(format!(
                "{} is {:?}; it is `on`, `off` or unset",
                datalib_env::DATALIB_STEP_SANDBOX,
                v.to_string_lossy()
            )),
        }
    }
}

/// What a refused attempt tried to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Network,
    Write,
    Read,
}

/// One thing a held process tried and was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub pid: u32,
    /// The program's name: the file name of its executable on Linux, the
    /// name the kernel's report gives on a mac.
    pub program: String,
    /// The call, as the platform describes it: `socket(AF_INET,
    /// SOCK_STREAM)` on Linux, `network-outbound remote:*:443` on a mac,
    /// whose report leaves the address out.
    pub what: String,
}

impl Attempt {
    /// Which of its holds refused it, by the call: a mac's reports name a
    /// file operation `file-…` (`forbidden-link-priv<file-write*>` for a
    /// link), anything else is the network's.
    pub fn refused(&self) -> Refused {
        let what = self.what.as_str();
        if what.starts_with("file-read") {
            Refused::Read
        } else if what.starts_with("file-") || what.starts_with("forbidden-link") {
            Refused::Write
        } else {
            Refused::Network
        }
    }
}

type Report = Arc<dyn Fn(Attempt) + Send + Sync>;

/// The hold for one start of one command: made before the start, applied
/// to its command, then watched once the process runs.
pub struct Hold {
    imp: Option<imp::Hold>,
}

impl Hold {
    /// On a mac the first hold of a process starts its `log stream` and
    /// blocks until the stream reads, under a second as measured; an error
    /// when it does not.
    pub fn new(limits: &Limits, outer: Outer, holds: Holds) -> std::io::Result<Hold> {
        let imp = match holds {
            Holds::Off => None,
            Holds::On => imp::Hold::new(limits, outer)?,
        };
        Ok(Hold { imp })
    }

    /// The program to start, and its arguments, for a command whose
    /// program is `program`.
    pub fn argv(&self, program: OsString, args: &[String]) -> (OsString, Vec<OsString>) {
        let args = args.iter().map(OsString::from).collect();
        match &self.imp {
            None => (program, args),
            Some(hold) => hold.argv(program, args),
        }
    }

    /// Install, in the child about to exec, whatever [`Hold::argv`] could
    /// not do.
    pub fn apply(&self, cmd: &mut std::process::Command) {
        if let Some(hold) = &self.imp {
            hold.apply(cmd);
        }
    }

    /// Where a program outside connects to the pipe the held process
    /// listens on as [`own_pipe`]`(name)`.
    #[cfg(windows)]
    pub fn pipe(&self, name: &str) -> std::io::Result<OsString> {
        match &self.imp {
            None => Ok(own_pipe(name)),
            Some(hold) => hold.pipe(name),
        }
    }

    /// Once the process has started: call `report` for each attempt it or
    /// a process it started makes, on a thread of this crate's. Reports
    /// keep coming until the [`Watch`] is dropped, and on a mac for two
    /// seconds after, since the system log is that late. An error means
    /// the process is still held, and its attempts go unreported.
    pub fn watch(self, report: impl Fn(Attempt) + Send + Sync + 'static) -> std::io::Result<Watch> {
        let imp = match self.imp {
            None => None,
            Some(hold) => Some(hold.watch(Arc::new(report))?),
        };
        Ok(Watch { _imp: imp })
    }
}

/// The one name a process may give a pipe whether or not a container
/// holds it.
#[cfg(windows)]
pub fn own_pipe(name: &str) -> OsString {
    format!(r"\\.\pipe\LOCAL\{name}").into()
}

pub struct Watch {
    _imp: Option<imp::Watch>,
}

#[cfg(all(test, windows))]
mod windows_tests;

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::*;

    /// Set to the network the child runs with, by [`run_child`].
    const CHILD: &str = "DATALIB_SANDBOX_TEST_CHILD";
    /// Set, on a mac, to the folder the child tries its writes in.
    const CHILD_DIR: &str = "DATALIB_SANDBOX_TEST_DIR";

    /// What the child is held to: `network`, and on a mac the writes of
    /// [`held_writes`] under `dir`.
    fn limits(network: Network, dir: Option<&Path>) -> Limits {
        Limits {
            network,
            writes: dir.map(held_writes).unwrap_or_default(),
        }
    }

    /// May write `allowed/`, but not `allowed/config.toml`, and may not
    /// read `secret`.
    fn held_writes(dir: &Path) -> Writes {
        Writes::real(
            &[dir.join("allowed")],
            &[dir.join("allowed").join("config.toml")],
            &[dir.join("secret")],
        )
    }

    /// The child's writes and read under `dir`, one line each.
    fn tried_files(dir: &Path) -> Vec<String> {
        let outcome =
            |name: &str, ok: bool| format!("{name} {}", if ok { "ok" } else { "refused" });
        let write = |p: PathBuf| std::fs::write(p, "x").is_ok();
        vec![
            outcome("write-allowed", write(dir.join("allowed").join("a"))),
            outcome("write-outside", write(dir.join("outside"))),
            outcome(
                "write-config",
                write(dir.join("allowed").join("config.toml")),
            ),
            outcome("read-secret", std::fs::read(dir.join("secret")).is_ok()),
            outcome("stat-secret", std::fs::metadata(dir.join("secret")).is_ok()),
        ]
    }

    /// What the child reports, one line per thing it tried. It looks a
    /// name up only with no network, so the control run asks no resolver.
    fn tried(network: &str) -> Vec<String> {
        use std::net::{TcpListener, TcpStream, ToSocketAddrs};
        let outcome =
            |name: &str, ok: bool| format!("{name} {}", if ok { "ok" } else { "refused" });
        let unix = std::os::unix::net::UnixStream::pair().is_ok();
        let listen = TcpListener::bind("127.0.0.1:0");
        let connect = match &listen {
            Ok(l) => TcpStream::connect(l.local_addr().unwrap()).is_ok(),
            Err(_) => false,
        };
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .status()
            .is_ok_and(|s| s.success());
        let mut out = vec![
            outcome("unix", unix),
            outcome("loopback-bind", listen.is_ok()),
            outcome("loopback-connect", connect),
            outcome("udp6", std::net::UdpSocket::bind("[::1]:0").is_ok()),
            outcome("child", child),
        ];
        if network == "none" {
            let lookup = ("example.com", 443).to_socket_addrs().is_ok();
            out.push(outcome("lookup", lookup));
        }
        #[cfg(target_os = "linux")]
        out.push(outcome("read-own-memory", reads_own_memory()));
        #[cfg(target_os = "linux")]
        out.push(format!("seccomp-filters {}", seccomp_filters()));
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            out.extend(tried_files(Path::new(&dir)));
        }
        out
    }

    /// Reads a byte of this process's own memory the way one would read
    /// another's, with `process_vm_readv`. On itself the kernel always
    /// allows it, whatever Yama says, so only the hold refuses it.
    #[cfg(target_os = "linux")]
    fn reads_own_memory() -> bool {
        let source = [7u8; 1];
        let mut target = [0u8; 1];
        let local = libc::iovec {
            iov_base: target.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let remote = libc::iovec {
            iov_base: source.as_ptr() as *mut libc::c_void,
            iov_len: 1,
        };
        // Safety: both buffers outlive the call, and each is one byte.
        let read = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
        read == 1 && target[0] == 7
    }

    /// How many seccomp filters hold this process, by
    /// `/proc/self/status` (Linux 5.9).
    #[cfg(target_os = "linux")]
    fn seccomp_filters() -> u32 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        status
            .lines()
            .find_map(|l| l.strip_prefix("Seccomp_filters:"))
            .unwrap_or_else(|| panic!("no Seccomp_filters line in:\n{status}"))
            .trim()
            .parse()
            .unwrap()
    }

    /// Not a test: the body each sandboxed child runs, started by
    /// [`run_child`] as this test binary with `--exact` and `--ignored`.
    #[test]
    #[ignore = "run by the sandbox tests as their child process"]
    fn sandbox_child() {
        use std::io::Write as _;
        if let Ok(network) = std::env::var(CHILD) {
            let report = tried(&network).join("\n");
            writeln!(std::io::stdout(), "{report}").unwrap();
        }
    }

    struct Ran {
        out: String,
        ok: bool,
        err: String,
        pid: u32,
        attempts: Arc<Mutex<Vec<Attempt>>>,
        _watch: Watch,
    }

    impl Ran {
        /// The attempts reported once one matches `wanted`, or a failure
        /// naming what came.
        fn attempts_once(&self, wanted: impl Fn(&Attempt) -> bool) -> Vec<Attempt> {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let attempts = self.attempts.lock().unwrap().clone();
                if attempts.iter().any(&wanted) {
                    return attempts;
                }
                assert!(
                    Instant::now() < deadline,
                    "no such attempt reported in 30 s; reported: {attempts:#?}"
                );
                std::thread::park_timeout(Duration::from_millis(50));
            }
        }
    }

    /// `program` held as [`run_held_in`] holds it, with no folder.
    #[cfg(target_os = "macos")]
    fn run_held(limits: &Limits, holds: Holds, program: &Path, args: &[&str]) -> Ran {
        run_held_in(limits, holds, program, args, None)
    }

    /// Run `program` as the runner runs a step: its argv through
    /// [`Hold::argv`], its `Command` through [`Hold::apply`], then
    /// watched.
    fn run_held_in(
        limits: &Limits,
        holds: Holds,
        program: &Path,
        args: &[&str],
        dir: Option<&Path>,
    ) -> Ran {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let hold = Hold::new(limits, Outer::No, holds).unwrap();
        let (program, args) = hold.argv(program.as_os_str().to_owned(), &args);
        let mut cmd = std::process::Command::new(program);
        if let Some(dir) = dir {
            cmd.env(CHILD_DIR, dir);
        }
        cmd.args(args)
            .env(CHILD, limits.network.as_str())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        hold.apply(&mut cmd);
        let child = cmd.spawn().unwrap();
        let pid = child.id();
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let into = attempts.clone();
        let watch = hold.watch(move |a| into.lock().unwrap().push(a)).unwrap();
        let out = child.wait_with_output().unwrap();
        Ran {
            out: String::from_utf8_lossy(&out.stdout).into_owned(),
            ok: out.status.success(),
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
            pid,
            attempts,
            _watch: watch,
        }
    }

    /// This binary's `sandbox_child`, held to `network`.
    fn run_child(network: Network) -> Ran {
        run_child_with(network, Holds::On)
    }

    fn run_child_with(network: Network, holds: Holds) -> Ran {
        run_child_in(&limits(network, None), holds, None)
    }

    fn run_child_in(limits: &Limits, holds: Holds, dir: Option<&Path>) -> Ran {
        let exe = std::env::current_exe().unwrap();
        let ran = run_held_in(
            limits,
            holds,
            &exe,
            &[
                "--exact",
                "tests::sandbox_child",
                "--ignored",
                "--nocapture",
            ],
            dir,
        );
        assert!(ran.ok, "{}", ran.err);
        ran
    }

    /// A step with no network cannot open an internet socket, not even on
    /// loopback, nor can a program it starts; unix sockets and starting a
    /// program still work. On a mac it cannot look a name up either.
    #[test]
    fn a_step_with_no_network_cannot_open_an_internet_socket() {
        let out = run_child(Network::None).out;
        let mut want = vec![
            "unix ok",
            "loopback-bind refused",
            "loopback-connect refused",
            "udp6 refused",
            "child ok",
        ];
        if cfg!(target_os = "macos") {
            want.push("lookup refused");
        }
        for line in want {
            assert!(out.contains(line), "want {line:?} in:\n{out}");
        }
    }

    /// A refused attempt is reported, naming the process that made it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_refused_attempt_is_reported_with_its_process() {
        let ran = run_child(Network::None);
        let bind = "socket(AF_INET, SOCK_STREAM)";
        let attempts = ran.attempts_once(|a| a.what == bind);
        let found = attempts.iter().find(|a| a.what == bind).expect("matched");
        assert_eq!(found.pid, ran.pid, "{attempts:#?}");
        assert!(!found.program.is_empty(), "{attempts:#?}");
    }

    /// A held process cannot act through another one, which may have the
    /// network: the calls that read another process's memory are refused
    /// and reported like a socket.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_step_with_no_network_cannot_read_another_process() {
        let ran = run_child(Network::None);
        assert!(
            ran.out.contains("read-own-memory refused"),
            "want it refused in:\n{}",
            ran.out
        );
        // Which process is named is `a_refused_attempt_is_reported_with_its_process`'s
        // to check: this call is the child's last, and the listener reads
        // `/proc` after answering it, by when the child may be gone.
        ran.attempts_once(|a| a.what == "process_vm_readv");
    }

    /// The same on a mac.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_attempt_is_reported_with_its_process() {
        let ran = run_held(
            &limits(Network::None, None),
            Holds::On,
            Path::new("/usr/bin/nc"),
            &["-z", "127.0.0.1", "9"],
        );
        let wanted = |a: &Attempt| a.program == "nc" && a.what.starts_with("network-outbound");
        let attempts = ran.attempts_once(wanted);
        let found = attempts.iter().find(|a| wanted(a)).expect("matched");
        assert_eq!(found.pid, ran.pid, "{attempts:#?}");
    }

    /// The control for the tests above: the same child, with the network,
    /// and nothing to report.
    #[test]
    fn a_step_with_any_network_can() {
        let ran = run_child(Network::Any);
        for line in [
            "unix ok",
            "loopback-bind ok",
            "loopback-connect ok",
            "child ok",
            #[cfg(target_os = "linux")]
            "read-own-memory ok",
        ] {
            assert!(ran.out.contains(line), "want {line:?} in:\n{}", ran.out);
        }
        assert!(ran.attempts.lock().unwrap().is_empty());
    }

    /// On Linux, which holds no writes, a step or an applet with the
    /// network gets no hold at all, under any setting, so a kernel that
    /// refuses one (gVisor, on Modal) still starts it: its command is left
    /// as written, and nothing is installed in the child or watched.
    #[cfg(target_os = "linux")]
    #[test]
    fn on_linux_a_step_with_any_network_is_not_held_at_all() {
        let args = ["run".to_string()];
        for outer in [Outer::No, Outer::Sandboxed] {
            for holds in [Holds::On, Holds::Off] {
                let hold = Hold::new(&limits(Network::Any, None), outer, holds).unwrap();
                assert!(hold.imp.is_none(), "{outer:?} {holds:?}");
                assert_eq!(
                    hold.argv("prog".into(), &args),
                    (OsString::from("prog"), vec![OsString::from("run")]),
                    "{outer:?} {holds:?}"
                );
            }
        }
    }

    /// The same seen from inside the child on Linux: a step with the
    /// network, or any step with the holds off, runs under exactly the
    /// seccomp filters this process has, and only a held step gets one
    /// more.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_held_step_gets_a_seccomp_filter() {
        let mine = seccomp_filters();
        let filters = |network, holds| {
            let out = run_child_with(network, holds).out;
            out.lines()
                .find_map(|l| l.strip_prefix("seccomp-filters "))
                .unwrap_or_else(|| panic!("no seccomp-filters line in:\n{out}"))
                .parse::<u32>()
                .unwrap()
        };
        assert_eq!(filters(Network::Any, Holds::On), mine, "any, holds on");
        assert_eq!(filters(Network::None, Holds::Off), mine, "none, holds off");
        assert_eq!(
            filters(Network::None, Holds::On),
            mine + 1,
            "none, holds on"
        );
    }

    /// With the holds off, a step with no network runs as one with the
    /// network does, and nothing is reported.
    #[test]
    fn with_the_holds_off_a_step_with_no_network_can() {
        let ran = run_child_with(Network::None, Holds::Off);
        for line in [
            "unix ok",
            "loopback-bind ok",
            "loopback-connect ok",
            "child ok",
        ] {
            assert!(ran.out.contains(line), "want {line:?} in:\n{}", ran.out);
        }
        assert!(ran.attempts.lock().unwrap().is_empty());
    }

    /// `DATALIB_STEP_SANDBOX` is read as `on`, `off` or unset; a misspelling
    /// is an error rather than a silent hold or a silent release.
    #[test]
    fn the_holds_setting_is_on_off_or_unset() {
        assert_eq!(Holds::DEFAULT == Holds::On, cfg!(target_os = "macos"));
        let value = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(Holds::parse(None), Ok(Holds::DEFAULT));
        assert_eq!(Holds::parse(value("on").as_deref()), Ok(Holds::On));
        assert_eq!(Holds::parse(value("off").as_deref()), Ok(Holds::Off));
        let err = Holds::parse(value("false").as_deref()).unwrap_err();
        assert!(
            err.contains("\"false\"") && err.contains(datalib_env::DATALIB_STEP_SANDBOX),
            "{err}"
        );
    }

    /// Inside a sandbox the runner was told of, a mac starts the command
    /// as it is, since `sandbox-exec` there fails with "Operation not
    /// permitted" before the step runs.
    #[cfg(target_os = "macos")]
    #[test]
    fn inside_an_outer_sandbox_a_mac_starts_the_command_as_it_is() {
        let args = ["run".to_string()];
        let none = limits(Network::None, None);
        let hold = Hold::new(&none, Outer::Sandboxed, Holds::On).unwrap();
        let (program, wrapped) = hold.argv("prog".into(), &args);
        assert_eq!(
            (program, wrapped),
            (OsString::from("prog"), vec![OsString::from("run")])
        );
        let hold = Hold::new(&none, Outer::No, Holds::On).unwrap();
        let (program, wrapped) = hold.argv("prog".into(), &args);
        assert_eq!(program, OsString::from(macos::SANDBOX_EXEC));
        assert_eq!(
            wrapped[wrapped.len() - 2..],
            [OsString::from("prog"), OsString::from("run")]
        );
    }

    /// On a mac a held process writes only the folders it is given, not a
    /// file refused inside one, and cannot read a file it may not. With the
    /// network, it is held all the same.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_holds_every_process_to_its_folders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("allowed")).unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        let held = Limits {
            network: Network::Any,
            writes: held_writes(dir.path()),
        };
        let ran = run_child_in(&held, Holds::On, Some(dir.path()));
        for line in [
            "write-allowed ok",
            "write-outside refused",
            "write-config refused",
            "read-secret refused",
            // Listing a folder that holds it, as the index step does.
            "stat-secret ok",
            "loopback-connect ok",
        ] {
            assert!(ran.out.contains(line), "want {line:?} in:\n{}", ran.out);
        }
    }

    /// A refused write and a refused read are reported with the path, by
    /// an Apple program, whose reports macOS never drops; it drops some of
    /// another program's (`macos.rs`).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_reports_a_refused_write_and_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("allowed")).unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        let held = Limits {
            network: Network::Any,
            writes: held_writes(dir.path()),
        };
        let outside = real_path(&dir.path().join("outside"));
        let ran = run_held(
            &held,
            Holds::On,
            Path::new("/usr/bin/touch"),
            &[outside.to_str().unwrap()],
        );
        assert!(!ran.ok, "touch wrote {}", outside.display());
        let wanted = |a: &Attempt| {
            a.refused() == Refused::Write && a.what.ends_with(outside.to_str().unwrap())
        };
        let attempts = ran.attempts_once(wanted);
        let found = attempts.iter().find(|a| wanted(a)).expect("matched");
        assert_eq!(
            (found.program.as_str(), found.pid),
            ("touch", ran.pid),
            "{attempts:#?}"
        );

        let secret = real_path(&dir.path().join("secret"));
        let ran = run_held(
            &held,
            Holds::On,
            Path::new("/bin/cat"),
            &[secret.to_str().unwrap()],
        );
        assert!(!ran.ok, "cat read {}", secret.display());
        ran.attempts_once(|a| {
            a.refused() == Refused::Read && a.what.ends_with(secret.to_str().unwrap())
        });
    }

    /// Only the kernel's messages are read: reading every program's cost
    /// half a core while another program flooded the system log, and took
    /// any program's word for a refusal.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_reads_no_other_programs_log_messages() {
        let dir = tempfile::tempdir().unwrap();
        let held = limits(Network::Any, Some(dir.path()));
        let hold = Hold::new(&held, Outer::No, Holds::On).unwrap();
        let (program, args) = hold.argv("/usr/bin/touch".into(), &[]);
        let profile: String = args.iter().map(|a| a.to_string_lossy()).collect();
        let tag = profile
            .split('"')
            .find(|part| part.starts_with("datalib-hold:"))
            .unwrap_or_else(|| panic!("no tag in {profile}"));
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let into = attempts.clone();
        let ran = Ran {
            out: String::new(),
            ok: false,
            err: String::new(),
            pid: 0,
            attempts,
            _watch: hold.watch(move |a| into.lock().unwrap().push(a)).unwrap(),
        };

        let forged = format!("Sandbox: forged(1) deny(1) file-write-create /forged\n{tag}");
        let logged = std::process::Command::new("/usr/bin/logger")
            .arg(&forged)
            .status()
            .unwrap();
        assert!(logged.success());
        // The log may deliver one refusal ahead of the forged line. The
        // second is made only once the first has come back.
        for name in ["first", "second"] {
            let path = real_path(&dir.path().join(name));
            let touch = std::process::Command::new(&program)
                .args(&args)
                .arg(&path)
                .output()
                .unwrap();
            assert!(!touch.status.success(), "touch wrote {}", path.display());
            ran.attempts_once(|a| a.what.ends_with(path.to_str().unwrap()));
        }
        let attempts = ran.attempts.lock().unwrap().clone();
        assert!(
            attempts.iter().all(|a| a.program == "touch"),
            "{attempts:#?}"
        );
    }

    /// The holds off, the same child writes and reads what it likes.
    #[cfg(target_os = "macos")]
    #[test]
    fn with_the_holds_off_a_mac_holds_no_writes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("allowed")).unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        let held = Limits {
            network: Network::Any,
            writes: held_writes(dir.path()),
        };
        let ran = run_child_in(&held, Holds::Off, Some(dir.path()));
        for line in ["write-outside ok", "write-config ok", "read-secret ok"] {
            assert!(ran.out.contains(line), "want {line:?} in:\n{}", ran.out);
        }
    }

    #[test]
    fn a_refusal_says_what_it_refused() {
        let a = |what: &str| Attempt {
            pid: 1,
            program: "p".into(),
            what: what.into(),
        };
        assert_eq!(
            a("network-outbound remote:*:443").refused(),
            Refused::Network
        );
        assert_eq!(
            a("mach-lookup com.apple.dnssd.service").refused(),
            Refused::Network
        );
        assert_eq!(a("file-write-create /a").refused(), Refused::Write);
        assert_eq!(a("file-write-unlink /a").refused(), Refused::Write);
        assert_eq!(
            a("forbidden-link-priv<file-write*> /a /b").refused(),
            Refused::Write
        );
        assert_eq!(a("file-read-data /a").refused(), Refused::Read);
    }

    #[test]
    fn a_real_path_follows_links_as_far_as_the_path_exists() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        assert_eq!(
            real_path(&dir.path().join("link").join("not").join("yet")),
            real.join("not").join("yet")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_report_reads_as_its_process_and_call() {
        let tag = "datalib-network-hold:1-2-3";
        let msg =
            format!("Sandbox: Python Helper(13556) deny(1) network-outbound remote:*:9\n{tag}");
        assert_eq!(
            macos::parse_report(&msg),
            Some((
                tag.to_string(),
                Attempt {
                    pid: 13556,
                    program: "Python Helper".into(),
                    what: "network-outbound remote:*:9".into(),
                }
            ))
        );
        assert_eq!(
            macos::parse_report(&format!(
                "2 duplicate reports for Sandbox: node(7) deny(1) network-bind local:*:0\n{tag}"
            )),
            Some((
                tag.to_string(),
                Attempt {
                    pid: 7,
                    program: "node".into(),
                    what: "network-bind local:*:0".into(),
                }
            ))
        );
        assert_eq!(macos::parse_report(&format!("Sandbox: a b\n{tag}")), None);
    }
}
