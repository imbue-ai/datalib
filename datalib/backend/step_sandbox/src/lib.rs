//! Holds a step's process, and everything it starts, to what its config
//! entry's `network` allows. Neither platform's way needs a privilege, and
//! a child inherits it and cannot drop it.
//!
//! - **macOS**: the command runs under `/usr/bin/sandbox-exec` with a
//!   profile that refuses every socket but a unix one, and the name
//!   resolver's unix socket and Mach service, so a name does not resolve.
//!   macOS cannot put a sandbox inside another, so where the runner is
//!   told one already holds it (`DATALIB_OUTER_SANDBOX`, Bazel's in a
//!   test) the command runs as it is.
//! - **Linux**: a seccomp filter, installed between fork and exec, refuses
//!   creating any socket but a unix one, and `io_uring_setup`, since an
//!   io_uring can create a socket without the `socket` call.
//!
//! A refused call fails with `EPERM` ("Operation not permitted").

use std::ffi::OsString;

use datalib_config::Network;

/// Whether the runner itself already runs inside a sandbox that refuses
/// the network, which only a mac needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outer {
    No,
    RefusesNetwork,
}

impl Outer {
    /// [`Outer::RefusesNetwork`] where `DATALIB_OUTER_SANDBOX` is set.
    pub fn from_env() -> Outer {
        match std::env::var_os(datalib_env::DATALIB_OUTER_SANDBOX) {
            Some(_) => Outer::RefusesNetwork,
            None => Outer::No,
        }
    }
}

/// The program to start, and its arguments, for a step whose program is
/// `program`.
pub fn argv(
    network: Network,
    outer: Outer,
    program: OsString,
    args: &[String],
) -> (OsString, Vec<OsString>) {
    let args = args.iter().map(OsString::from).collect();
    match network {
        Network::Any => (program, args),
        Network::None => none::argv(outer, program, args),
    }
}

/// Install, in the child about to exec, whatever [`argv`] could not do.
pub fn hold(cmd: &mut std::process::Command, network: Network) {
    match network {
        Network::Any => {}
        Network::None => none::hold(cmd),
    }
}

#[cfg(target_os = "macos")]
mod none {
    use std::ffi::OsString;

    pub(super) const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

    /// Later rules win over earlier ones.
    pub(super) const PROFILE: &str = r#"(version 1)
(allow default)
(deny network*)
(allow network* (local unix-socket))
(allow network* (remote unix-socket))
(deny network* (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))
(deny mach-lookup (global-name "com.apple.dnssd.service"))
"#;

    use super::Outer;

    pub(super) fn argv(
        outer: Outer,
        program: OsString,
        args: Vec<OsString>,
    ) -> (OsString, Vec<OsString>) {
        if outer == Outer::RefusesNetwork {
            return (program, args);
        }
        let mut wrapped = vec![OsString::from("-p"), OsString::from(PROFILE), program];
        wrapped.extend(args);
        (OsString::from(SANDBOX_EXEC), wrapped)
    }

    pub(super) fn hold(_cmd: &mut std::process::Command) {}
}

#[cfg(target_os = "linux")]
mod none {
    use std::ffi::OsString;
    use std::os::unix::process::CommandExt;

    /// A seccomp filter stacks on any a parent installed, so `_outer`
    /// changes nothing here.
    pub(super) fn argv(
        _outer: super::Outer,
        program: OsString,
        args: Vec<OsString>,
    ) -> (OsString, Vec<OsString>) {
        (program, args)
    }

    pub(super) fn hold(cmd: &mut std::process::Command) {
        let filter = filter();
        // Safety: between fork and exec only async-signal-safe calls may
        // run. `prctl` is a system call; the filter was built above, before
        // the fork, and only read here.
        unsafe {
            cmd.pre_exec(move || install(&filter));
        }
    }

    fn install(filter: &[libc::sock_filter]) -> std::io::Result<()> {
        let prog = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_ptr() as *mut libc::sock_filter,
        };
        // Safety: plain system calls; `prog` points at `filter`, which
        // outlives both.
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &prog as *const libc::sock_fprog,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    // Classic BPF, as `linux/filter.h` and `linux/bpf_common.h` spell it.
    const BPF_LD_W_ABS: u16 = 0x20;
    const BPF_JMP_JEQ_K: u16 = 0x15;
    const BPF_JMP_JGE_K: u16 = 0x35;
    const BPF_RET_K: u16 = 0x06;

