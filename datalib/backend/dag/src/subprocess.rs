//! `StepRun::Subprocess` execution.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::Context;
use process_wrap::tokio::CommandWrap;
#[cfg(unix)]
use process_wrap::tokio::ProcessGroup;
#[cfg(unix)]
use rustix::process::{Pid, Signal};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::events::{Event, EventSink, LogLevel, Stream};
use crate::problems_relay::{self, Relay};
use crate::step::{ArtifactState, FailureKind, StepCtx, StepError, StepOutcome};
use datalib_step_problems::Ended;
use datalib_step_protocol::env::{
    DATALIB_DAG_ATTEMPT, DATALIB_DAG_CHANGED_INPUTS, DATALIB_DAG_DATA_ROOT,
    DATALIB_DAG_FAILED_INPUTS, DATALIB_DAG_INPUTS, DATALIB_DAG_PARAMS, DATALIB_DAG_STEP,
    DATALIB_READS,
};
use datalib_step_protocol::{Covered, Line, Problem};

/// Where a step finds the runner's pipe, named to the child in
/// `datalib_parent_watch::ENV_VAR`. Deliberately not stdin: a step is an
/// arbitrary program, and one that reads stdin expecting `/dev/null`'s
/// immediate end-of-file would block forever on a pipe nobody writes to.
#[cfg(unix)]
const PARENT_PIPE_FD: libc::c_int = 3;

/// The verb `datalib-pipeline compact` sends (`--compact` or `--collect`), to a step whose
/// program takes it: the step gives back disk its store holds and runs
/// nothing else (`step_protocol.md` § Compact and collect). Collecting
/// keeps every commit; compacting also folds away the history nothing
/// reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shrink {
    Collect,
    Compact,
}

impl Shrink {
    /// The verb a compaction or a collection runs its steps with to give
    /// back disk.
    pub fn for_job(kind: datalib_supervisor_store::store::JobKind) -> Option<Shrink> {
        use datalib_supervisor_store::store::JobKind;
        match kind {
            JobKind::Compact => Some(Shrink::Compact),
            JobKind::Collect => Some(Shrink::Collect),
            JobKind::Reset | JobKind::Purge | JobKind::Prepare => None,
        }
    }

    pub fn verb(self) -> datalib_config::Verb {
        match self {
            Shrink::Collect => datalib_config::Verb::Collect,
            Shrink::Compact => datalib_config::Verb::Compact,
        }
    }
}

/// A step's `outcome` line, with each output's path checked.
#[derive(Debug, Default)]
struct WireOutcome {
    outputs: Vec<WireArtifactState>,
    needs_rerun: bool,
    store_bytes: Option<crate::step::StoreBytes>,
    warnings: Vec<String>,
    failure: Option<FailureKind>,
}

#[derive(Debug)]
struct WireArtifactState {
    path: crate::ArtifactPath,
    version: Option<String>,
    rows: Option<u64>,
}

