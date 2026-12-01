//! The step contract: what a step declares ([`StepSpec`]), how it is
//! invoked ([`StepRun`], [`StepCtx`]), and what it reports back
//! ([`StepOutcome`] / [`StepError`]).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::artifact::ArtifactPath;
use crate::events::StepProgress;

pub type StepId = String;

/// A verb the runner may append to a step's argv, as `--<verb>`, when the
/// step's program declares it (`docs/dev/step_protocol.md` § Verbs).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Deserialize,
    Serialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Verb {
    /// Empty what the step wrote. A program that does not take it has its
    /// step's directory deleted by the runner instead.
    Reset,
    /// Each time the runner starts: bring what the step wrote to this
    /// program's shape, or say it cannot.
    Prepare,
    /// Give back disk, dropping history nothing reads.
    Compact,
    /// Give back disk, keeping every version.
    Collect,
    /// Before anything runs: say whether the step would run its params as
    /// written, and write nothing.
    Check,
}

impl Verb {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// The argv word the step is sent.
    pub fn flag(self) -> String {
        format!("--{}", self.as_str())
    }
}

/// A step declaration.
#[derive(Debug, Clone)]
pub struct StepSpec {
    /// Identity, and the tree this step writes: `<data_root>/<id>/`.
    /// Unique across the config, which is what makes single-writer true
    /// by construction.
    pub id: StepId,
    /// The ids of the steps this one reads. Every entry must name a
    /// declared step; the loader refuses anything else.
    pub inputs: Vec<ArtifactPath>,
    /// Whether its `inputs` named anything as written. A pattern that
    /// matches no step leaves `inputs` empty, and the step is still a
    /// fan-in with nothing to read yet, not a source.
    pub inputs_written: bool,
    /// How to run it. In-process today; a spawned subprocess under the
    /// same contract.
    pub run: StepRun,
    /// Optional author-declared version of the step's own behavior,
    /// for steps whose output can change without their command line
    /// changing — a renderer whose formatting was reworked, say. It
    /// feeds the fingerprint, so bumping it re-runs the step once.
    /// Most steps leave this `None`: `params` is already in the
    /// fingerprint.
    pub code_version: Option<String>,
    /// The verbs its program takes, from the program's `[[programs]]`
    /// entry (`docs/dev/step_protocol.md` § Verbs). Not in the
    /// fingerprint: it says which verbs the runner may append to the
    /// step's command, not what the step makes.
    pub verbs: std::collections::BTreeSet<Verb>,
    /// Whether a consumer may read this step's output *while it is still
    /// being written* — P2 in
    /// `datalib/backend/dag/README.md` § "What a sink owes its consumers".
    ///
    /// Default `false`, and deliberately so: most sinks cannot, and the
    /// failure when they cannot is a consumer acting on a torn read rather
    /// than anything that looks like an error. A step earns this by having
    /// a sink that can hand out a stable view under a live writer — a
    /// doltlite store does, an index rewritten in place does not.
    ///
    /// Not in `fingerprint_material`: it changes when a consumer may run,
    /// never what this step produces, so flipping it should not re-run
    /// anything.
    pub streams_output: bool,
    /// Whether this step reads its inputs at a pinned commit. One that does
    /// not — it reads files off disk — must not overlap with a writer of
    /// what it reads, in either order. Not in the fingerprint, for the same
    /// reason as `streams_output`.
    pub reads_pinned: bool,
    /// Whether it starts only once nothing upstream of it is running or
    /// about to (`start = "after_inputs_settle"`): it reads every streaming
    /// producer as one that does not stream. Not in the fingerprint either.
    pub waits_for_settled_inputs: bool,
    /// The named locks it holds while it runs (`supervisor::locks`);
    /// `None` for the default one its shape gives it. Not in the
    /// fingerprint: it changes when the step may run, not what it makes.
    pub locks: Option<Vec<(String, crate::supervisor::locks::Hold)>>,
    /// The `[[groups]]` entry its id's first part names, when one does.
    /// Labels what the step reports; the runner does nothing else with it.
    pub group: Option<String>,
}

