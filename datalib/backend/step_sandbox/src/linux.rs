//! Linux's hold: a seccomp filter installed between fork and exec, whose
//! refusals go to a listener (`SECCOMP_RET_USER_NOTIF`) rather than
//! failing in the kernel. The child hands the listener's descriptor to
//! the parent over a socket pair; a thread of the parent then takes each
//! stopped call, records it, and answers it with `EPERM`. A call made
//! while no one listens fails with `ENOSYS`, so the hold holds even when
//! the parent is gone.
//!
//! The listener reports the end of the last process holding the filter
//! as a hang-up, which needs Linux 5.8; the thread then ends.

use std::ffi::OsString;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::process::CommandExt as _;

use datalib_config::Network;

use super::{Attempt, Limits, Outer, Report};

pub(super) struct Hold {
    filter: Vec<libc::sock_filter>,
    sizes: Sizes,
    /// The parent's end of the pair the child sends the listener over.
    parent: OwnedFd,
    /// The child's end; the parent's copy closes once the child runs, so
    /// a child that dies before sending reads as the end of the pair.
    child: OwnedFd,
}

impl Hold {
    /// Only a process with no network is held: Linux holds no writes. A
    /// seccomp filter stacks on any a parent installed, so `_outer`
    /// changes nothing here.
    pub(super) fn new(limits: &Limits, _outer: Outer) -> std::io::Result<Option<Hold>> {
        if limits.network == Network::Any {
            return Ok(None);
        }
        let mut fds = [0; 2];
        // Safety: a plain system call filling `fds`.
        let made = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        if made != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Safety: both were just made and nothing else owns them.
        let (parent, child) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        Ok(Some(Hold {
            filter: filter(),
            sizes: Sizes::of_kernel()?,
            parent,
            child,
        }))
    }

    pub(super) fn argv(&self, program: OsString, args: Vec<OsString>) -> (OsString, Vec<OsString>) {
        (program, args)
    }

    pub(super) fn apply(&self, cmd: &mut std::process::Command) {
        let filter = self.filter.clone();
        let to_parent = self.child.as_raw_fd();
        // Safety: between fork and exec only async-signal-safe calls may
        // run. Every call in `install` is a system call; the filter was
        // built above, before the fork, and is only read.
        unsafe {
            cmd.pre_exec(move || install(&filter, to_parent));
        }
    }

    /// An error leaves the listener unread, so each stopped call fails
    /// with `ENOSYS` instead of `EPERM`: still refused, but unreported.
    pub(super) fn watch(self, report: Report) -> std::io::Result<Watch> {
        let Hold {
            parent,
            child,
            sizes,
            ..
        } = self;
        drop(child);
        std::thread::Builder::new()
            .name("datalib-sandbox-watch".into())
            .spawn(move || {
                if let Some(listener) = receive_fd(&parent) {
                    serve(&listener, sizes, &report);
                }
            })?;
        Ok(Watch)
    }
}

pub(super) struct Watch;

fn install(filter: &[libc::sock_filter], to_parent: RawFd) -> std::io::Result<()> {
    let prog = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_ptr() as *mut libc::sock_filter,
    };
    // Safety: plain system calls; `prog` points at `filter`, which
    // outlives them.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let listener = libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
            &prog as *const libc::sock_fprog,
        );
        if listener < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let listener = listener as RawFd;
        let sent = send_fd(to_parent, listener);
        libc::close(listener);
        sent
    }
}

/// Room for one `SCM_RIGHTS` message carrying one descriptor, aligned as
/// a `cmsghdr` must be.
type CmsgSpace = [u64; 4];

