//! The mac's hold: `sandbox-exec` with a profile whose every refusal
//! carries a tag naming one start, and one `log stream` per process that
//! reads the kernel's reports of those refusals back and hands each to
//! the start its tag names.
//!
//! The report gives the process's name and pid and the call, with the
//! path for a file but no address for a socket:
//! `network-outbound remote:*:443`, `file-write-create /private/tmp/a`.
//! Repeats of one call come as "1 duplicate report for Sandbox: …".
//! A refusal made before the stream reads is not reported, which is why
//! [`ensure_stream`] waits for it. After a few minutes with no sandbox
//! refusal, macOS also drops the reports of the next 8 refusals by
//! programs that are not Apple's, ours included; an Apple program's are
//! all reported. The refusal still fails the call with `EPERM`.
//! `docs/dev/config_model.md` §"A refused attempt is reported" has the
//! measurements.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{sbpl, Attempt, Limits, Outer, Report};

pub(super) const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// How long `log stream` may take to say it is reading.
const READY_WITHIN: Duration = Duration::from_secs(30);

/// How long after a watch ends its reports are still passed on.
const LATE_REPORTS: Duration = Duration::from_secs(2);

/// What every tag of this process starts with: its pid and when it
/// started, so a later process given the same pid tags differently.
fn tag_prefix() -> &'static str {
    static PREFIX: OnceLock<String> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("datalib-hold:{}-{started}-", std::process::id())
    })
}

enum Route {
    /// Started, not yet watched: its reports wait here.
    Waiting(Vec<Attempt>),
    Watched {
        report: Report,
        until: Option<Instant>,
    },
}

fn routes() -> &'static Mutex<HashMap<String, Route>> {
    static ROUTES: OnceLock<Mutex<HashMap<String, Route>>> = OnceLock::new();
    ROUTES.get_or_init(Default::default)
}

fn prune(routes: &mut HashMap<String, Route>) {
    let now = Instant::now();
    routes.retain(|_, route| !matches!(route, Route::Watched { until: Some(t), .. } if *t < now));
}

fn route(tag: String, attempt: Attempt) {
    let report = {
        let mut routes = routes().lock().unwrap();
        prune(&mut routes);
        match routes.get_mut(&tag) {
            None => return,
            Some(Route::Waiting(waiting)) => {
                waiting.push(attempt);
                return;
            }
            Some(Route::Watched { report, .. }) => report.clone(),
        }
    };
    report(attempt);
}

/// The tag and the attempt in a report's `eventMessage`:
/// `Sandbox: <name>(<pid>) deny(1) <call>`, perhaps after `<n> duplicate
/// report(s) for `, a newline, then the tag.
pub(super) fn parse_report(message: &str) -> Option<(String, Attempt)> {
    let (report, tag) = message.split_once('\n')?;
    let report = match report.split_once(" for Sandbox: ") {
        Some((repeats, rest)) if repeats.contains("duplicate report") => rest,
        _ => report.strip_prefix("Sandbox: ")?,
    };
    let (who, call) = report.split_once(" deny(")?;
    let (_, what) = call.split_once(") ")?;
    let open = who.rfind('(')?;
    let pid = who[open + 1..].strip_suffix(')')?.parse().ok()?;
    Some((
        tag.trim().to_string(),
        Attempt {
            pid,
            program: who[..open].to_string(),
            what: what.to_string(),
        },
    ))
}

struct Stream {
    /// `log stream` runs under a shell that kills it once this closes, so
    /// it ends with this process however this process ends.
    _stdin: ChildStdin,
    child: Child,
    alive: Arc<AtomicBool>,
}