impl StepSpec {
    /// Everything about this step except the *contents* of what it
    /// reads, as the bytes its fingerprint is taken over: its id (which
    /// is also the tree it writes), the command it runs and the params
    /// it gets, its environment overrides, and the step ids it declares
    /// as inputs — since editing an `inputs =` line changes what the
    /// step is.
    pub fn fingerprint_material(&self) -> String {
        let mut m = String::new();
        m.push_str(&self.id);
        m.push('\u{1}');
        for i in &self.inputs {
            m.push_str(i.as_str());
            m.push('\u{2}');
        }
        m.push('\u{1}');
        m.push_str(self.code_version.as_deref().unwrap_or(""));
        m.push('\u{1}');
        match &self.run {
            StepRun::InProcess(_) => m.push_str("in-process"),
            StepRun::Subprocess { argv, env, params } => {
                for a in argv {
                    m.push_str(a);
                    m.push('\u{2}');
                }
                m.push('\u{1}');
                m.push_str(params.as_deref().unwrap_or(""));
                m.push('\u{1}');
                for (k, v) in env {
                    m.push_str(k);
                    m.push('=');
                    m.push_str(v);
                    m.push('\u{2}');
                }
            }
        }
        m
    }

    pub fn new(id: impl Into<String>, run: StepRun) -> Self {
        Self {
            id: id.into(),
            inputs: Vec::new(),
            inputs_written: false,
            run,
            code_version: None,
            verbs: std::collections::BTreeSet::new(),
            streams_output: false,
            reads_pinned: true,
            waits_for_settled_inputs: false,
            locks: None,
            group: None,
        }
    }

    /// Whether its real input is outside the graph (a download, an
    /// import): it declared no inputs at all.
    pub fn is_source(&self) -> bool {
        self.inputs.is_empty() && !self.inputs_written
    }

    /// The one tree this step writes, which is its id. Panics only on
    /// an id that never passed the loader's validation.
    pub fn output(&self) -> ArtifactPath {
        ArtifactPath::parse(&self.id).expect("step id is a valid artifact path")
    }

    pub fn code_version(mut self, v: impl Into<String>) -> Self {
        self.code_version = Some(v.into());
        self
    }

    /// Declare that this step's output can be read while it is being
    /// written, so consumers may be dispatched on its checkpoints.
    pub fn streams_output(mut self) -> Self {
        self.streams_output = true;
        self
    }

    /// Whether its program takes `verb`.
    pub fn takes(&self, verb: Verb) -> bool {
        self.verbs.contains(&verb)
    }

    pub fn input(mut self, id: &str) -> Self {
        self.inputs
            .push(ArtifactPath::parse(id).expect("input step id"));
        self
    }
}

pub type StepFuture = Pin<Box<dyn Future<Output = Result<StepOutcome, StepError>> + Send>>;
pub type StepFn = Arc<dyn Fn(StepCtx) -> StepFuture + Send + Sync>;

/// How a step is executed. The contract is identical either way; the
/// subprocess variant buys isolation and language-independence.
#[derive(Clone)]
pub enum StepRun {
    InProcess(StepFn),
    Subprocess {
        argv: Vec<String>,
        env: BTreeMap<String, String>,
        /// The entry's `params` subtree as JSON. Handed to the child in
        /// a file only its owner can read, never on argv: params carry
        /// tokens and device ids, and argv is visible to every user on
        /// the machine through `ps`.
        params: Option<String>,
    },
}

impl StepRun {
    pub fn in_process<F, Fut>(f: F) -> Self
    where
        F: Fn(StepCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<StepOutcome, StepError>> + Send + 'static,
    {
        StepRun::InProcess(Arc::new(move |ctx| Box::pin(f(ctx))))
    }
}

impl std::fmt::Debug for StepRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StepRun::InProcess(_) => f.write_str("InProcess(..)"),
            StepRun::Subprocess { argv, .. } => write!(f, "Subprocess({argv:?})"),
        }
    }
}