impl WireOutcome {
    fn read(outcome: datalib_step_protocol::Outcome) -> anyhow::Result<WireOutcome> {
        let outputs = outcome
            .outputs
            .into_iter()
            .map(|o| {
                Ok(WireArtifactState {
                    path: crate::ArtifactPath::parse(&o.path)?,
                    version: o.version,
                    rows: o.rows,
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(WireOutcome {
            outputs,
            needs_rerun: outcome.needs_rerun,
            store_bytes: outcome.store_bytes,
            warnings: outcome.warnings,
            failure: outcome.failure,
        })
    }

    fn into_outputs(self, sink: &Arc<dyn EventSink>, step: &str) -> Vec<ArtifactState> {
        let mut out = Vec::with_capacity(self.outputs.len());
        for row in self.outputs {
            match row.version {
                Some(version) => out.push(ArtifactState {
                    path: row.path,
                    version,
                    rows: row.rows,
                }),
                None => sink.emit(&Event::Log {
                    step: step.to_string(),
                    level: LogLevel::Warn,
                    msg: format!(
                        "reported output {:?} with no version; content-hashing it \
                         instead. Steps report a content-derived version per \
                         output — see docs/dev/step_protocol.md",
                        row.path.as_str()
                    ),
                    ts: None,
                    stream: None,
                    target: None,
                    thread: None,
                    fields: None,
                }),
            }
        }
        out
    }
}

/// The variables a step's params name under a key ending in `_env_var`
/// (`key_env_var = "WHATSAPP_KEY"`), at any depth: the step reads a
/// secret from each, so it is handed them.
pub fn env_vars_named_in(params_json: &str) -> Vec<String> {
    fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::Object(map) => {
                for (key, value) in map {
                    match value {
                        serde_json::Value::String(name) if key.ends_with("_env_var") => {
                            out.push(name.clone())
                        }
                        _ => walk(value, out),
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|i| walk(i, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(params_json) {
        walk(&v, &mut out);
    }
    out
}

/// `DATALIB_STEP_SANDBOX`, read once per process; the first read logs a
/// warning when it turns the holds off.
fn holds() -> Result<datalib_step_sandbox::Holds, String> {
    static HOLDS: std::sync::OnceLock<Result<datalib_step_sandbox::Holds, String>> =
        std::sync::OnceLock::new();
    HOLDS
        .get_or_init(|| {
            let holds = datalib_step_sandbox::Holds::from_env();
            if holds == Ok(datalib_step_sandbox::Holds::Off) {
                tracing::warn!("{}", datalib_step_sandbox::Holds::OFF_NOTE);
            }
            holds
        })
        .clone()
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_subprocess(
    argv: &[String],
    env: &BTreeMap<String, String>,
    params: Option<&str>,
    network: datalib_config::Network,
    extra_env: &BTreeMap<String, String>,
    attempt: u32,
    ctx: &StepCtx,
    sink: &Arc<dyn EventSink>,
) -> Result<StepOutcome, StepError> {
    let internal = |e: anyhow::Error| StepError::new(FailureKind::Data, e);

    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| internal(anyhow::anyhow!("empty argv")))?;
    let inputs: Vec<&str> = ctx.inputs.iter().map(|a| a.as_str()).collect();
    let changed: Vec<&str> = ctx.changed_inputs.iter().map(|a| a.as_str()).collect();
    let failed: Vec<&str> = ctx.failed_inputs.iter().map(|a| a.as_str()).collect();
    // A relative path with a `/` in it (a package's program) is relative
    // to the data root, the child's working directory; joined here so it
    // does not depend on how the platform resolves one.
    let program = if prog.contains('/') && Path::new(prog).is_relative() {
        ctx.data_root.join(prog).into_os_string()
    } else {
        prog.into()
    };
    let outer = datalib_step_sandbox::Outer::from_env();
    let holds = holds().map_err(|e| internal(anyhow::anyhow!(e)))?;
    let hold =
        tokio::task::spawn_blocking(move || datalib_step_sandbox::Hold::new(network, outer, holds))
            .await
            .context("start the step's sandbox")
            .and_then(|held| held.context("start the step's sandbox"))
            .map_err(internal)?;
    let (program, args) = hold.argv(program, args);
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    hold.apply(cmd.as_std_mut());
    // Before the run's and the step's own `env`, so either may turn it back on.
    #[cfg(target_os = "macos")]
    cmd.env(datalib_env::MALLOC_LARGE_CACHE, "0");
    match params {
        Some(json) => cmd.env(DATALIB_DAG_PARAMS, json),
        // Unset for a step with no params, even if the runner's own
        // environment carries one.
        None => cmd.env_remove(DATALIB_DAG_PARAMS),
    };
    cmd.env(DATALIB_DAG_STEP, &ctx.step_id)
        .env(DATALIB_DAG_ATTEMPT, attempt.to_string())
        .env(DATALIB_DAG_DATA_ROOT, &ctx.data_root)
        .env(DATALIB_DAG_INPUTS, inputs.join("\n"))
        .env(DATALIB_DAG_CHANGED_INPUTS, changed.join("\n"))
        .env(DATALIB_DAG_FAILED_INPUTS, failed.join("\n"))
        .env(
            DATALIB_READS,
            serde_json::to_string(&ctx.reads).expect("a string map is JSON"),
        )
        // Run-wide env from the runner (PATH with binary_dir
        // prepended, the pinned DATALIB_DAG_NOW, …); the step's
        // own `env:` entries win on key collision.
        .envs(extra_env)
        .envs(env)
        .current_dir(&ctx.data_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // If the runner dies (or a step future is dropped), don't
        // leave an orphaned download running.
        .kill_on_drop(true);
    let named = params.map(env_vars_named_in).unwrap_or_default();
    datalib_env::inherit_only(cmd.as_std_mut(), datalib_env::Child::Step, &named);

    #[cfg(unix)]
    let mut child = {
        // Every step is handed the runner's pipe, and reading EOF on it is
        // how a step notices a runner that died without running any code — a
        // SIGKILL, an abort, the OOM killer — the one case `kill_children`
        // cannot reach. A step that wants that watches the descriptor named
        // by `DATALIB_PARENT_PIPE` (`datalib_parent_watch::exit_with_parent`
        // does it in one call); a step that ignores it just carries one extra
        // open descriptor, which costs nothing.
        //
        // Not on stdin, though `Stdio::piped()` is how the pipe gets made: a
        // step is an arbitrary program, and one that reads stdin expecting
        // the immediate end-of-file `/dev/null` gives would block forever on
        // a pipe nobody writes to. The child moves the pipe to
        // `PARENT_PIPE_FD` and restores `/dev/null` on stdin before exec, so
        // a step that reads stdin sees exactly what it always did.
        //
        // The write end stays on the child handle: take it and the step reads
        // EOF at once and exits, believing the runner is already gone.
        cmd.env(datalib_parent_watch::ENV_VAR, PARENT_PIPE_FD.to_string())
            .stdin(Stdio::piped());
        let devnull = std::ffi::CString::new("/dev/null").expect("no interior nul");
        // Safety: only async-signal-safe calls may run between fork and exec.
        // `dup2`, `open` and `close` are; the `CString` is allocated above,
        // before the fork, and only its pointer is read here.
        unsafe {
            cmd.as_std_mut().pre_exec(move || {
                if libc::dup2(0, PARENT_PIPE_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let null = libc::open(devnull.as_ptr(), libc::O_RDONLY);
                if null < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(null, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if null != 0 {
                    libc::close(null);
                }
                Ok(())
            });
        }
        // Its own process group, so a signal aimed at the step reaches what
        // the step spawned. A step is often a wrapper around something else
        // — a download runs `latchkey curl` under node — and a `kill(pid)` the step
        // does not forward leaves that grandchild running after the runner
        // is gone. The cost is that a terminal's Ctrl-C does not reach
        // steps directly, which changes nothing: `interrupt_children` is
        // how the runner forwards it.
        //
        // `ProcessGroup::leader()` makes the step its group's leader, so the
        // group's id *is* the step's pid — which is what lets
        // `signal_children` reach a whole step from a pid alone. Its child
        // wrapper also reaps the rest of the group after the step exits,
        // which a bare `setpgid` does not.
        CommandWrap::from(cmd)
            .wrap(ProcessGroup::leader())
            .spawn()
            .with_context(|| format!("spawn {prog:?}"))
            .map_err(internal)?
    };
    // Windows: a Job Object instead of a process group and a parent pipe
    // (`crate::job`). The step starts suspended, so nothing of it runs
    // before it is in the job; stdin is the null device, as on Unix.
    #[cfg(windows)]
    let (mut child, job) = {
        cmd.stdin(Stdio::null())
            .creation_flags(crate::job::CREATE_SUSPENDED);
        let mut child = CommandWrap::from(cmd)
            .spawn()
            .with_context(|| format!("spawn {prog:?}"))
            .map_err(internal)?;
        let held = match (child.process_handle(), child.id()) {
            (Some(handle), Some(pid)) => crate::job::Job::hold(handle, pid),
            _ => Err(std::io::Error::other(
                "the started step has no process handle",
            )),
        };
        match held {
            Ok(job) => (child, std::sync::Arc::new(job)),
            Err(e) => {
                let _ = child.start_kill();
                return Err(internal(
                    anyhow::Error::new(e).context(format!("hold {prog:?} in a job object")),
                ));
            }
        }
    };
    let report = crate::network_attempts::record(
        ctx.data_root.clone(),
        ctx.step_id.clone(),
        crate::problems_relay::run_now(extra_env),
        sink.clone(),
    );
    // Dropped when this function returns, once the step has exited.
    let _watch = match hold.watch(report) {
        Ok(watch) => Some(watch),
        Err(e) => {
            sink.emit(&Event::Log {
                step: ctx.step_id.clone(),
                level: LogLevel::Error,
                msg: format!(
                    "cannot watch the step's sandbox, so what it refuses goes unreported: {e}"
                ),
                ts: None,
                stream: None,
                target: Some("datalib_dag::subprocess".into()),
                thread: None,
                fields: None,
            });
            None
        }
    };
    #[cfg(unix)]
    let target = Target;
    #[cfg(windows)]
    let target = job;
    let _pid_guard = child
        .id()
        .map(|pid| RegisteredChild::new(pid, target.clone()));
    let memory = child
        .id()
        .map(|pid| crate::memory::MemoryWatch::start(pid, &ctx.step_id, sink));
    // Aborted once the step has exited and its pipes have closed. Not at
    // the exit alone: a child the step left behind is still in the group,
    // holding stderr, and the drain below waits on it. While any member is
    // alive the group's id cannot be reused, so a signal reaches only them.
    let stop_task = child.id().map(|pid| {
        let mut stop = ctx.stop.clone();
        let target = target.clone();
        tokio::spawn(async move {
            stop.requested().await;
            for (after, rung) in stop_ladder(stop.grace) {
                tokio::time::sleep(after).await;
                stop_step(pid, &target, rung);
            }
        })
    });

    let stdout = child.stdout().take().expect("stdout piped");
    let stderr = child.stderr().take().expect("stderr piped");

    // Drain stderr concurrently: every line is forwarded onto the
    // event stream (so child chatter — tracing output, a tool's noise — is
    // captured somewhere instead of discarded), and a short tail is
    // kept for the error message on failure. stderr is where commands
    // put ordinary progress chatter, so the default level is `info`;
    // structured tracing lines (JSON with a `level` field) keep their
    // own severity.
    let stderr_sink = sink.clone();
    let stderr_step = ctx.step_id.clone();
    let stderr_task = tokio::spawn(async move {
        let mut tail = ErrorTail::default();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let event = unwrap_line(&stderr_step, Stream::Stderr, &line);
            tail.consider(&event, &line);
            stderr_sink.emit(&event);
        }
        tail.join()
    });

    let mut outcome: Option<WireOutcome> = None;
    let mut needs_files = Vec::new();
    let mut relay = Relay::new(ctx.data_root.clone(), &ctx.step_id, extra_env, sink.clone());
    let mut lines = BufReader::new(stdout).lines();
    loop {
        // `next_line` is cancel safe, so a lull can write what is waiting
        // without losing the line being read.
        let next = if relay.has_pending() {
            match tokio::time::timeout(problems_relay::FLUSH_AFTER, lines.next_line()).await {
                Ok(next) => next,
                Err(_) => {
                    relay.flush().await;
                    continue;
                }
            }
        } else {
            lines.next_line().await
        };
        let Some(line) = next.map_err(|e| internal(e.into()))? else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        match read_stdout_line(&ctx.step_id, &line) {
            StdoutLine::Outcome(w) => outcome = Some(w),
            StdoutLine::MalformedOutcome(e) => {
                relay.finish(None).await;
                return Err(internal(anyhow::anyhow!(
                    "step {}: malformed outcome line {line:?}: {e}",
                    ctx.step_id
                )));
            }
            StdoutLine::Problem(p) => relay.take_problem(p).await,
            StdoutLine::NeedsFile(file) => {
                sink.emit(&Event::from_step(
                    &ctx.step_id,
                    datalib_step_protocol::Event::NeedsFile(file.clone()),
                ));
                needs_files.push(file);
            }
            StdoutLine::Covered(c) => relay.take_covered(c),
            // A checkpoint goes to the scheduler, not to the event stream:
            // it is the one event that changes what the runner does next,
            // and the scheduler emits it once it has recorded it, as it
            // does an in-process step's seal. Forwarded here too, each
            // seal would be on the stream twice.
            StdoutLine::Event(Event::Checkpoint { version, rows, .. }) => match rows {
                Some(n) => ctx.checkpoint_rows(&version, n),
                None => ctx.checkpoint(&version),
            },
            StdoutLine::Event(ev) => {
                match &ev {
                    // A capability is only ever claimed: an event that
                    // carries just a `version` leaves streaming as it was.
                    Event::Capabilities {
                        streams_output: true,
                        ..
                    } => ctx.declare_streams_output(true),
                    // Charted as the step's own series, and counted
                    // against the queue the runner keeps for it.
                    Event::Metric {
                        name,
                        labels,
                        value,
                        ..
                    } if name == datalib_metrics::READ => {
                        if let Some(from) = labels.get("from") {
                            ctx.read_from(from, (*value).max(0) as u64);
                        }
                    }
                    _ => {}
                }
                sink.emit(&ev)
            }
        }
    }

    let lifetime_peak = match child.id() {
        Some(pid) if memory.is_some() => {
            tokio::task::spawn_blocking(move || crate::memory::lifetime_peak_after_exit(pid))
                .await
                .ok()
                .flatten()
        }
        _ => None,
    };
    let status = child
        .wait()
        .await
        .context("wait for subprocess")
        .map_err(internal)?;
    if let Some(memory) = memory {
        memory.finish(lifetime_peak);
    }
    let stderr_tail = stderr_task.await.unwrap_or_default();
    if let Some(t) = stop_task {
        t.abort();
    }
    relay
        .finish(Some(if status.success() {
            Ended::Succeeded
        } else {
            Ended::Short
        }))
        .await;

    if status.success() {
        let w = outcome.unwrap_or_default();
        Ok(StepOutcome {
            needs_rerun: w.needs_rerun,
            store_bytes: w.store_bytes,
            warnings: w.warnings.clone(),
            needs_files,
            outputs: w.into_outputs(sink, &ctx.step_id),
            exit: Some(status.into()),
        })
    } else {
        let w = outcome.unwrap_or_default();
        // One that ignored its SIGINT and was killed says nothing, but it
        // still ended because the runner stopped it.
        let asked = if ctx.stop.is_requested() {
            FailureKind::Cancelled
        } else {
            FailureKind::Data
        };
        let failure = w.failure.unwrap_or(asked);
        let outputs = w.into_outputs(sink, &ctx.step_id);
        // A stop is the whole reason a stopped step ended; what it wrote
        // before is in the run store, and beside the stop it reads as a cause.
        let message = if failure == FailureKind::Cancelled {
            format!("step {} stopped when asked to", ctx.step_id)
        } else if stderr_tail.is_empty() {
            format!("step {} exited with {status}", ctx.step_id)
        } else {
            format!("step {} exited with {status}: {stderr_tail}", ctx.step_id)
        };
        Err(StepError::new(failure, anyhow::anyhow!(message))
            .with_outputs(outputs)
            .with_exit(status.into()))
    }
}

/// The part of a step's stderr that belongs in its error message. Every
/// line is already in the run store; the message is what a person reads
/// on the Manage row's hover, so it keeps only what they could not guess
/// from "it failed", and says the cause first: the last unbroken run of
/// panic or error lines. After it come the warnings, plain lines and
/// earlier errors around it, in order. A structured line below `warn` —
/// the bulk of a tracing stream — is dropped, and so are a panic's
/// backtrace and the per-record `problems_recorded` summary, which says
/// what happened to records rather than why the step ended.
#[derive(Default)]
struct ErrorTail {
    /// Each kept line is numbered, so an earlier cause can rejoin the
    /// context in its place.
    seen: u64,
    cause: Vec<(u64, String)>,
    context: Vec<(u64, String)>,
    cause_open: bool,
    in_panic: bool,
    in_backtrace: bool,
}

impl ErrorTail {
    const KEEP: usize = 8;

    fn consider(&mut self, event: &Event, raw: &str) {
        let Event::Log {
            level, msg, fields, ..
        } = event
        else {
            return;
        };
        let structured = msg != raw;
        if structured {
            self.in_panic = false;
            self.in_backtrace = false;
        }
        let about_records = fields
            .as_ref()
            .and_then(|f| f.get("event"))
            .and_then(|e| e.as_str())
            == Some("problems_recorded");
        let backtrace_hint = msg.starts_with("note: ") && msg.contains("RUST_BACKTRACE");
        if msg.trim().is_empty() || backtrace_hint || about_records {
            return;
        }
        if !structured {
            if msg == "stack backtrace:" {
                self.in_panic = false;
                self.in_backtrace = true;
            }
            // Every frame line is indented; the first line that is not
            // ends the backtrace.
            if self.in_backtrace && (msg == "stack backtrace:" || msg.starts_with(' ')) {
                return;
            }
            self.in_backtrace = false;
            if msg.starts_with("thread '") && msg.contains(" panicked at ") {
                self.in_panic = true;
            }
        }
        let is_cause = self.in_panic || (structured && *level == LogLevel::Error);
        if !is_cause {
            self.cause_open = false;
        }
        if structured && !matches!(level, LogLevel::Warn | LogLevel::Error) {
            return;
        }
        self.seen += 1;
        let line = (self.seen, msg.clone());
        if !is_cause {
            Self::push(&mut self.context, line);
            return;
        }
        if !self.cause_open {
            self.cause_open = true;
            self.context.append(&mut self.cause);
            self.context.sort_by_key(|(n, _)| *n);
            Self::trim(&mut self.context);
        }
        Self::push(&mut self.cause, line);
    }

    fn push(lines: &mut Vec<(u64, String)>, line: (u64, String)) {
        lines.push(line);
        Self::trim(lines);
    }

    fn trim(lines: &mut Vec<(u64, String)>) {
        let over = lines.len().saturating_sub(Self::KEEP);
        lines.drain(..over);
    }

    fn join(&self) -> String {
        self.cause
            .iter()
            .chain(&self.context)
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Keys of tracing-subscriber's JSON envelope that become columns of the
/// event rather than entries in `fields`. Everything else the envelope
/// carries — `filename`, `line_number`, `spans` — stays in `fields`.
const ENVELOPE_LIFTED: &[&str] = &[
    "timestamp",
    "level",
    "target",
    "threadId",
    "threadName",
    "fields",
];

/// A forwarded line from either pipe. Structured tracing output is
/// unwrapped ([`parse_envelope`]) so nothing downstream parses an
/// envelope out of a string; everything else — progress bars, plain
/// chatter — is the line itself at `info`.
fn unwrap_line(step: &str, stream: Stream, line: &str) -> Event {
    match parse_envelope(line) {
        Some(e) => Event::Log {
            step: step.to_string(),
            level: e.level,
            msg: e.msg,
            ts: e.ts,
            stream: Some(stream),
            target: e.target,
            thread: e.thread,
            fields: e.fields,
        },
        None => Event::Log {
            step: step.to_string(),
            level: LogLevel::Info,
            msg: line.to_string(),
            ts: None,
            stream: Some(stream),
            target: None,
            thread: None,
            fields: None,
        },
    }
}

/// One line of structured tracing output taken apart: its message,
/// severity, target, thread and timestamp, and the rest of what it
/// carried as `fields`. The gateway reads an applet's stderr with it too.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub level: LogLevel,
    pub msg: String,
    pub ts: Option<String>,
    pub target: Option<String>,
    pub thread: Option<String>,
    pub fields: Option<serde_json::Map<String, serde_json::Value>>,
}

/// `None` for a line that is not a JSON object with a `level` —
/// tracing-subscriber's JSON format, or a Python step's logging.
pub fn parse_envelope(line: &str) -> Option<Envelope> {
    let Ok(serde_json::Value::Object(mut env)) = serde_json::from_str::<serde_json::Value>(line)
    else {
        return None;
    };
    let level_word = env.get("level").and_then(|l| l.as_str())?;
    // tracing-subscriber spells the level in capitals; `warning` is
    // what a Python step's logging module writes.
    let level = match level_word.to_ascii_lowercase().as_str() {
        "warning" => LogLevel::Warn,
        word => LogLevel::parse(word).unwrap_or(LogLevel::Info),
    };
    let string_at = |key: &str| env.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let ts = string_at("timestamp");
    let target = string_at("target");
    // The name when the subscriber recorded one ("tokio-runtime-worker",
    // "run-store"), else the id ("ThreadId(7)").
    let thread = string_at("threadName").or_else(|| string_at("threadId"));
    let mut fields = match env.remove("fields") {
        Some(serde_json::Value::Object(f)) => f,
        _ => serde_json::Map::new(),
    };
    // `message` is the ordinary case; `event` is what the providers use
    // for their structured "this happened" records, which have no prose
    // at all — the event name is the sentence.
    let msg = ["message", "event"]
        .iter()
        .find_map(|k| {
            fields
                .remove(*k)
                .and_then(|v| v.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| line.to_string());
    // A line bridged from the `log` crate carries `log.file`,
    // `log.line`, `log.module_path` and `log.target` beside the
    // envelope's own `filename`, `line_number` and `target`.
    fields.retain(|k, _| !k.starts_with("log."));
    for (k, v) in env {
        if !ENVELOPE_LIFTED.contains(&k.as_str()) {
            fields.entry(k).or_insert(v);
        }
    }
    Some(Envelope {
        level,
        msg,
        ts,
        target,
        thread,
        fields: (!fields.is_empty()).then_some(fields),
    })
}

/// What the runner does with one line of a step's stdout.
#[derive(Debug)]
enum StdoutLine {
    /// For the event stream, with the step's real id.
    Event(Event),
    Problem(Problem),
    Covered(Covered),
    Outcome(WireOutcome),
    /// An `outcome` line that does not read, which fails the step.
    MalformedOutcome(String),
    NeedsFile(datalib_step_protocol::NeededFile),
}

/// A line that names no event, or one that does not read as the event
/// it names, is kept as a log line. A `problem`, `covered` or `needs_file`
/// line that does not read is said at `error`, since what it reported is
/// lost.
fn read_stdout_line(step: &str, line: &str) -> StdoutLine {
    match datalib_step_protocol::read_line(line) {
        Ok(Line::Event {
            event: datalib_step_protocol::Event::NeedsFile(file),
            ..
        }) => StdoutLine::NeedsFile(file),
        Ok(Line::Event { event, .. }) => StdoutLine::Event(Event::from_step(step, event)),
        Ok(Line::Problem(p)) => StdoutLine::Problem(p),
        Ok(Line::Covered(c)) => StdoutLine::Covered(c),
        Ok(Line::Outcome(o)) => match WireOutcome::read(o) {
            Ok(w) => StdoutLine::Outcome(w),
            Err(e) => StdoutLine::MalformedOutcome(e.to_string()),
        },
        Ok(Line::Text) => StdoutLine::Event(unwrap_line(step, Stream::Stdout, line)),
        Err(m) => match m.event.as_str() {
            "outcome" => StdoutLine::MalformedOutcome(m.error),
            "problem" | "covered" | "needs_file" => StdoutLine::Event(Event::Log {
                step: step.to_string(),
                level: LogLevel::Error,
                msg: format!(
                    "a {} line that does not read ({}): {line}",
                    m.event, m.error
                ),
                ts: None,
                stream: Some(Stream::Stdout),
                target: Some("datalib_dag::problems_relay".into()),
                thread: None,
                fields: None,
            }),
            _ => StdoutLine::Event(unwrap_line(step, Stream::Stdout, line)),
        },
    }
}

// ── Child registry + signal forwarding ───────────────────────────────

/// What reaches a running step and everything it started: on Unix its
/// process group, whose id is the step's pid, so nothing more is kept;
/// on Windows its Job Object.
#[cfg(unix)]
#[derive(Clone)]
struct Target;
#[cfg(windows)]
type Target = std::sync::Arc<crate::job::Job>;

static CHILD_PIDS: std::sync::Mutex<Option<std::collections::HashMap<u32, Target>>> =
    std::sync::Mutex::new(None);

struct RegisteredChild(u32);

impl RegisteredChild {
    fn new(pid: u32, target: Target) -> Self {
        CHILD_PIDS
            .lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(pid, target);
        Self(pid)
    }
}

impl Drop for RegisteredChild {
    fn drop(&mut self) {
        if let Some(set) = CHILD_PIDS.lock().unwrap().as_mut() {
            set.remove(&self.0);
        }
    }
}

/// How hard a stopped step is asked to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rung {
    /// SIGINT on Unix, so it stops at its next consistent point
    /// (`step_protocol.md` § Signals). Windows has no way to ask a process
    /// with no console, so there the step's job is ended at once.
    Interrupt,
    /// SIGKILL, or ending the job.
    Kill,
}

/// SIGINT every running step and what it spawned, so each exits
/// `stopped`; on Windows, end each one's job.
pub fn interrupt_children() {
    signal_children(Rung::Interrupt);
}

/// SIGKILL every running step and what it spawned. For the exits
/// `std::process::exit` takes, where no `kill_on_drop` runs: a step that
/// ignored its SIGINT must not outlive the runner, holding its store
/// open.
///
/// A runner that is itself SIGKILLed never reaches this. What covers
/// that is the other end: each step holds a pipe from the runner and
/// stops itself when it reads EOF (on Windows, the closed job handle
/// ends it), so this is the tidy path rather than the only one.
pub fn kill_children() {
    signal_children(Rung::Kill);
}

fn signal_children(rung: Rung) {
    let targets: Vec<(u32, Target)> = CHILD_PIDS
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.iter().map(|(pid, t)| (*pid, t.clone())).collect())
        .unwrap_or_default();
    for (pid, target) in targets {
        stop_step(pid, &target, rung);
    }
}

/// What a stopped step is sent, and how long after the previous rung:
/// SIGINT at once, so it stops at its next consistent point
/// (`step_protocol.md` § Signals), and SIGKILL once `grace` has passed,
/// for one that ignored it. Both to the group, so what the step spawned
/// goes too.
fn stop_ladder(grace: std::time::Duration) -> [(std::time::Duration, Rung); 2] {
    [
        (std::time::Duration::ZERO, Rung::Interrupt),
        (grace, Rung::Kill),
    ]
}

#[cfg(unix)]
fn stop_step(pid: u32, _target: &Target, rung: Rung) {
    let signal = match rung {
        Rung::Interrupt => Signal::INT,
        Rung::Kill => Signal::KILL,
    };
    signal_group(pid, signal);
}

#[cfg(windows)]
fn stop_step(_pid: u32, job: &Target, _rung: Rung) {
    job.end();
}

/// The step's process *group*, not the step: `spawn` gives each one a
/// group of its own, so its id is the step's pid and this reaches
/// whatever the step spawned as well as the step.
#[cfg(unix)]
fn signal_group(pid: u32, signal: Signal) {
    // A group that has just exited answers ESRCH, which says nothing new.
    if let Some(group) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
        let _ = rustix::process::kill_process_group(group, signal);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::graph::Graph;
    use crate::scheduler::Runner;
    use crate::step::{StepRun, StepSpec};
    use datalib_config::Verb;
    use datalib_supervisor_store::run_state::RunState;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Event>>);
    impl EventSink for Recorder {
        fn emit(&self, event: &Event) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    fn sh(script: &str) -> StepRun {
        StepRun::Subprocess {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: BTreeMap::new(),
            params: None,
            network: datalib_config::Network::Any,
        }
    }

    #[derive(Clone, Default)]
    struct Printed(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Printed {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn json(event: &Event) -> serde_json::Value {
        serde_json::to_value(event).unwrap()
    }

    /// Everything a step can print through `datalib_step_protocol`
    /// reaches the runner as what it says, filed under the step's real
    /// id, and none of it as a plain log line.
    #[test]
    fn every_line_the_protocol_crate_prints_reaches_the_runner_as_itself() {
        use datalib_step_protocol as wire;
        let printed = Printed::default();
        let out = wire::Emitter::to_writer("whatever the step says", printed.clone());
        out.metric("rows_upserted_total", &[("table", "messages")], 1234)
            .unwrap();
        out.metric("queued", &[], 17).unwrap();
        out.progress_length(Some(42)).unwrap();
        out.progress_length(None).unwrap();
        out.progress_inc(1).unwrap();
        out.progress_message("page 3").unwrap();
        out.log(wire::LogLevel::Warn, "careful").unwrap();
        let fields = serde_json::json!({"page": 3}).as_object().unwrap().clone();
        out.event(&wire::Event::Log {
            level: wire::LogLevel::Trace,
            msg: "hello".into(),
            ts: Some("2364-04-11T10:00:00+01:00".into()),
            target: Some("me::fetch".into()),
            thread: Some("worker".into()),
            fields: Some(fields.clone()),
        })
        .unwrap();
        out.hint("sign in again").unwrap();
        out.checkpoint("v1", Some(3)).unwrap();
        out.checkpoint("v2", None).unwrap();
        out.capabilities(true, None).unwrap();
        out.capabilities(false, Some("ae2d52f0".into())).unwrap();
        let problem = wire::Problem {
            sample: "HTTP 404".into(),
            ..wire::Problem::new(
                wire::problems::Stage::Fetch,
                wire::problems::ScopeKind::Entity,
                "messages:1",
                wire::problems::Outcome::Dropped,
                wire::problems::Reason::FetchFailed,
            )
        };
        out.problem(&problem).unwrap();
        let needed = wire::NeededFile {
            from: wire::FileSource::Huggingface,
            repo: "o/m".into(),
            revision: "6ea3e3a309d12a4779cfda98b8c19800d2d5da71".into(),
            file: "m.gguf".into(),
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
        };
        out.needs_file(&needed).unwrap();
        let covered = [
            wire::Covered::All,
            wire::Covered::Listings,
            wire::Covered::Records {
                table: "messages".into(),
                all_but: Some(vec!["2".into()]),
                only: None,
            },
            wire::Covered::Files {
                under: "notes".into(),
                all_but: None,
            },
        ];
        for c in &covered {
            out.covered(c).unwrap();
        }
        out.outcome(&wire::Outcome {
            outputs: vec![
                wire::Output {
                    rows: Some(5),
                    ..wire::Output::versioned("g/out", "v3")
                },
                wire::Output {
                    path: "g/out".into(),
                    version: None,
                    rows: None,
                },
            ],
            needs_rerun: true,
            store_bytes: Some(wire::StoreBytes {
                before: 10,
                after: 4,
            }),
            warnings: vec!["`x` does nothing".into()],
            failure: Some(FailureKind::Incomplete),
        })
        .unwrap();

        let text = String::from_utf8(printed.0.lock().unwrap().clone()).unwrap();
        let mut read = text.lines().map(|l| read_stdout_line("g/out", l));
        let step = || "g/out".to_string();
        let log =
            |level, msg: &str, ts: Option<&str>, target: Option<&str>, thread, fields| Event::Log {
                step: step(),
                level,
                msg: msg.into(),
                ts: ts.map(str::to_string),
                stream: None,
                target: target.map(str::to_string),
                thread,
                fields,
            };
        let events = [
            Event::Metric {
                step: step(),
                name: "rows_upserted_total".into(),
                labels: BTreeMap::from([("table".into(), "messages".into())]),
                value: 1234,
            },
            Event::Metric {
                step: step(),
                name: "queued".into(),
                labels: BTreeMap::new(),
                value: 17,
            },
            Event::ProgressLength {
                step: step(),
                total: Some(42),
            },
            Event::ProgressLength {
                step: step(),
                total: None,
            },
            Event::ProgressInc {
                step: step(),
                delta: 1,
            },
            Event::ProgressMessage {
                step: step(),
                msg: "page 3".into(),
            },
            log(LogLevel::Warn, "careful", None, None, None, None),
            log(
                LogLevel::Trace,
                "hello",
                Some("2364-04-11T10:00:00+01:00"),
                Some("me::fetch"),
                Some("worker".into()),
                Some(fields),
            ),
            Event::Hint {
                step: step(),
                msg: "sign in again".into(),
            },
            Event::Checkpoint {
                step: step(),
                version: "v1".into(),
                rows: Some(3),
            },
            Event::Checkpoint {
                step: step(),
                version: "v2".into(),
                rows: None,
            },
            Event::Capabilities {
                step: step(),
                streams_output: true,
                version: None,
            },
            Event::Capabilities {
                step: step(),
                streams_output: false,
                version: Some("ae2d52f0".into()),
            },
        ];
        for want in &events {
            match read.next() {
                Some(StdoutLine::Event(got)) => assert_eq!(json(&got), json(want)),
                other => panic!("wanted {want:?}, read {other:?}"),
            }
        }
        match read.next() {
            Some(StdoutLine::Problem(got)) => assert_eq!(got, problem),
            other => panic!("wanted the problem, read {other:?}"),
        }
        match read.next() {
            Some(StdoutLine::NeedsFile(got)) => assert_eq!(got, needed),
            other => panic!("wanted the needed file, read {other:?}"),
        }
        for want in covered {
            match read.next() {
                Some(StdoutLine::Covered(got)) => assert_eq!(got, want),
                other => panic!("wanted {want:?}, read {other:?}"),
            }
        }
        match read.next() {
            Some(StdoutLine::Outcome(w)) => {
                assert!(w.needs_rerun);
                assert_eq!(w.store_bytes.map(|b| (b.before, b.after)), Some((10, 4)));
                assert_eq!(w.warnings, ["`x` does nothing"]);
                assert_eq!(w.failure, Some(FailureKind::Incomplete));
                let outputs: Vec<_> = w
                    .outputs
                    .iter()
                    .map(|o| (o.path.as_str().to_string(), o.version.clone(), o.rows))
                    .collect();
                assert_eq!(
                    outputs,
                    [
                        ("g/out".to_string(), Some("v3".to_string()), Some(5)),
                        ("g/out".to_string(), None, None),
                    ]
                );
            }
            other => panic!("wanted the outcome, read {other:?}"),
        }
        assert!(read.next().is_none());
    }

    /// A line that is not one a step may print is kept as a log line:
    /// plain text, an event the protocol does not have (the runner's own
    /// reports of a step among them), and a known event that does not
    /// read. An outcome that does not read, a bad output path included,
    /// fails the step.
    #[test]
    fn a_line_a_step_may_not_print_is_kept_as_its_text() {
        for line in [
            "plain chatter",
            r#"{"event":"no_such_event","step":"s"}"#,
            r#"{"event":"step_finish","step":"s","status":"succeeded"}"#,
            r#"{"event":"progress_inc","delta":1}"#,
        ] {
            match read_stdout_line("g/out", line) {
                StdoutLine::Event(Event::Log {
                    level: LogLevel::Info,
                    msg,
                    stream: Some(Stream::Stdout),
                    ..
                }) => assert_eq!(msg, line),
                other => panic!("{line}: {other:?}"),
            }
        }
        match read_stdout_line("g/out", r#"{"event":"problem","stage":"fetch"}"#) {
            StdoutLine::Event(Event::Log {
                level: LogLevel::Error,
                msg,
                ..
            }) => assert!(
                msg.starts_with("a problem line that does not read"),
                "{msg}"
            ),
            other => panic!("{other:?}"),
        }
        for line in [
            r#"{"event":"outcome","failure":"bored"}"#,
            r#"{"event":"outcome","outputs":[{"path":"a/../b","version":"v"}]}"#,
        ] {
            assert!(
                matches!(
                    read_stdout_line("g/out", line),
                    StdoutLine::MalformedOutcome(_)
                ),
                "{line}"
            );
        }
    }

    /// Whether a pid still names a live process. Signal 0 checks without
    /// sending anything.
    #[cfg(unix)]
    fn alive(pid: libc::pid_t) -> bool {
        Pid::from_raw(pid).is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }

    /// Wait for what the next assertion is about, so a hang names what
    /// never arrived instead of timing out silently.
    #[cfg(unix)]
    async fn until(what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if ready() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Every step gets `/dev/null` on stdin and the runner's pipe on fd
    /// 3. Both halves matter.
    ///
    /// Stdin, because a step is an arbitrary program: one that reads it
    /// expecting the immediate end-of-file `/dev/null` gives would block
    /// forever on a pipe nobody writes to, and a hung step holding its
    /// store open is worse than the orphan the pipe prevents. The `cat`
    /// is that assertion — if stdin were the pipe it never returns, the
    /// step never finishes, and this times out rather than failing on the
    /// recorded line.
    ///
    /// Fd 3, because that is what `datalib_parent_watch` is pointed at,
    /// and it refuses to start if the variable names something that is
    /// not a pipe — so the number and the descriptor have to agree.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_step_gets_dev_null_on_stdin_and_the_parent_pipe_beside_it() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "g/out",
            sh(r#"
                out="$DATALIB_DAG_DATA_ROOT/g/out"
                mkdir -p "$out"
                cat > /dev/null
                if [ -p /dev/fd/0 ]; then stdin=pipe; else stdin=not-a-pipe; fi
                if [ -p /dev/fd/3 ]; then watch=pipe; else watch=no-pipe; fi
                echo "$stdin $watch ${DATALIB_PARENT_PIPE:-unset}" > "$out/fds"
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let data_root = root.path().to_path_buf();
        Runner::new(data_root).run(&g).await.expect("the run");

        assert_eq!(
            std::fs::read_to_string(root.path().join("g/out/fds"))
                .expect("the step wrote what it saw")
                .trim(),
            "not-a-pipe pipe 3",
        );
    }

    async fn problem_keys(root: &Path) -> Vec<String> {
        datalib_step_problems::read(&datalib_step_problems::file_of(root, "g/out"))
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.scope_key)
            .collect()
    }

    async fn run_sh(root: &Path, script: &str) {
        let g = Graph::build(vec![StepSpec::new("g/out", sh(script))]).unwrap();
        let _ = Runner::new(root.to_path_buf()).run(&g).await;
    }

    /// A step that sends `problem` and `covered` lines gets its
    /// `problems.sqlite` written by the runner: a run that succeeds and
    /// covered everything leaves exactly what it found; a run that failed
    /// takes nothing away; a step that sends no problem line is left alone.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_runner_keeps_the_problems_a_step_sends() {
        let root = tempfile::tempdir().unwrap();
        let p = |key: &str| {
            format!(
                r#"echo '{{"event":"problem","stage":"fetch","scope_kind":"entity","scope_key":"{key}","severity":"warning","outcome":"dropped","reason":"fetch_failed","sample":"404"}}'"#
            )
        };
        let all = r#"echo '{"event":"covered","kind":"all"}'"#;
        run_sh(root.path(), &format!("{}\n{}\n{all}", p("t:1"), p("t:2"))).await;
        assert_eq!(problem_keys(root.path()).await, ["t:1", "t:2"]);

        run_sh(root.path(), &format!("{}\n{all}", p("t:2"))).await;
        assert_eq!(problem_keys(root.path()).await, ["t:2"]);

        run_sh(root.path(), &format!("{all}\nexit 1")).await;
        assert_eq!(problem_keys(root.path()).await, ["t:2"], "a failed run");

        run_sh(root.path(), "true").await;
        assert_eq!(problem_keys(root.path()).await, ["t:2"], "said nothing");
    }

    /// A problem is in the file while its step is still running: the step
    /// below waits, after sending it, until the test has read it there.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_problem_is_in_the_file_while_its_step_runs() {
        let root = tempfile::tempdir().unwrap();
        let seen = root.path().join("seen");
        let script = format!(
            r#"echo '{{"event":"problem","stage":"fetch","scope_kind":"entity","scope_key":"t:1","severity":"error","outcome":"dropped","reason":"fetch_failed"}}'
               i=0; while [ ! -e '{}' ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done"#,
            seen.display()
        );
        let path = root.path().to_path_buf();
        let run = tokio::spawn(async move { run_sh(&path, &script).await });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while problem_keys(root.path()).await.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the problem never reached the file while the step ran"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!run.is_finished(), "the step was still running");
        std::fs::write(&seen, "").unwrap();
        run.await.unwrap();
    }

    /// A signal aimed at a step reaches what the step spawned, because
    /// the runner gives each step a process group of its own and
    /// `signal_children` signals the group. Without it a `latchkey curl`
    /// outlived the app that started it: the step never forwarded the
    /// signal, and nothing else ever signals a step.
    ///
    /// The kill below is `signal_children`'s call. If a step were left in
    /// the runner's own group there would be no group whose id is the
    /// step's pid, the kill would be ESRCH, and the grandchild would
    /// still be running when the deadline passed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_signal_to_a_step_reaches_what_the_step_spawned() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("g/out");
        let spec = StepSpec::new(
            "g/out",
            sh(r#"
                out="$DATALIB_DAG_DATA_ROOT/g/out"
                mkdir -p "$out"
                echo $$ > "$out/step.pid"
                sleep 120 &
                # Written last, so the test polling for it knows both are
                # on disk.
                echo $! > "$out/grandchild.pid"
                while :; do sleep 0.2; done
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let data_root = root.path().to_path_buf();
        let runner = tokio::spawn(async move { Runner::new(data_root).run(&g).await });

        let pid = |name: &str| -> Option<libc::pid_t> {
            std::fs::read_to_string(out.join(name))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        until("the step to spawn a child of its own", || {
            pid("step.pid").is_some() && pid("grandchild.pid").is_some()
        })
        .await;
        let step = pid("step.pid").unwrap();
        let grandchild = pid("grandchild.pid").unwrap();
        assert!(alive(grandchild), "the spawned child should be running");

        signal_group(step as u32, Signal::KILL);

        until("the step's own child to go with it", || !alive(grandchild)).await;
        let _ = runner.await;
    }

    /// Stopping a round stops each running step through its own process
    /// group, and nothing else starts: not the source still waiting on the
    /// budget, not the render below the stopped one.
    ///
    /// The step's `sleep` is in the foreground, and `sh` runs its INT trap
    /// only once that has exited. A SIGINT to the step's pid alone would
    /// leave the sleep running and the round waiting on it for two minutes.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_round_interrupts_its_steps_and_starts_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let started = root.path().join("started");
        std::fs::create_dir_all(&started).unwrap();
        let source = |id: &str| {
            StepSpec::new(
                id,
                sh(r#"
                    trap 'echo "{\"event\":\"outcome\",\"failure\":\"cancelled\"}"; exit 130' INT
                    touch "$DATALIB_DAG_DATA_ROOT/started/${DATALIB_DAG_STEP%/*}"
                    sleep 120
                "#),
            )
        };
        let render = StepSpec::new("a/rendered", sh("touch started/render")).input("a/raw");
        let g = Graph::build(vec![source("a/raw"), source("b/raw"), render]).unwrap();

        let (stop, stop_rx) = tokio::sync::watch::channel(false);
        let mut runner = Runner::new(root.path()).stop_on(stop_rx);
        runner
            .lock_slots
            .insert(datalib_config::locks::NETWORK.into(), 1);
        let round = tokio::spawn(async move { runner.run(&g).await });

        let count = || std::fs::read_dir(&started).unwrap().count();
        until("a source to start", || count() == 1).await;
        stop.send(true).unwrap();
        let rep = tokio::time::timeout(std::time::Duration::from_secs(20), round)
            .await
            .expect("the stop reached the step's sleep")
            .unwrap()
            .unwrap();

        assert_eq!(count(), 1, "only the first source ever started");
        // The request stays open, for whoever runs the loop next.
        assert!(rep.steps.is_empty(), "{rep:#?}");
        let first = ["a/raw", "b/raw"]
            .into_iter()
            .find(|id| started.join(&id[..1]).exists())
            .unwrap();
        assert_eq!(
            last_outcome(root.path(), first).await.as_deref(),
            Some("stopped")
        );
        for id in ["a/raw", "b/raw", "a/rendered"]
            .into_iter()
            .filter(|&id| id != first)
        {
            assert_eq!(last_outcome(root.path(), id).await, None, "{id} never ran");
        }
    }

    /// How the loop's record says `step` last ended; `None` for one that
    /// never ran.
    async fn last_outcome(root: &std::path::Path, step: &str) -> Option<String> {
        let record = crate::supervisor::recorded::saved_state(root).await;
        Some(
            record
                .steps
                .get(step)?
                .last_invocation
                .as_ref()?
                .status
                .clone(),
        )
    }

    /// The version the loop's record keeps for what `step` writes.
    async fn recorded_version(root: &std::path::Path, step: &str) -> String {
        let record = crate::supervisor::recorded::saved_state(root).await;
        record.steps[step].version.clone().expect("a version")
    }

    /// A stopped step that ignores its SIGINT is killed once the grace is
    /// up, with what it spawned, and recorded as stopped. Without the
    /// SIGKILL after the grace a step like this would keep its store
    /// open, and the loop would wait on it, for as long as it cared to
    /// run.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_step_deaf_to_its_stop_is_killed_after_the_grace() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("g/deaf");
        let spec = StepSpec::new(
            "g/deaf",
            sh(r#"
                trap '' INT
                out="$DATALIB_DAG_DATA_ROOT/g/deaf"
                mkdir -p "$out"
                sleep 120 &
                echo $! > "$out/grandchild.pid"
                while :; do sleep 0.1; done
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let (stop, stop_rx) = tokio::sync::watch::channel(false);
        let mut runner = Runner::new(root.path()).stop_on(stop_rx);
        runner.stop_grace = std::time::Duration::from_millis(300);
        let round = tokio::spawn(async move { runner.run(&g).await });

        let grandchild = || -> Option<libc::pid_t> {
            std::fs::read_to_string(out.join("grandchild.pid"))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        until("the step to spawn a child of its own", || {
            grandchild().is_some()
        })
        .await;
        let child = grandchild().unwrap();
        stop.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), round)
            .await
            .expect("the kill ended the round")
            .unwrap()
            .unwrap();

        assert_eq!(
            last_outcome(root.path(), "g/deaf").await.as_deref(),
            Some("stopped")
        );
        until("the step's child to go with it", || !alive(child)).await;
    }

    /// The regression: a stopped `keyword_index` exited at its own grace
    /// and left node running in its group, holding its stderr. The runner
    /// had dropped the kill when the step exited, then waited on that
    /// stderr until node finished on its own.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_a_stopped_step_leaves_behind_is_killed_after_the_grace() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("g/leaver");
        let spec = StepSpec::new(
            "g/leaver",
            sh(r#"
                trap 'exit 130' INT
                out="$DATALIB_DAG_DATA_ROOT/g/leaver"
                mkdir -p "$out"
                (trap '' INT; exec sleep 120) >/dev/null &
                echo $! > "$out/grandchild.pid"
                while :; do sleep 0.1; done
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let (stop, stop_rx) = tokio::sync::watch::channel(false);
        let mut runner = Runner::new(root.path()).stop_on(stop_rx);
        runner.stop_grace = std::time::Duration::from_millis(300);
        let round = tokio::spawn(async move { runner.run(&g).await });

        let grandchild = || -> Option<libc::pid_t> {
            std::fs::read_to_string(out.join("grandchild.pid"))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        until("the step to spawn a child of its own", || {
            grandchild().is_some()
        })
        .await;
        let child = grandchild().unwrap();
        stop.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), round)
            .await
            .expect("the round waited on the step's leftover child")
            .unwrap()
            .unwrap();

        assert_eq!(
            last_outcome(root.path(), "g/leaver").await.as_deref(),
            Some("stopped")
        );
        until("the leftover child to be killed", || !alive(child)).await;
    }

    /// A step is told the version of each input it was started against, as
    /// the runner recorded it — which is how the search index versions itself
    /// by what it indexed.
    #[tokio::test]
    async fn a_step_is_told_the_versions_it_was_started_against() {
        let root = tempfile::tempdir().unwrap();
        let producer = StepSpec::new(
            "src/raw",
            sh(r#"mkdir -p src/raw && echo data > src/raw/f
                  echo '{"event":"outcome","outputs":[{"path":"src/raw","version":"v7"}]}'"#),
        );
        let consumer = StepSpec::new(
            "src/rendered",
            sh(r#"mkdir -p src/rendered && printf '%s' "$DATALIB_READS" > src/rendered/reads.json"#),
        )
        .input("src/raw");
        let g = Graph::build(vec![producer, consumer]).unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");

        let reads: BTreeMap<String, String> = serde_json::from_str(
            &std::fs::read_to_string(root.path().join("src/rendered/reads.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            reads,
            BTreeMap::from([(
                "src/raw".to_string(),
                recorded_version(root.path(), "src/raw").await
            )])
        );
        assert!(reads["src/raw"].ends_with(":v7"), "{reads:?}");
    }

    /// Params reach the child as JSON in `DATALIB_DAG_PARAMS`, and
    /// nothing is appended to its argv for them; a step with none sees
    /// the variable unset.
    #[tokio::test]
    async fn params_arrive_in_the_environment_and_nothing_rides_on_argv() {
        let root = tempfile::tempdir().unwrap();
        let probe = |id: &str, params: Option<&str>| {
            StepSpec::new(
                id,
                StepRun::Subprocess {
                    argv: vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        format!(
                            r#"mkdir -p {id}
                            printf '%s|%s' "$#" "${{DATALIB_DAG_PARAMS-unset}}" > {id}/probe.txt"#
                        ),
                    ],
                    env: BTreeMap::new(),
                    params: params.map(str::to_string),
                    network: datalib_config::Network::Any,
                },
            )
        };
        let g = Graph::build(vec![
            probe("p/with", Some(r#"{"token":"s3cret"}"#)),
            probe("p/without", None),
        ])
        .unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        let read =
            |id: &str| std::fs::read_to_string(root.path().join(id).join("probe.txt")).unwrap();
        assert_eq!(read("p/with"), r#"0|{"token":"s3cret"}"#);
        assert_eq!(read("p/without"), "0|unset");
    }

    /// A step written against the older protocol reports
    /// `{"path": …, "changed": true}` and no version. That must not fail
    /// the step: the row is dropped with a warning, and the success gets a
    /// version of its own, new each time, which is what `changed: true`
    /// meant.
    #[tokio::test]
    async fn outcome_row_without_a_version_warns_and_gets_a_fresh_version() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "legacy/raw",
            sh(r#"
                mkdir -p "$DATALIB_DAG_DATA_ROOT/legacy/raw"
                echo body > "$DATALIB_DAG_DATA_ROOT/legacy/raw/x.txt"
                echo '{"event":"outcome","outputs":[{"path":"legacy/raw","changed":true}]}'
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rec = Arc::new(Recorder::default());
        let rep = Runner::new(root.path())
            .sink(rec.clone())
            .run(&g)
            .await
            .unwrap();

        assert!(
            rep.all_ok(),
            "a versionless row must not fail the step: {rep:#?}"
        );
        let version = recorded_version(root.path(), "legacy/raw").await;
        assert!(version.contains(":run-"), "{version}");

        let warned = rec.0.lock().unwrap().iter().any(|e| {
            matches!(e, Event::Log { level: LogLevel::Warn, msg, .. } if msg.contains("no version"))
        });
        assert!(warned, "the step author needs to hear about it");
    }

    #[tokio::test]
    async fn a_subprocess_declares_streaming_on_the_wire_and_a_consumer_runs_early() {
        let root = tempfile::tempdir().unwrap();
        let passes = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));

        // A real child process: the capability and the checkpoints cross
        // stdout as NDJSON, which is the path a `datalib-step` render takes.
        // It prints the checkpoint again until the consumer has run,
        // because a checkpoint arriving while the consumer is busy is
        // dropped by design.
        let producer = StepSpec::new(
            "slack/rendered_md",
            sh(r#"
                out="$DATALIB_DAG_DATA_ROOT/slack/rendered_md"
                mkdir -p "$out"
                echo rows > "$out/data.md"
                echo '{"event":"capabilities","step":"me","streams_output":true}'
                # Naming its commit later must not take the claim back.
                echo '{"event":"capabilities","step":"me","version":"c0ffee12"}'
                i=0
                while [ $i -lt 200 ]; do
                    echo '{"event":"checkpoint","step":"me","version":"v1","rows":7}'
                    if [ -f "$DATALIB_DAG_DATA_ROOT/consumed" ]; then break; fi
                    sleep 0.05
                    i=$((i+1))
                done
                echo '{"event":"outcome","outputs":[{"path":"slack/rendered_md","version":"final","rows":3}]}'
            "#),
        );

        let consumer = {
            let passes = passes.clone();
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: crate::step::StepCtx| {
                    let passes = passes.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("index.txt"), "x").unwrap();
                        passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        // Tells the producer it may stop printing checkpoints.
                        std::fs::write(ctx.data_root.join("consumed"), "1").unwrap();
                        Ok(crate::step::StepOutcome::default())
                    }
                }),
            )
            .input("slack/rendered_md")
        };

        let g = Graph::build(vec![producer, consumer]).unwrap();
        let rec = Arc::new(Recorder::default());
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            Runner::new(root.path()).sink(rec.clone()).run(&g),
        )
        .await
        .expect("a declared-streaming subprocess must not deadlock")
        .unwrap();

        assert!(rep.all_ok(), "{rep:#?}");
        // One early run of the consumer driven by the wire checkpoint,
        // plus the last run for the version no checkpoint reported.
        assert!(
            passes.load(std::sync::atomic::Ordering::SeqCst) >= 2,
            "the consumer never ran early: the capability or the checkpoint \
             did not survive the subprocess boundary"
        );
        // The row counts crossed the wire too: the checkpoint's 7 and
        // the outcome's 3 both reached the consumer's queue.
        let queued: Vec<i64> = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Metric {
                    step, name, value, ..
                } if step == "unified_grid_and_search_index/grid" && name == "queued" => {
                    Some(*value)
                }
                _ => None,
            })
            .collect();
        // Exact, because the producer waits for the consumer's early run
        // before it finishes: the seal's 7, drained by that run; the
        // outcome's 3, drained by the last one. The seal printed again
        // counts once.
        assert_eq!(queued, vec![7, 0, 3, 0]);
    }

    /// A consumer process that reads one large seal reports how far it has
    /// got as `read{from=…}`, and the queue the runner keeps for it falls
    /// while that process still runs. Guards against the queue standing at
    /// the seal's size until the process ends, which left the ETA saying
    /// "measuring" for the whole of a 26-minute pass.
    #[tokio::test]
    async fn a_consumer_reading_a_seal_drains_its_queue_while_it_runs() {
        let root = tempfile::tempdir().unwrap();
        let producer = StepSpec::new(
            "slack/rendered_md",
            sh(r#"
                out="$DATALIB_DAG_DATA_ROOT/slack/rendered_md"
                mkdir -p "$out"
                echo rows > "$out/data.md"
                echo '{"event":"capabilities","step":"me","streams_output":true}'
                i=0
                while [ $i -lt 400 ]; do
                    echo '{"event":"checkpoint","step":"me","version":"v1","rows":100}'
                    if [ -f "$DATALIB_DAG_DATA_ROOT/consumed" ]; then break; fi
                    sleep 0.05
                    i=$((i+1))
                done
                echo '{"event":"outcome","outputs":[{"path":"slack/rendered_md","version":"final"}]}'
            "#),
        );
        // Says it has read 40 of the seal's 100, then holds until the test
        // has seen the queue fall.
        let consumer = StepSpec::new(
            "unified_grid_and_search_index/grid",
            sh(r#"
                mkdir -p "$DATALIB_DAG_DATA_ROOT/unified_grid_and_search_index/grid"
                echo '{"event":"metric","step":"me","name":"read","labels":{"from":"slack/rendered_md"},"value":40}'
                i=0
                while [ $i -lt 400 ] && [ ! -f "$DATALIB_DAG_DATA_ROOT/release" ]; do
                    sleep 0.05
                    i=$((i+1))
                done
                touch "$DATALIB_DAG_DATA_ROOT/consumed"
                echo '{"event":"outcome","outputs":[{"path":"unified_grid_and_search_index/grid","version":"x"}]}'
            "#),
        )
        .input("slack/rendered_md");

        let g = Graph::build(vec![producer, consumer]).unwrap();
        let rec = Arc::new(Recorder::default());
        let runner = Runner::new(root.path()).sink(rec.clone());
        let run = tokio::spawn(async move { runner.run(&g).await });

        let series = |name: &str| -> Vec<i64> {
            rec.0
                .lock()
                .unwrap()
                .iter()
                .filter_map(|e| match e {
                    Event::Metric {
                        step,
                        name: n,
                        labels,
                        value,
                    } if step == "unified_grid_and_search_index/grid"
                        && n == name
                        && labels.get("from").map(String::as_str) == Some("slack/rendered_md") =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .collect()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while series(datalib_metrics::QUEUED).last() != Some(&60) {
            assert!(
                std::time::Instant::now() < deadline,
                "the queue never fell to 60 while the consumer ran: queued {:?}, dequeued {:?}",
                series(datalib_metrics::QUEUED),
                series(datalib_metrics::DEQUEUED),
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(series(datalib_metrics::DEQUEUED).last(), Some(&40));
        std::fs::write(root.path().join("release"), "1").unwrap();

        let rep = tokio::time::timeout(std::time::Duration::from_secs(30), run)
            .await
            .expect("the run must terminate")
            .unwrap()
            .unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        // The process's end takes off the 60 it had not said it read, not
        // the whole 100 again.
        assert_eq!(series(datalib_metrics::QUEUED).last(), Some(&0));
        assert_eq!(series(datalib_metrics::DEQUEUED).last(), Some(&100));
    }

    /// A step that seals and then finishes on the commit it sealed moved
    /// its output this run. Guards against a summary that keeps only the
    /// last thing it heard, the finish, which matched the seal, and so
    /// says "unchanged" for an output the run had moved.
    #[tokio::test]
    async fn the_summary_says_changed_for_an_output_moved_by_a_seal() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "src/raw",
            sh(r#"
                mkdir -p "$DATALIB_DAG_DATA_ROOT/src/raw"
                echo '{"event":"capabilities","step":"me","streams_output":true}'
                echo '{"event":"checkpoint","step":"me","version":"v1"}'
                echo '{"event":"outcome","outputs":[{"path":"src/raw","version":"v1"}]}'
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let r = Runner::new(root.path());
        let first = r.run(&g).await.unwrap();
        assert!(first.all_ok(), "{first:#?}");
        assert!(first.step("src/raw").changed, "{first:#?}");
        let second = r.run(&g).await.unwrap();
        assert!(!second.step("src/raw").changed, "{second:#?}");
    }

    /// A seal a child prints on stdout reaches the event stream once.
    /// Guards against it arriving twice -- forwarded from the wire, and
    /// again from the scheduler when the signal reached it -- which makes
    /// every subprocess step's `checkpoints_total` metric read double, and
    /// the Manage screen count four seals for a download that made two.
    #[tokio::test]
    async fn a_subprocess_checkpoint_reaches_the_event_stream_once() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "slack/rendered_md",
            sh(r#"
                out="$DATALIB_DAG_DATA_ROOT/slack/rendered_md"
                mkdir -p "$out"
                echo rows > "$out/data.md"
                echo '{"event":"capabilities","step":"me","streams_output":true}'
                echo '{"event":"checkpoint","step":"me","version":"v1","rows":7}'
                echo '{"event":"outcome","outputs":[{"path":"slack/rendered_md","version":"final"}]}'
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rec = Arc::new(Recorder::default());
        let rep = Runner::new(root.path())
            .sink(rec.clone())
            .run(&g)
            .await
            .unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        let seals: Vec<(String, Option<u64>)> = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Checkpoint { version, rows, .. } => Some((version.clone(), *rows)),
                _ => None,
            })
            .collect();
        assert_eq!(seals, vec![("v1".to_string(), Some(7))]);
    }

    /// The runner reports what a step holds in memory, counting what the
    /// step spawned: the shell here holds a megabyte or two, the `dd` below
    /// it a 64 MiB buffer. Once the step ends its reading goes to zero and
    /// its peak stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_step_reports_the_memory_it_and_what_it_spawned_hold() {
        use crate::memory::{RSS_BYTES, RSS_PEAK_BYTES};
        const BUFFER: i64 = 64 * 1024 * 1024;
        let root = tempfile::tempdir().unwrap();
        // dd rewrites its buffer for as long as it runs, so the pages stay
        // active: an idle buffer is compressed or swapped out of RSS once
        // the machine is under memory pressure, which a full test run is.
        // The step kills it when released; the watchdog bounds it if the
        // test never gets that far, its output closed so it holds none of
        // the step's pipes.
        let spec = StepSpec::new(
            "g/out",
            sh(r#"
                mkdir -p "$DATALIB_DAG_DATA_ROOT/g/out"
                dd if=/dev/zero of=/dev/null bs=67108864 count=1000000 2>/dev/null & d=$!
                (sleep 60; kill $d) >/dev/null 2>&1 &
                while [ ! -f "$DATALIB_DAG_DATA_ROOT/release" ]; do sleep 0.1; done
                kill $d
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rec = Arc::new(Recorder::default());
        let runner = Runner::new(root.path()).sink(rec.clone());
        let round = tokio::spawn(async move { runner.run(&g).await });
        let readings = |series: &str| -> Vec<i64> {
            rec.0
                .lock()
                .unwrap()
                .iter()
                .filter_map(|e| match e {
                    Event::Metric {
                        step, name, value, ..
                    } if step == "g/out" && name == series => Some(*value),
                    _ => None,
                })
                .collect()
        };

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !readings(RSS_BYTES).iter().any(|&v| v >= BUFFER) {
            assert!(
                std::time::Instant::now() < deadline,
                "no reading counted the step's child: {:?}",
                readings(RSS_BYTES)
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        std::fs::write(root.path().join("release"), "").unwrap();
        let rep = round.await.unwrap().unwrap();

        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(readings(RSS_BYTES).last(), Some(&0));
        let peak = readings(RSS_PEAK_BYTES).last().copied().unwrap_or(0);
        assert!(peak >= BUFFER, "peak {peak}");
    }

    /// A step that ends before the first sample after its start still
    /// reports a true peak: the runner reads the step's lifetime peak once
    /// it has exited, before it is reaped. Without that read this step's
    /// peak was the few hundred kilobytes it held as it started. macOS
    /// only, the one kernel that keeps the peak past exit for us.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_step_too_short_to_sample_still_reports_its_peak() {
        use crate::memory::RSS_PEAK_BYTES;
        const BUFFER: i64 = 64 * 1024 * 1024;
        let root = tempfile::tempdir().unwrap();
        // `exec`, so the step's own process is the one holding the buffer.
        let spec = StepSpec::new(
            "g/out",
            sh("exec dd if=/dev/zero of=/dev/null bs=67108864 count=2 2>/dev/null"),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rec = Arc::new(Recorder::default());
        let started = std::time::Instant::now();
        let rep = Runner::new(root.path())
            .sink(rec.clone())
            .run(&g)
            .await
            .unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the step must end before a second sample for this to test anything"
        );

        let peak = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Metric { name, value, .. } if name == RSS_PEAK_BYTES => Some(*value),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert!(peak >= BUFFER, "peak {peak}");
    }

    #[tokio::test]
    async fn subprocess_step_events_outcome_and_env() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "shell/raw",
            sh(r#"
                mkdir -p "$DATALIB_DAG_DATA_ROOT/shell/raw"
                echo "hi from $DATALIB_DAG_STEP" > "$DATALIB_DAG_DATA_ROOT/shell/raw/x.txt"
                echo '{"event":"progress_message","step":"me","msg":"halfway"}'
                echo plain text line
                echo "downloading 3/10..." >&2
                echo '{"timestamp":"2026-09-11T08:00:00.000Z","level":"ERROR","target":"slack::ingest","threadName":"main","threadId":"ThreadId(1)","filename":"x.rs","fields":{"message":"boom","channel":"C1"}}' >&2
                echo '{"timestamp":"2026-09-11T08:00:01.000Z","level":"DEBUG","target":"datalib_etl::doltlite_raw","fields":{"message":"committed"}}' >&2
                echo '{"event":"outcome","outputs":[{"path":"shell/raw","version":"v1"}]}'
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rec = Arc::new(Recorder::default());
        let r = Runner::new(root.path()).sink(rec.clone());
        let rep = r.run(&g).await.unwrap();

        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("shell/raw/x.txt")).unwrap(),
            "hi from shell/raw\n"
        );
        // The reported version was trusted verbatim.
        // The recorded version is the step's fingerprint plus what it
        // reported, so a change to the step itself reaches consumers.
        let version = recorded_version(root.path(), "shell/raw").await;
        assert!(version.ends_with(":v1"), "{version}");

        let events = rec.0.lock().unwrap();
        // Progress event forwarded and re-tagged from "me" to the real id.
        assert!(events.iter().any(|e| matches!(
            e,
            Event::ProgressMessage { step, msg } if step == "shell/raw" && msg == "halfway"
        )));
        // Plain text forwarded as a log line.
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Log { msg, .. } if msg == "plain text line"
        )));
        // stderr chatter defaults to info; structured tracing lines
        // keep their own severity.
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Log { level: LogLevel::Info, msg, .. } if msg == "downloading 3/10..."
        )));
        // A tracing envelope is unwrapped: message, target and the
        // leftover fields become columns, and the location noise is gone.
        let boom = events
            .iter()
            .find(|e| {
                matches!(
                    e,
                    Event::Log {
                        level: LogLevel::Error,
                        ..
                    }
                )
            })
            .expect("the tracing error line reaches the stream");
        match boom {
            Event::Log {
                msg,
                ts,
                stream,
                target,
                thread,
                fields,
                ..
            } => {
                assert_eq!(msg, "boom");
                assert_eq!(ts.as_deref(), Some("2026-09-11T08:00:00.000Z"));
                assert_eq!(*stream, Some(Stream::Stderr));
                assert_eq!(target.as_deref(), Some("slack::ingest"));
                assert_eq!(thread.as_deref(), Some("main"), "the name beats the id");
                let fields = fields.as_ref().expect("the extra fields survive");
                assert_eq!(fields["channel"], "C1");
                assert_eq!(
                    fields["filename"], "x.rs",
                    "where it came from stays, as a field"
                );
                assert!(!fields.contains_key("threadId"), "lifted, not repeated");
            }
            _ => unreachable!(),
        }
        // A `debug` line is kept as one, not rounded up to `info`: the
        // step's default filter passes debug so the store can hold it.
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Log { level: LogLevel::Debug, msg, .. } if msg == "committed"
        )));
        // A plain line says which pipe it came from and nothing more.
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Log { msg, stream: Some(Stream::Stdout), ts: None, .. } if msg == "plain text line"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Log { msg, stream: Some(Stream::Stderr), .. } if msg == "downloading 3/10..."
        )));
    }

    #[tokio::test]
    async fn child_env_reaches_steps_and_step_env_wins() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "env/out",
            StepRun::Subprocess {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    r#"
                        mkdir -p env/out
                        echo "$RUN_WIDE/$OVERRIDE_ME" > env/out/probe.txt
                    "#
                    .into(),
                ],
                env: [("OVERRIDE_ME".to_string(), "step".to_string())].into(),
                params: None,
                network: datalib_config::Network::Any,
            },
        );
        let g = Graph::build(vec![spec]).unwrap();
        let r = Runner::new(root.path()).child_env(
            [
                ("RUN_WIDE".to_string(), "2026-07-21T00:00:00Z".to_string()),
                ("OVERRIDE_ME".to_string(), "run".to_string()),
            ]
            .into(),
        );
        let rep = r.run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("env/out/probe.txt")).unwrap(),
            "2026-07-21T00:00:00Z/step\n",
            "run-wide env is visible; the step's own env wins on collision"
        );
    }