/// Send `fd` over `sock`. Async-signal-safe: no allocation.
unsafe fn send_fd(sock: RawFd, fd: RawFd) -> std::io::Result<()> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut space: CmsgSpace = [0; 4];
    let mut msg: libc::msghdr = std::mem::zeroed();
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1 as _;
    msg.msg_control = space.as_mut_ptr().cast();
    msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as _;
    let cmsg = libc::CMSG_FIRSTHDR(&msg);
    (*cmsg).cmsg_level = libc::SOL_SOCKET;
    (*cmsg).cmsg_type = libc::SCM_RIGHTS;
    (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
    std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>(), fd);
    if libc::sendmsg(sock, &msg, libc::MSG_NOSIGNAL) < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The descriptor the child sends, or `None` when it ended without
/// sending one.
fn receive_fd(sock: &OwnedFd) -> Option<OwnedFd> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut space: CmsgSpace = [0; 4];
    // Safety: `msg` points at buffers that outlive the call, and the
    // control message is read only where the kernel says one is.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1 as _;
        msg.msg_control = space.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of::<CmsgSpace>() as _;
        let got = loop {
            let got = libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if got >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                break got;
            }
        };
        if got <= 0 {
            return None;
        }
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null()
            || (*cmsg).cmsg_level != libc::SOL_SOCKET
            || (*cmsg).cmsg_type != libc::SCM_RIGHTS
        {
            return None;
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<RawFd>());
        Some(OwnedFd::from_raw_fd(fd))
    }
}

/// A buffer of `bytes` zeroed bytes, aligned for the kernel's structs.
fn zeroed(bytes: u16) -> Vec<u64> {
    vec![0; usize::from(bytes).div_ceil(8)]
}

/// How large the kernel's listener structs are, which a newer kernel may
/// make larger than `libc`'s.
#[derive(Clone, Copy)]
struct Sizes {
    notif: u16,
    resp: u16,
}

impl Sizes {
    fn of_kernel() -> std::io::Result<Sizes> {
        // Safety: the kernel fills `sizes`.
        let mut sizes: libc::seccomp_notif_sizes = unsafe { std::mem::zeroed() };
        let asked = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_GET_NOTIF_SIZES,
                0,
                &mut sizes as *mut libc::seccomp_notif_sizes,
            )
        };
        if asked != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Sizes {
            notif: sizes
                .seccomp_notif
                .max(std::mem::size_of::<libc::seccomp_notif>() as u16),
            resp: sizes
                .seccomp_notif_resp
                .max(std::mem::size_of::<libc::seccomp_notif_resp>() as u16),
        })
    }
}

/// Take each stopped call until the last held process ends.
fn serve(listener: &OwnedFd, sizes: Sizes, report: &Report) {
    loop {
        let mut poll = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Safety: a plain system call on one `pollfd`.
        let ready = unsafe { libc::poll(&mut poll, 1, -1) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if poll.revents & libc::POLLIN == 0 {
            return;
        }
        let mut notif = zeroed(sizes.notif);
        // Safety: `notif` is zeroed and as large as the kernel asked.
        let received = unsafe {
            libc::ioctl(
                listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_RECV,
                notif.as_mut_ptr(),
            )
        };
        if received != 0 {
            // The caller was killed between the poll and here.
            continue;
        }
        // Safety: the kernel filled at least a `seccomp_notif`.
        let call = unsafe { std::ptr::read(notif.as_ptr().cast::<libc::seccomp_notif>()) };
        let mut resp = zeroed(sizes.resp);
        // Safety: `resp` is as large as the kernel asked, and aligned.
        unsafe {
            resp.as_mut_ptr()
                .cast::<libc::seccomp_notif_resp>()
                .write(libc::seccomp_notif_resp {
                    id: call.id,
                    val: 0,
                    error: -libc::EPERM,
                    flags: 0,
                });
            // An error here means the caller is gone; nothing to answer.
            libc::ioctl(
                listener.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_SEND,
                resp.as_mut_ptr(),
            );
        }
        report(attempt_of(&call));
    }
}

fn attempt_of(call: &libc::seccomp_notif) -> Attempt {
    // `call.pid` is the thread's id; the process is its thread group.
    let tid = call.pid;
    let pid = std::fs::read_to_string(format!("/proc/{tid}/status"))
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("Tgid:"))
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(tid);
    let program = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "(gone)".to_string());
    Attempt {
        pid,
        program,
        what: describe(&call.data),
    }
}