    // Offsets into `struct seccomp_data`: the call's number, the
    // architecture it was made in, and the low half of its first
    // argument (both architectures here are little-endian).
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    const ARG0: u32 = 16;

    const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
    const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xC000_00B7;

    /// The x32 calls on x86_64 carry this bit; none is allowed.
    const X32_BIT: u32 = 0x4000_0000;

    fn stmt(code: u16, k: u32) -> libc::sock_filter {
        libc::sock_filter {
            code,
            jt: 0,
            jf: 0,
            k,
        }
    }

    fn jump(code: u16, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
        libc::sock_filter { code, jt, jf, k }
    }

    /// Allow every call but these, each refused with `EPERM`: any call
    /// made in another architecture's convention (a 32-bit one, x32),
    /// `io_uring_setup`, and `socket` for any family but `AF_UNIX`.
    fn filter() -> Vec<libc::sock_filter> {
        vec![
            stmt(BPF_LD_W_ABS, ARCH),
            jump(BPF_JMP_JEQ_K, AUDIT_ARCH, 1, 0),
            stmt(BPF_RET_K, REFUSE),
            stmt(BPF_LD_W_ABS, NR),
            jump(BPF_JMP_JGE_K, X32_BIT, 0, 1),
            stmt(BPF_RET_K, REFUSE),
            jump(BPF_JMP_JEQ_K, libc::SYS_io_uring_setup as u32, 0, 1),
            stmt(BPF_RET_K, REFUSE),
            jump(BPF_JMP_JEQ_K, libc::SYS_socket as u32, 0, 3),
            stmt(BPF_LD_W_ABS, ARG0),
            jump(BPF_JMP_JEQ_K, libc::AF_UNIX as u32, 1, 0),
            stmt(BPF_RET_K, REFUSE),
            stmt(BPF_RET_K, ALLOW),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set to the network the child runs with, by [`run_child`].
    const CHILD: &str = "DATALIB_SANDBOX_TEST_CHILD";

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
        out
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

    /// Run this binary's `sandbox_child` as the runner runs a step: its
    /// argv through [`argv`], its `Command` through [`hold`].
    fn run_child(network: Network) -> String {
        let exe = std::env::current_exe().unwrap();
        let args = [
            "--exact",
            "tests::sandbox_child",
            "--ignored",
            "--nocapture",
        ]
        .map(String::from);
        let (program, args) = argv(network, Outer::No, exe.into_os_string(), &args);
        let mut cmd = std::process::Command::new(program);
        cmd.args(args).env(CHILD, network.as_str());
        hold(&mut cmd, network);
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A step with no network cannot open an internet socket, not even on
    /// loopback, nor can a program it starts; unix sockets and starting a
    /// program still work. On a mac it cannot look a name up either.
    #[test]
    fn a_step_with_no_network_cannot_open_an_internet_socket() {
        let out = run_child(Network::None);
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

    /// The control for the test above: the same child, with the network.
    #[test]
    fn a_step_with_any_network_can() {
        let out = run_child(Network::Any);
        for line in [
            "unix ok",
            "loopback-bind ok",
            "loopback-connect ok",
            "child ok",
        ] {
            assert!(out.contains(line), "want {line:?} in:\n{out}");
        }
    }

    /// Inside a sandbox the runner was told of, a mac starts the command
    /// as it is, since `sandbox-exec` there fails with "Operation not
    /// permitted" before the step runs.
    #[cfg(target_os = "macos")]
    #[test]
    fn inside_an_outer_sandbox_a_mac_starts_the_command_as_it_is() {
        let args = ["run".to_string()];
        let (program, wrapped) = argv(Network::None, Outer::RefusesNetwork, "prog".into(), &args);
        assert_eq!(
            (program, wrapped),
            (OsString::from("prog"), vec![OsString::from("run")])
        );
        let (program, wrapped) = argv(Network::None, Outer::No, "prog".into(), &args);
        assert_eq!(program, OsString::from(none::SANDBOX_EXEC));
        assert_eq!(
            wrapped[2..],
            [OsString::from("prog"), OsString::from("run")]
        );
    }
}