/// Where a step says it sealed part of its output, so a consumer could
/// start on it before the step finishes.
///
/// One mechanism for both kinds of step: an in-process step calls
/// [`StepCtx::checkpoint`] directly, and `run_subprocess` calls it when a
/// child's NDJSON carries a `checkpoint` event. Cloneable and cheap, and
/// [`CheckpointSink::disconnected`] is a working sink that drops
/// everything — which is what a step invoked outside the scheduler gets.
#[derive(Clone, Default, Debug)]
pub struct CheckpointSink(Option<tokio::sync::mpsc::UnboundedSender<StepSignal>>);

/// Something a running step tells the scheduler, as opposed to the event
/// stream. These change what the runner *does* next, not just what it shows.
#[derive(Debug, Clone)]
pub enum StepSignal {
    /// What this step's sink can do. Sent once, as the step starts.
    Capabilities { step: StepId, streams_output: bool },
    /// The step sealed its output at `version` and is still running;
    /// `rows` is what the seal added, when the step counted.
    Checkpoint {
        step: StepId,
        version: String,
        rows: Option<u64>,
    },
    /// The step's running process has read `rows` of what `from` sealed:
    /// its `read{from=…}` metric, which the runner counts against the
    /// queue it keeps for the step from that producer.
    Read {
        step: StepId,
        from: String,
        rows: u64,
    },
}

impl CheckpointSink {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<StepSignal>) -> Self {
        Self(Some(tx))
    }

    /// Sends nothing. Not an error: a step run outside a scheduler --
    /// a test, a one-shot CLI invocation -- has nobody to tell.
    pub fn disconnected() -> Self {
        Self(None)
    }

    pub fn send(&self, step: &StepId, version: &str, rows: Option<u64>) {
        self.signal(StepSignal::Checkpoint {
            step: step.clone(),
            version: version.to_string(),
            rows,
        });
    }

    pub fn read(&self, step: &StepId, from: &str, rows: u64) {
        self.signal(StepSignal::Read {
            step: step.clone(),
            from: from.to_string(),
            rows,
        });
    }

    /// Say what this step's sink can do. See [`StepSignal::Capabilities`].
    pub fn declare(&self, step: &StepId, streams_output: bool) {
        self.signal(StepSignal::Capabilities {
            step: step.clone(),
            streams_output,
        });
    }

    /// Best-effort. A closed receiver means the run is already tearing
    /// down, and a producer should not fail because nobody is listening.
    fn signal(&self, s: StepSignal) {
        if let Some(tx) = self.0.as_ref() {
            let _ = tx.send(s);
        }
    }
}

/// Everything a running step gets from the scheduler. Steps resolve
/// their own paths under `data_root`; `inputs`/`changed_inputs` let a
/// step narrow its work to what actually moved without re-deriving the
/// graph.
#[derive(Clone)]
pub struct StepCtx {
    pub step_id: StepId,
    pub data_root: PathBuf,
    /// Concrete input artifacts, resolved from the step's input
    /// patterns (producer outputs + external artifacts), relative to
    /// `data_root`.
    pub inputs: Vec<ArtifactPath>,
    /// The subset of `inputs` whose version differs from the one this
    /// step consumed at its last success; all of them when it has no
    /// success under its current definition to compare against. Empty
    /// only when nothing moved.
    pub changed_inputs: Vec<ArtifactPath>,
    /// The subset of `inputs` whose producer's most recent run ended
    /// without succeeding: what the step reads of them is what they
    /// committed before that.
    pub failed_inputs: Vec<ArtifactPath>,
    /// The version of each input this invocation was started against,
    /// by input path: what it reads, as far as the runner knows. An input
    /// with no version yet is left out.
    pub reads: BTreeMap<String, String>,
    /// Progress/log emitter, already tagged with this step's id.
    pub progress: StepProgress,
    /// Where to report a seal. See [`StepCtx::checkpoint`].
    pub checkpoint: CheckpointSink,
    pub stop: StopSignal,
}

/// How the host tells one invocation to stop at its next consistent
/// point. A subprocess step gets SIGINT on its own process group, and
/// SIGKILL on it if it is still there after `grace`; an in-process step
/// may await [`StopSignal::requested`].
#[derive(Clone, Debug)]
pub struct StopSignal {
    rx: Option<tokio::sync::watch::Receiver<bool>>,
    pub grace: std::time::Duration,
}