fn describe(data: &libc::seccomp_data) -> String {
    let nr = data.nr as u32;
    if data.arch != AUDIT_ARCH {
        return format!(
            "call {nr} in another architecture's convention ({:#x})",
            data.arch
        );
    }
    if nr & X32_BIT != 0 {
        return format!("x32 call {}", nr & !X32_BIT);
    }
    if i64::from(data.nr) == libc::SYS_io_uring_setup {
        return "io_uring_setup".to_string();
    }
    if let Some((_, name)) = OTHER_PROCESSES
        .iter()
        .find(|(nr, _)| *nr == libc::c_long::from(data.nr))
    {
        return (*name).to_string();
    }
    let family = match data.args[0] as i32 {
        libc::AF_INET => "AF_INET".to_string(),
        libc::AF_INET6 => "AF_INET6".to_string(),
        libc::AF_NETLINK => "AF_NETLINK".to_string(),
        libc::AF_PACKET => "AF_PACKET".to_string(),
        other => format!("family {other}"),
    };
    let kind = match (data.args[1] as i32) & 0xf {
        libc::SOCK_STREAM => "SOCK_STREAM".to_string(),
        libc::SOCK_DGRAM => "SOCK_DGRAM".to_string(),
        libc::SOCK_RAW => "SOCK_RAW".to_string(),
        libc::SOCK_SEQPACKET => "SOCK_SEQPACKET".to_string(),
        other => format!("type {other}"),
    };
    format!("socket({family}, {kind})")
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
const STOP: u32 = libc::SECCOMP_RET_USER_NOTIF;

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

/// The calls that act on another process: trace it, read or write its
/// memory, take one of its descriptors. Through any of them a held
/// process could use the network of one that is not held, such as the
/// runner or the server.
const OTHER_PROCESSES: [(libc::c_long, &str); 4] = [
    (libc::SYS_ptrace, "ptrace"),
    (libc::SYS_process_vm_readv, "process_vm_readv"),
    (libc::SYS_process_vm_writev, "process_vm_writev"),
    (libc::SYS_pidfd_getfd, "pidfd_getfd"),
];

/// Allow every call but these, each stopped for the listener: any call
/// made in another architecture's convention (a 32-bit one, x32),
/// `io_uring_setup`, the [`OTHER_PROCESSES`] calls, and `socket` for any
/// family but `AF_UNIX`.
fn filter() -> Vec<libc::sock_filter> {
    let mut filter = vec![
        stmt(BPF_LD_W_ABS, ARCH),
        jump(BPF_JMP_JEQ_K, AUDIT_ARCH, 1, 0),
        stmt(BPF_RET_K, STOP),
        stmt(BPF_LD_W_ABS, NR),
        jump(BPF_JMP_JGE_K, X32_BIT, 0, 1),
        stmt(BPF_RET_K, STOP),
        jump(BPF_JMP_JEQ_K, libc::SYS_io_uring_setup as u32, 0, 1),
        stmt(BPF_RET_K, STOP),
    ];
    for (nr, _) in OTHER_PROCESSES {
        filter.push(jump(BPF_JMP_JEQ_K, nr as u32, 0, 1));
        filter.push(stmt(BPF_RET_K, STOP));
    }
    filter.extend([
        jump(BPF_JMP_JEQ_K, libc::SYS_socket as u32, 0, 3),
        stmt(BPF_LD_W_ABS, ARG0),
        jump(BPF_JMP_JEQ_K, libc::AF_UNIX as u32, 1, 0),
        stmt(BPF_RET_K, STOP),
        stmt(BPF_RET_K, ALLOW),
    ]);
    filter
}