    /// Owns the process environment while a test changes it: one test at
    /// a time, and each variable put back as it was on drop, a panicking
    /// test included. A test binary's tests are threads of one process,
    /// so a variable one sets is every test's until it is restored.
    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        restore: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, &str)]) -> Self {
            static LOCK: Mutex<()> = Mutex::new(());
            let mut guard = Self {
                // A panicking test poisons the lock after its variables
                // were restored; that must not fail every test after it.
                _lock: LOCK.lock().unwrap_or_else(|e| e.into_inner()),
                restore: Vec::new(),
            };
            for &(key, value) in vars {
                guard.restore.push((key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            guard
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            while let Some((key, previous)) = self.restore.pop() {
                match previous {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// A step is handed what it is listed for and nothing else of the
    /// runner's environment: not a secret the server holds for itself
    /// (its API token, say), but the variable its params name as a key.
    #[tokio::test]
    async fn a_step_sees_only_the_environment_it_is_handed() {
        const UNRELATED: &str = "DATALIB_TEST_STEP_ENV_UNRELATED_SECRET";
        const NAMED: &str = "DATALIB_TEST_STEP_ENV_NAMED_KEY";
        let env = EnvGuard::set(&[(UNRELATED, "tng-unrelated"), (NAMED, "tng-named")]);
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "env/out",
            StepRun::Subprocess {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!(
                        r#"mkdir -p env/out
                        echo "${{{UNRELATED}:-unset}}/${{{NAMED}:-unset}}/${{PATH:+path}}" \
                          > env/out/probe.txt"#
                    ),
                ],
                env: BTreeMap::new(),
                params: Some(serde_json::json!({ "backup": { "key_env_var": NAMED } }).to_string()),
                network: datalib_config::Network::Any,
            },
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(
            std::fs::read_to_string(root.path().join("env/out/probe.txt")).unwrap(),
            "unset/tng-named/path\n"
        );
        drop(env);
        assert_eq!(
            (std::env::var_os(UNRELATED), std::env::var_os(NAMED)),
            (None, None),
            "the test leaves the environment as it found it"
        );
    }

    #[test]
    fn the_variables_a_steps_params_name_are_found_at_any_depth() {
        let params = r#"{"key_env_var":"A","backup":{"aep_env_var":"B","path":"~/x"},
                         "list":[{"token_env_var":"C"}],"env_var_note":"not one"}"#;
        let mut named = env_vars_named_in(params);
        named.sort();
        assert_eq!(named, ["A", "B", "C"]);
        assert!(env_vars_named_in("not json").is_empty());
    }

    /// macOS's allocator keeps freed large blocks unless told not to; with
    /// the cache on, a Claude Code first sync peaked at up to 2.9 GB where
    /// 0.4 GB was in use. A config may still turn it back on.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_step_starts_with_the_large_allocation_cache_off() {
        let root = tempfile::tempdir().unwrap();
        let probe = |id: &str, env: BTreeMap<String, String>| {
            let dir = id.to_string();
            StepSpec::new(
                id,
                StepRun::Subprocess {
                    argv: vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        format!(r#"mkdir -p {dir} && echo "$MallocLargeCache" > {dir}/probe.txt"#),
                    ],
                    env,
                    params: None,
                    network: datalib_config::Network::Any,
                },
            )
        };
        let g = Graph::build(vec![
            probe("cache/off", BTreeMap::new()),
            probe(
                "cache/on",
                [(datalib_env::MALLOC_LARGE_CACHE.to_string(), "1".to_string())].into(),
            ),
        ])
        .unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        let read =
            |id: &str| std::fs::read_to_string(root.path().join(id).join("probe.txt")).unwrap();
        assert_eq!(read("cache/off"), "0\n");
        assert_eq!(read("cache/on"), "1\n", "a step's own env wins");
    }

    /// A step held to no network that tries to open an internet socket
    /// gets an error row naming the program and the call, in the step's
    /// `sandbox.sqlite`, and the step carries on. Linux only: a mac
    /// cannot sandbox inside Bazel's sandbox, and logs our programs'
    /// refusals only in part.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_refused_network_attempt_becomes_a_problem_row() {
        let bash = std::path::Path::new("/bin/bash");
        assert!(
            bash.exists(),
            "the test opens a socket with bash's /dev/tcp"
        );
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "held/render_markdown",
            StepRun::Subprocess {
                argv: vec![
                    bash.to_string_lossy().into_owned(),
                    "-c".into(),
                    "echo > /dev/tcp/127.0.0.1/9; mkdir -p held/render_markdown".into(),
                ],
                env: BTreeMap::new(),
                params: None,
                network: datalib_config::Network::None,
            },
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        let file = crate::network_attempts::file_of(root.path(), "held/render_markdown");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let rows = loop {
            let rows = datalib_step_problems::read(&file).await.unwrap_or_default();
            if !rows.is_empty() {
                break rows;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no row in {} within 30 s",
                file.display()
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        let row = &rows[0];
        assert_eq!(
            (
                row.source_id.as_str(),
                row.stage,
                row.reason,
                row.severity,
                row.scope_key.as_str(),
                row.field.as_deref(),
            ),
            (
                "held",
                datalib_problems::Stage::Run,
                datalib_problems::Reason::NetworkRefused,
                datalib_problems::Severity::Error,
                "process:bash",
                Some("socket(AF_INET, SOCK_STREAM)"),
            ),
            "{rows:#?}"
        );
    }

    /// A step whose `network` is `"any"` starts with no hold at all, so a
    /// kernel that refuses the seccomp listener (gVisor, on Modal) still
    /// runs it: it has exactly the runner's seccomp filters, while its
    /// neighbour with `"none"` has one more.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_step_with_any_network_gets_no_seccomp_filter() {
        let filters_of = |status: &str| -> u32 {
            status
                .lines()
                .find_map(|l| l.strip_prefix("Seccomp_filters:"))
                .unwrap_or_else(|| panic!("no Seccomp_filters line in:\n{status}"))
                .trim()
                .parse()
                .unwrap()
        };
        let mine = filters_of(&std::fs::read_to_string("/proc/self/status").unwrap());
        let root = tempfile::tempdir().unwrap();
        let step = |id: &str, network| {
            StepSpec::new(
                id,
                StepRun::Subprocess {
                    argv: vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        format!("mkdir -p {id} && cat /proc/self/status > {id}/status"),
                    ],
                    env: BTreeMap::new(),
                    params: None,
                    network,
                },
            )
        };
        let g = Graph::build(vec![
            step("open/ingest", datalib_config::Network::Any),
            step("held/render_markdown", datalib_config::Network::None),
        ])
        .unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        let filters = |id: &str| {
            filters_of(&std::fs::read_to_string(root.path().join(id).join("status")).unwrap())
        };
        assert_eq!(filters("open/ingest"), mine, "network = \"any\"");
        assert_eq!(
            filters("held/render_markdown"),
            mine + 1,
            "network = \"none\""
        );
    }

    /// A loop host that records nothing outside the loop's own store.
    struct QuietHost;
    impl crate::supervisor::loop_host::LoopHost for QuietHost {
        fn step_env(&self) -> std::result::Result<BTreeMap<String, String>, String> {
            Ok(BTreeMap::new())
        }
        fn busy(&self, _busy: bool) {}
    }

    /// A host's loop on `g`, running until `stop` is sent.
    fn start_loop(
        root: &std::path::Path,
        g: &Graph,
    ) -> (
        tokio::sync::watch::Sender<bool>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        use datalib_supervisor_store::store::Store;
        let (stop, rx) = tokio::sync::watch::channel(false);
        let runner = Runner::new(root).stop_on(rx);
        let (graph, loop_root) = (g.clone(), root.to_path_buf());
        let task = tokio::spawn(async move {
            let store = Store::open(&loop_root).await?;
            let ran = runner.run_forever(&graph, &store, &QuietHost).await;
            store.close().await;
            ran
        });
        (stop, task)
    }

    /// The newest prepare job but `before`, once `ready` holds of it; past
    /// the deadline, a failure naming `what`.
    async fn until_job(
        store: &datalib_supervisor_store::store::Store,
        before: Option<&str>,
        what: &str,
        ready: impl Fn(&datalib_supervisor_store::store::JobRow) -> bool,
    ) -> datalib_supervisor_store::store::JobRow {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let job = store.latest_prepare_since("").await.unwrap();
            if let Some(job) = job.filter(|j| Some(j.id.as_str()) != before && ready(j)) {
                return job;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// A host's loop on `g`, started once and stopped once its upgrade is
    /// over: the prepare job stays open until what the pass marked
    /// `needs_rerun` has run again.
    async fn launch_once(root: &std::path::Path, g: &Graph) {
        use datalib_supervisor_store::store::Store;

        let store = Store::open(root).await.unwrap();
        let before = store.latest_prepare_since("").await.unwrap().map(|j| j.id);
        let (stop, task) = start_loop(root, g);
        until_job(
            &store,
            before.as_deref(),
            "the launch's upgrade to end",
            |j| j.closed.is_some(),
        )
        .await;
        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
        store.close().await;
    }

    /// A step that logs each run and each `--prepare` to `<id>/log.txt`.
    /// Its `--prepare` prints `outcome`; a run fails while `<id>/fail`
    /// exists.
    fn logging(id: &'static str, input: Option<&str>, outcome: &'static str) -> StepSpec {
        let mut spec = StepSpec::new(
            id,
            sh(&format!(
                r#"
                mkdir -p {id}
                if [ "$0" = --prepare ]; then
                    echo prepare >> {id}/log.txt
                    echo '{outcome}'
                elif [ -f {id}/fail ]; then
                    echo run >> {id}/log.txt
                    exit 1
                else
                    echo run >> {id}/log.txt
                    echo '{{"event":"outcome","outputs":[{{"path":"{id}","version":"v1"}}]}}'
                fi
            "#
            )),
        );
        if let Some(i) = input {
            spec = spec.input(i);
        }
        spec.verbs.insert(Verb::Prepare);
        spec
    }

    const NEEDS_RERUN: &str = r#"{"event":"outcome","needs_rerun":true,"outputs":[]}"#;

    /// Two steps that log each run and each `--prepare`: `raw/ingest`'s
    /// `--prepare` brings its output to a new version in place, and
    /// `doc/render`'s reports `needs_rerun`.
    fn an_upgrade_with_a_rerun() -> Graph {
        Graph::build(vec![
            logging(
                "raw/ingest",
                None,
                r#"{"event":"outcome","outputs":[{"path":"raw/ingest","version":"v2"}]}"#,
            ),
            logging("doc/render", Some("raw/ingest"), NEEDS_RERUN),
        ])
        .unwrap()
    }

    /// The loop's start runs each step's command with `--prepare` appended.
    /// A step that brought its output up to date in place reports its new
    /// version, which the loop's store takes while keeping the step's last
    /// success. One that reports `needs_rerun` is run again by the request
    /// the loop opens once the pass is over, and only it: nothing upstream
    /// of it runs.
    #[tokio::test]
    async fn a_launch_records_each_prepare_outcome_and_reruns_what_needs_it() {
        let root = tempfile::tempdir().unwrap();
        let g = an_upgrade_with_a_rerun();
        assert!(Runner::new(root.path()).run(&g).await.unwrap().all_ok());
        let before = crate::supervisor::recorded::saved_state(root.path()).await;

        launch_once(root.path(), &g).await;
        let log = |id: &str| std::fs::read_to_string(root.path().join(id).join("log.txt")).unwrap();
        assert_eq!(
            log("raw/ingest"),
            "run\nprepare\n",
            "prepared, not run again"
        );
        assert_eq!(
            log("doc/render"),
            "run\nprepare\nrun\n",
            "re-run after the pass"
        );
        let after = crate::supervisor::recorded::saved_state(root.path()).await;
        let raw = &after.steps["raw/ingest"];
        assert!(
            raw.version.as_deref().is_some_and(|v| v.ends_with(":v2")),
            "{raw:?}"
        );
        assert_eq!(
            (raw.succeeded, &raw.last_success_at),
            (true, &before.steps["raw/ingest"].last_success_at),
            "a prepare is not a run"
        );
        assert!(
            !after.steps["doc/render"].needs_rerun,
            "its re-run succeeded"
        );
    }

    /// The request that re-runs what the pass marked, and the prepare job
    /// naming it, are one write. Written apart, a reader between them saw
    /// the pass over and nothing re-running what it marked, which the
    /// upgrade pill draws as a re-run that failed. Refusing the request
    /// stands in for that reader without a race: the write fails, and the
    /// job names no request and stays open.
    #[tokio::test]
    async fn a_pass_that_cannot_open_its_reruns_is_not_left_closed() {
        use datalib_sql::test_sql;
        use datalib_supervisor_store::store::Store;

        let root = tempfile::tempdir().unwrap();
        let g = an_upgrade_with_a_rerun();
        assert!(Runner::new(root.path()).run(&g).await.unwrap().all_ok());
        let store = Store::open(root.path()).await.unwrap();
        test_sql!(
            "CREATE TRIGGER refuse_requests BEFORE INSERT ON requests \
             BEGIN SELECT RAISE(ABORT, 'this test refuses every request'); END"
        )
        .query()
        .execute(store.pool())
        .await
        .unwrap();

        let loop_store = Store::open(root.path()).await.unwrap();
        let ran = Runner::new(root.path())
            .run_forever(&g, &loop_store, &QuietHost)
            .await;
        loop_store.close().await;
        let err = ran.expect_err("the loop's one request was refused");
        assert!(
            format!("{err:#}").contains("refuses every request"),
            "{err:#}"
        );

        let job = store.latest_prepare_since("").await.unwrap();
        let job = job.expect("the launch opened a prepare pass");
        assert_eq!(
            (
                job.closed,
                job.request,
                store.open_requests().await.unwrap().len()
            ),
            (None, None, 0),
            "the upgrade stays open, and names no request that was not written"
        );
        store.close().await;
    }

    /// The upgrade is one job: it stays open while a step the pass marked
    /// `needs_rerun` has not run again, even once the request the loop
    /// opened for it has closed failed, and it closes when a later sync
    /// runs the step. The app's upgrade pill reads that one job.
    #[tokio::test]
    async fn the_upgrade_stays_open_until_what_it_marked_has_run_again() {
        use datalib_supervisor_store::store::RequestOutcome;
        use datalib_supervisor_store::store::Store;

        let root = tempfile::tempdir().unwrap();
        let g = an_upgrade_with_a_rerun();
        assert!(Runner::new(root.path()).run(&g).await.unwrap().all_ok());
        std::fs::write(root.path().join("doc/render/fail"), "").unwrap();
        let store = Store::open(root.path()).await.unwrap();

        let (stop, task) = start_loop(root.path(), &g);
        let job = until_job(&store, None, "the pass to open its re-runs", |j| {
            j.request.is_some()
        })
        .await;
        let rerun = job.request.clone().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let closed = loop {
            if let Some(closed) = store.request(&rerun).await.unwrap().unwrap().closed {
                break closed;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the re-run never ended"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert_eq!(closed, Some(RequestOutcome::Failed));
        let job = store.job(&job.id).await.unwrap().unwrap();
        assert_eq!(job.closed, None, "a failed re-run leaves the upgrade open");

        std::fs::remove_file(root.path().join("doc/render/fail")).unwrap();
        store
            .open_request(&["doc/render".into()], "ui")
            .await
            .unwrap();
        let job = until_job(&store, None, "the upgrade to end", |j| j.closed.is_some()).await;
        assert_eq!(job.closed, Some(None), "it ended done");
        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
        let log = std::fs::read_to_string(root.path().join("doc/render/log.txt")).unwrap();
        assert_eq!(log, "run\nprepare\nrun\nrun\n", "failed once, then ran");
        store.close().await;
    }

    /// A `datalib-pipeline` verb runs the pass and what it was asked, and
    /// no more: a sync that does not reach a step the pass marked leaves
    /// the upgrade open, for the next loop; one that does ends it.
    #[tokio::test]
    async fn a_verb_ends_the_upgrade_only_if_it_runs_what_the_pass_marked() {
        use datalib_supervisor_store::store::Store;

        let root = tempfile::tempdir().unwrap();
        let g = Graph::build(vec![
            logging("raw/ingest", None, r#"{"event":"outcome","outputs":[]}"#),
            logging("doc/render", Some("raw/ingest"), NEEDS_RERUN),
            logging("other/ingest", None, r#"{"event":"outcome","outputs":[]}"#),
        ])
        .unwrap();
        assert!(Runner::new(root.path()).run(&g).await.unwrap().all_ok());
        let store = Store::open(root.path()).await.unwrap();
        let verb = |roots: &'static [&'static str]| {
            let (root, g) = (root.path().to_path_buf(), g.clone());
            async move {
                let store = Store::open(&root).await.unwrap();
                let roots: Vec<String> = roots.iter().map(|r| r.to_string()).collect();
                store.open_request(&roots, "cli").await.unwrap();
                Runner::new(&root)
                    .run_until_idle(&g, &store, &QuietHost)
                    .await
                    .unwrap();
                store.close().await;
            }
        };

        verb(&["other/ingest"]).await;
        let job = store.latest_prepare_since("").await.unwrap().unwrap();
        assert_eq!(
            (&job.closed, &job.request),
            (&None, &None),
            "left open, with no request of its own"
        );
        let log = std::fs::read_to_string(root.path().join("doc/render/log.txt")).unwrap();
        assert_eq!(log, "run\nprepare\n", "not run: the verb was not asked to");

        verb(&["doc/render"]).await;
        let last = store.latest_prepare_since("").await.unwrap().unwrap();
        assert_ne!(last.id, job.id);
        assert_eq!(
            last.closed,
            Some(None),
            "the next verb's pass, and its re-run, ended it"
        );
        let left = store.job(&job.id).await.unwrap().unwrap();
        assert!(
            left.closed.is_some(),
            "the next loop closed the one left open"
        );
        store.close().await;
    }

    /// A step that refuses `--prepare` (failure kind `incompatible`) is
    /// turned off by the runner; a later launch whose `--prepare` does not
    /// refuse turns it back on. A step a person turned off stays off
    /// either way.
    #[tokio::test]
    async fn a_refused_prepare_turns_the_step_off_until_a_launch_no_longer_refuses() {
        use crate::scheduler::REFUSED_PREPARE;
        let root = tempfile::tempdir().unwrap();
        let refusing = |id: &'static str| {
            let mut spec = StepSpec::new(
                id,
                sh(&format!(
                    r#"
                    mkdir -p {id}
                    if [ -f refuse ]; then
                        echo 'written by a newer build' >&2
                        echo '{{"event":"outcome","failure":"incompatible"}}'
                        exit 1
                    fi
                "#
                )),
            );
            spec.verbs.insert(Verb::Prepare);
            spec
        };
        let g = Graph::build(vec![refusing("a/out"), refusing("b/out")]).unwrap();
        let store = datalib_supervisor_store::store::Store::open(root.path())
            .await
            .unwrap();
        store.turn_off("b/out", "a person").await.unwrap();

        std::fs::write(root.path().join("refuse"), "").unwrap();
        launch_once(root.path(), &g).await;
        let job = store.latest_prepare_since("").await.unwrap().unwrap();
        let rows = store.job_steps(&job.id).await.unwrap();
        let a = rows.iter().find(|r| r.step == "a/out").unwrap();
        assert!(
            a.error
                .as_deref()
                .is_some_and(|e| e.contains("newer build")),
            "{rows:?}"
        );
        let off = store.turned_off().await.unwrap();
        assert!(off["a/out"].starts_with(REFUSED_PREPARE), "{off:?}");

        std::fs::remove_file(root.path().join("refuse")).unwrap();
        launch_once(root.path(), &g).await;
        let off = store.turned_off().await.unwrap();
        assert!(!off.contains_key("a/out"), "turned back on: {off:?}");
        assert_eq!(
            off.get("b/out").map(String::as_str),
            Some("a person"),
            "a person's turning off is not the runner's to undo"
        );
        store.close().await;
    }

    /// The error message a stopped or failed step leaves behind is what
    /// the Manage row shows on hover. Structured info and debug lines —
    /// the tracing stream a step writes as JSON — stay in the run store
    /// and out of the message; a warning's text and a plain line stay in.
    #[test]
    fn error_tail_keeps_prose_and_drops_structured_info() {
        let mut tail = ErrorTail::default();
        let lines = [
            r#"{"timestamp":"2026-09-18T20:16:06Z","level":"INFO","fields":{"message":"walked one messages.list page","page":2},"target":"gmail"}"#,
            r#"{"timestamp":"2026-09-18T20:16:07Z","level":"DEBUG","fields":{"message":"committed"},"target":"datalib_etl::doltlite_raw"}"#,
            r#"{"timestamp":"2026-09-18T20:24:07Z","level":"WARN","fields":{"message":"interrupt checkpoint: store busy"},"target":"datalib_step"}"#,
            "429 too many requests",
        ];
        for line in lines {
            tail.consider(&unwrap_line("s", Stream::Stderr, line), line);
        }
        assert_eq!(
            tail.join(),
            "interrupt checkpoint: store busy\n429 too many requests"
        );

        let mut tail = ErrorTail::default();
        for i in 0..(ErrorTail::KEEP * 2) {
            let line = format!("line {i}");
            tail.consider(&unwrap_line("s", Stream::Stderr, &line), &line);
        }
        let last: Vec<String> = (ErrorTail::KEEP..ErrorTail::KEEP * 2)
            .map(|i| format!("line {i}"))
            .collect();
        assert_eq!(tail.join(), last.join("\n"));
    }

    /// A Takeout ingest once failed with four warnings first and its
    /// panic last, under Rust's backtrace hint, so the hover read as the
    /// warnings. The cause leads; the hint, the blank line and the step's
    /// summary of its problems rows are not part of it.
    #[test]
    fn error_tail_puts_the_panic_first() {
        let mut tail = ErrorTail::default();
        let warn =
            r#"{"level":"WARN","fields":{"message":"an entry was skipped"},"target":"takeout"}"#;
        let recorded = r#"{"level":"ERROR","fields":{"message":"records are missing; each is a problems row","event":"problems_recorded","count":3},"target":"datalib_problems::recorded"}"#;
        let lines = [
            warn,
            warn,
            recorded,
            "",
            "thread 'main' (15274739) panicked at src/ingest/mdl_html.rs:89:23:",
            "start byte index 48 is not a char boundary",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        ];
        for line in lines {
            tail.consider(&unwrap_line("s", Stream::Stderr, line), line);
        }
        assert_eq!(
            tail.join(),
            "thread 'main' (15274739) panicked at src/ingest/mdl_html.rs:89:23:\n\
             start byte index 48 is not a char boundary\n\
             an entry was skipped\n\
             an entry was skipped"
        );
    }

    /// `datalib-step` ends a failed run with its error chain at `error`;
    /// that is the cause, ahead of any warning before it.
    #[test]
    fn error_tail_puts_the_error_chain_first() {
        let mut tail = ErrorTail::default();
        for line in [
            r#"{"level":"WARN","fields":{"message":"429 from upstream; backing off"},"target":"http"}"#,
            r#"{"level":"ERROR","fields":{"message":"error: fetch the inbox"},"target":"datalib_step"}"#,
            r#"{"level":"ERROR","fields":{"message":"caused by: HTTP 401"},"target":"datalib_step"}"#,
        ] {
            tail.consider(&unwrap_line("s", Stream::Stderr, line), line);
        }
        assert_eq!(
            tail.join(),
            "error: fetch the inbox\ncaused by: HTTP 401\n429 from upstream; backing off"
        );
    }

    /// A step may log an error and carry on (a forge search that skips a
    /// scope). Only the last run of error lines is the cause; an earlier
    /// one is context, in its place among the rest.
    #[test]
    fn error_tail_leads_with_the_last_run_of_errors() {
        let mut tail = ErrorTail::default();
        for line in [
            r#"{"level":"ERROR","fields":{"message":"search failed; skipping scope"},"target":"forge"}"#,
            r#"{"level":"INFO","fields":{"message":"listing the next scope"},"target":"forge"}"#,
            r#"{"level":"WARN","fields":{"message":"429 from upstream; backing off"},"target":"http"}"#,
            r#"{"level":"ERROR","fields":{"message":"error: list the issues"},"target":"datalib_step"}"#,
            r#"{"level":"ERROR","fields":{"message":"caused by: HTTP 401"},"target":"datalib_step"}"#,
        ] {
            tail.consider(&unwrap_line("s", Stream::Stderr, line), line);
        }
        assert_eq!(
            tail.join(),
            "error: list the issues\n\
             caused by: HTTP 401\n\
             search failed; skipping scope\n\
             429 from upstream; backing off"
        );
    }

    /// With `RUST_BACKTRACE` in the environment a panic is followed by
    /// its frames, and keeping the last lines of the panic kept only
    /// frames. The panic ends where its backtrace starts, and the frames
    /// stay in the run store.
    #[test]
    fn error_tail_leaves_the_backtrace_out() {
        let mut tail = ErrorTail::default();
        let mut lines = vec![
            r#"{"level":"WARN","fields":{"message":"an entry was skipped"},"target":"takeout"}"#
                .to_string(),
            "thread 'main' (15274739) panicked at src/ingest/mdl_html.rs:89:23:".into(),
            "start byte index 48 is not a char boundary".into(),
            "stack backtrace:".into(),
        ];
        for i in 0..ErrorTail::KEEP * 2 {
            lines.push(format!("  {i:>2}: datalib_etl_takeout::ingest::frame_{i}"));
            lines.push(format!("             at ./src/ingest/mdl_html.rs:{i}:5"));
        }
        lines.push(
            "note: Some details are omitted, run with `RUST_BACKTRACE=full` for a verbose backtrace."
                .into(),
        );
        for line in &lines {
            tail.consider(&unwrap_line("s", Stream::Stderr, line), line);
        }
        assert_eq!(
            tail.join(),
            "thread 'main' (15274739) panicked at src/ingest/mdl_html.rs:89:23:\n\
             start byte index 48 is not a char boundary\n\
             an entry was skipped"
        );
    }

    /// A step that exits on SIGINT with a `cancelled` outcome is told
    /// apart from one that fell over: its message says it stopped, not
    /// that it exited with 130.
    #[tokio::test]
    async fn a_cancelled_subprocess_says_it_stopped() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "gmail/ingest",
            sh(r#"
                echo '{"level":"INFO","fields":{"message":"interrupt checkpoint: ok"}}' >&2
                echo '{"event":"outcome","failure":"cancelled"}'
                exit 130
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        let step = rep.step("gmail/ingest");
        assert_eq!(
            (step.outcome, step.failure),
            (RunState::Stopped, Some(FailureKind::Cancelled))
        );
        assert_eq!(
            step.error.as_deref(),
            Some("step gmail/ingest stopped when asked to")
        );
    }

    /// A stopped Slack download's message carried the rate-limit warnings
    /// it had retried through, and a stopped embed the GPU warning it had
    /// started with, so each read as the reason the step ended.
    #[tokio::test]
    async fn a_stopped_step_says_only_that_it_stopped() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "slack/ingest",
            sh(r#"
                echo '{"level":"WARN","fields":{"message":"HTTP 429 from slack: waiting 10.0s"}}' >&2
                echo '[node-llama-cpp] error compiling source' >&2
                echo '{"event":"outcome","failure":"cancelled"}'
                exit 130
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let rep = Runner::new(root.path()).run(&g).await.unwrap();
        assert_eq!(
            rep.step("slack/ingest").error.as_deref(),
            Some("step slack/ingest stopped when asked to")
        );
    }

    #[tokio::test]
    async fn subprocess_failure_classification_and_stderr_tail() {
        let root = tempfile::tempdir().unwrap();
        let spec = StepSpec::new(
            "bad/raw",
            sh(r#"
                echo '{"event":"outcome","failure":"rate_limited"}'
                echo "429 too many requests" >&2
                exit 3
            "#),
        );
        let g = Graph::build(vec![spec]).unwrap();
        // One retry round-trip happens (rate_limited is retryable) —
        // zero backoff keeps the test fast.
        let r = Runner::new(root.path()).retry(crate::supervisor::tick::RetryPolicy {
            backoff: std::time::Duration::ZERO,
            rate_limited_attempts: 2,
            ..Default::default()
        });
        let rep = r.run(&g).await.unwrap();
        let step = rep.step("bad/raw");
        assert_eq!(
            (step.outcome, step.failure),
            (RunState::Failed, Some(FailureKind::RateLimited))
        );
        assert_eq!(step.attempts, 2);
        assert!(
            step.error
                .as_deref()
                .unwrap()
                .contains("429 too many requests"),
            "{:?}",
            step.error
        );
    }
}