/// How long a subprocess step has to checkpoint and exit after its
/// SIGINT before its process group is killed.
pub const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(15);

impl Default for StopSignal {
    fn default() -> Self {
        Self::never()
    }
}

impl StopSignal {
    pub fn new(rx: tokio::sync::watch::Receiver<bool>) -> Self {
        Self {
            rx: Some(rx),
            grace: STOP_GRACE,
        }
    }

    pub fn never() -> Self {
        Self {
            rx: None,
            grace: STOP_GRACE,
        }
    }

    pub fn with_grace(self, grace: std::time::Duration) -> Self {
        Self { grace, ..self }
    }

    pub fn is_requested(&self) -> bool {
        self.rx.as_ref().is_some_and(|rx| *rx.borrow())
    }

    /// Resolves once a stop has been asked for; never, for a signal made
    /// with [`StopSignal::never`] or whose sender is gone.
    pub async fn requested(&mut self) {
        match self.rx.as_mut() {
            Some(rx) => {
                if rx.wait_for(|stop| *stop).await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
            None => std::future::pending().await,
        }
    }
}

impl StepCtx {
    pub fn path(&self, artifact: &ArtifactPath) -> PathBuf {
        self.data_root.join(artifact.as_str())
    }

    pub fn path_str(&self, rel: &str) -> PathBuf {
        self.data_root.join(rel)
    }

    /// Say that this step's output is readable up to `version`.
    ///
    /// Only call it where the output is *consistent* — a consumer may be
    /// dispatched against it immediately. A step whose output cannot be
    /// read while it is being written must never call this; that is P2 of
    /// the sink contract, and it is declared by
    /// [`StepSpec::streams_output`].
    pub fn checkpoint(&self, version: &str) {
        self.checkpoint.send(&self.step_id, version, None);
    }

    /// A seal that says how many rows it added, so the runner can keep a
    /// queue depth for the consumers.
    pub fn checkpoint_rows(&self, version: &str, rows: u64) {
        self.checkpoint.send(&self.step_id, version, Some(rows));
    }

    /// Say how many rows of what `from` sealed this process has read, so
    /// the runner drains this step's `queued{from=…}` as it goes. A
    /// subprocess step says it as its `read{from=…}` metric.
    pub fn read_from(&self, from: &str, rows: u64) {
        self.checkpoint.read(&self.step_id, from, rows);
    }

    /// Report whether this step's output may be read while it is being
    /// written. Subprocess steps say it on the wire; the scheduler forwards
    /// it here. See [`StepSpec::streams_output`].
    pub fn declare_streams_output(&self, streams: bool) {
        self.checkpoint.declare(&self.step_id, streams);
    }
}

/// Per-output report: the content version of this artifact now.
/// `path` must be one of the step's declared outputs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactState {
    pub path: ArtifactPath,
    /// Content version the step vouches for.
    /// Must be a function of the output's *content* — a dolt commit hash, a
    /// row-set hash — so two runs over the same data report the same string
    /// and the scheduler can derive "unchanged". A timestamp does not
    /// qualify. Opaque otherwise: it is only ever compared for equality.
    pub version: String,
    /// Rows this output gained since the step's last checkpoint (or in
    /// all, if it never sealed), when the step counted. The last segment
    /// of a consumer's queue.
    pub rows: Option<u64>,
}

impl ArtifactState {
    pub fn versioned(path: &ArtifactPath, version: impl Into<String>) -> Self {
        Self {
            path: path.clone(),
            version: version.into(),
            rows: None,
        }
    }

    pub fn with_rows(mut self, rows: u64) -> Self {
        self.rows = Some(rows);
        self
    }
}