/// Start this process's `log stream` unless it is running, and wait until
/// it reads. It reads only the kernel's messages (`--process 0`), so a
/// program that floods the system log costs it nothing.
fn ensure_stream() -> std::io::Result<()> {
    static STREAM: Mutex<Option<Stream>> = Mutex::new(None);
    let mut stream = STREAM.lock().unwrap();
    if let Some(s) = stream.as_mut() {
        if s.alive.load(Ordering::SeqCst) {
            return Ok(());
        }
        let _ = s.child.kill();
        let _ = s.child.wait();
    }
    let predicate = format!("eventMessage CONTAINS \"{}\"", tag_prefix());
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"/usr/bin/log stream --process 0 --style ndjson --predicate "$0" & p=$!; read _; kill $p"#,
            &predicate,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take().expect("piped above");
    let stdout = child.stdout.take().expect("piped above");
    let alive = Arc::new(AtomicBool::new(true));
    let (ready, reading) = mpsc::channel();
    let still = alive.clone();
    std::thread::Builder::new()
        .name("datalib-sandbox-log".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line.starts_with("Filtering") {
                    let _ = ready.send(());
                    continue;
                }
                let message = serde_json::from_str::<serde_json::Value>(&line)
                    .ok()
                    .and_then(|v| v.get("eventMessage")?.as_str().map(str::to_string));
                if let Some((tag, attempt)) = message.as_deref().and_then(parse_report) {
                    route(tag, attempt);
                }
            }
            still.store(false, Ordering::SeqCst);
        })?;
    if reading.recv_timeout(READY_WITHIN).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(std::io::Error::other(format!(
            "`log stream` did not start reading the sandbox's reports within {} s",
            READY_WITHIN.as_secs()
        )));
    }
    *stream = Some(Stream {
        _stdin: stdin,
        child,
        alive,
    });
    Ok(())
}

/// Where Metal keeps the shaders it compiled for a program that is not in
/// an app bundle. Refused it, a program that uses the GPU still runs, but
/// compiles them all again at each start, which takes seconds.
pub(super) fn metal_cache_dir() -> Option<PathBuf> {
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
    let caches = std::ffi::OsStr::from_bytes(&buf[..len - 1]);
    Some(Path::new(caches).join("com.apple.metal"))
}

pub(super) struct Hold {
    /// Empty once watched.
    tag: String,
    limits: Limits,
}

impl Hold {
    /// Every process is held for its writes, so every process is held.
    pub(super) fn new(limits: &Limits, outer: Outer) -> std::io::Result<Option<Hold>> {
        if outer == Outer::Sandboxed {
            return Ok(None);
        }
        ensure_stream()?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tag = format!("{}{}", tag_prefix(), NEXT.fetch_add(1, Ordering::SeqCst));
        routes()
            .lock()
            .unwrap()
            .insert(tag.clone(), Route::Waiting(Vec::new()));
        Ok(Some(Hold {
            tag,
            limits: limits.clone(),
        }))
    }

    pub(super) fn argv(&self, program: OsString, args: Vec<OsString>) -> (OsString, Vec<OsString>) {
        let profile = sbpl::profile(&self.tag, self.limits.network, Some(&self.limits.writes));
        let mut wrapped = profile.args();
        wrapped.push(program);
        wrapped.extend(args);
        (OsString::from(SANDBOX_EXEC), wrapped)
    }

    pub(super) fn apply(&self, _cmd: &mut std::process::Command) {}

    pub(super) fn watch(mut self, report: Report) -> std::io::Result<Watch> {
        let tag = std::mem::take(&mut self.tag);
        let waiting = {
            let mut routes = routes().lock().unwrap();
            let watched = Route::Watched {
                report: report.clone(),
                until: None,
            };
            match routes.insert(tag.clone(), watched) {
                Some(Route::Waiting(waiting)) => waiting,
                _ => Vec::new(),
            }
        };
        for attempt in waiting {
            report(attempt);
        }
        Ok(Watch { tag })
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if !self.tag.is_empty() {
            routes().lock().unwrap().remove(&self.tag);
        }
    }
}

pub(super) struct Watch {
    tag: String,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut routes = routes().lock().unwrap();
        if let Some(Route::Watched { until, .. }) = routes.get_mut(&self.tag) {
            *until = Some(Instant::now() + LATE_REPORTS);
        }
        prune(&mut routes);
    }
}