/// What a successful step reports. A declared output missing from
/// `outputs` means "I have nothing to say about this one" — the
/// scheduler content-hashes it instead. That is always correct and
/// always slower, so first-party steps report a version for every
/// output they declare.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StepOutcome {
    #[serde(default)]
    pub outputs: Vec<ArtifactState>,
    /// What it reports from `--prepare`: what it wrote is in a shape it
    /// cannot reach in place, so it has to run again (`step_protocol.md`
    /// § Prepare). Always false for a run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_rerun: bool,
    /// What it reports from `--collect` or `--compact`: how big its store was
    /// before and after (`step_protocol.md` § Compact and collect). `None`
    /// for a run, and for a step with no store to shrink.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_bytes: Option<StoreBytes>,
    /// What it reports from `--check`: what it would run as written but is
    /// probably a mistake, such as a param that does nothing
    /// (`step_protocol.md` § Check). Empty for a run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// How the step's process ended, when it was one (an in-process
    /// step has no exit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<Exit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreBytes {
    pub before: u64,
    pub after: u64,
}

/// How a subprocess ended: an exit code when it exited, the signal
/// when one ended it. What the runner saw in `wait(2)`, kept apart from
/// the failure's classification so the `invocations` row says both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl From<std::process::ExitStatus> for Exit {
    fn from(status: std::process::ExitStatus) -> Self {
        #[cfg(unix)]
        let signal = {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        };
        #[cfg(not(unix))]
        let signal = None;
        Exit {
            code: status.code(),
            signal,
        }
    }
}

/// Failure classification — the part of a failure the scheduler acts
/// on. The mapping to a retry policy lives in the scheduler; the step
/// only says *which kind* this is.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum FailureKind {
    /// Try again soon (network blips, lock contention).
    Transient,
    /// Try again later, with backoff (HTTP 429 and friends).
    RateLimited,
    /// Fail fast; a human must fix credentials.
    Auth,
    /// Fail fast; the OS refused to let the app read a file the config
    /// names (macOS privacy), and a human must grant access again.
    Permission,
    /// The input/data is bad; retrying won't help. Fails this step
    /// (poisoning its subtree), not the graph.
    Data,
    /// The run was cancelled from outside.
    Cancelled,
    /// The step gave up with work still owed: what it got is committed
    /// and its dependents read it, and the rest waits for the next run.
    /// Not retried, since the step's own retries are what ran out.
    Incomplete,
    /// What it reports from `--prepare`: what it wrote is in a shape this
    /// program cannot use, a newer build's. The runner turns the step off
    /// until a later start runs its `--prepare` and it does not refuse.
    Incompatible,
}

impl FailureKind {
    /// The wire spelling a step writes on its `outcome` line, and the
    /// one a request's `request_steps` rows keep.
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<FailureKind> {
        s.parse().ok()
    }
}

/// A step failure. Because steps are incremental, a failed step may
/// still have committed partial output — `outputs` reports that, so
/// the scheduler records the new versions even though the step failed,
/// and its dependents read them this run.
#[derive(Debug)]
pub struct StepError {
    pub kind: FailureKind,
    pub error: anyhow::Error,
    pub outputs: Vec<ArtifactState>,
    /// See [`StepOutcome::exit`].
    pub exit: Option<Exit>,
}

impl StepError {
    pub fn new(kind: FailureKind, error: impl Into<anyhow::Error>) -> Self {
        Self {
            kind,
            error: error.into(),
            outputs: Vec::new(),
            exit: None,
        }
    }
    pub fn with_outputs(mut self, outputs: Vec<ArtifactState>) -> Self {
        self.outputs = outputs;
        self
    }
    pub fn with_exit(mut self, exit: Exit) -> Self {
        self.exit = Some(exit);
        self
    }
}

impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {:#}", self.kind, self.error)
    }
}

impl std::error::Error for StepError {}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::VariantArray;

    /// A step writes the kind on its outcome line through serde and the
    /// runner reports it through `as_str`; a new kind spelled two ways
    /// would read back as unknown.
    #[test]
    fn failure_kind_as_str_matches_the_serde_spelling() {
        for &v in FailureKind::VARIANTS {
            let serde = serde_json::to_value(v).unwrap();
            assert_eq!(serde.as_str(), Some(v.as_str()), "{v:?}");
            assert_eq!(FailureKind::parse(v.as_str()), Some(v));
        }
    }
}
