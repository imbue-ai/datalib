//! The runner's settings and the pieces of a round that are not the
//! decision: retries, recording an outcome in the loop's store, the
//! consumers' queue depth, reset. The round itself is
//! `supervisor/round.rs`; what starts when is `supervisor/tick.rs`.
//!
//! The scheduling rules — what a run selects, what makes a step stale, and
//! why a version is reported rather than measured — are in the crate README.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use datalib_config::Verb;

use crate::events::{Event, EventSink, NoopSink, StepProgress};
use crate::needed_files::{Models, Needs};
use crate::step::{
    ArtifactState, FailureKind, StepCtx, StepError, StepId, StepOutcome, StepRun, StepSpec,
    StopSignal,
};
use crate::subprocess::Shrink;
use crate::Graph;
use datalib_step_graph::Command;
use datalib_supervisor_store::record::{LastInvocation, LoopState};
use datalib_supervisor_store::run_state::RunState;

/// What the loop starts an invocation for: the open requests it serves,
/// or the one job, and the `DATALIB_DAG_NOW` that gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Serves {
    pub requests: Vec<String>,
    pub now: String,
}

/// The variables one invocation is handed on top of the loop's
/// environment: its id, under its own name and the name it had before,
/// and its "now".
pub(crate) fn invocation_env(
    base: &BTreeMap<String, String>,
    models: &Models,
    invocation: &str,
    now: &str,
) -> BTreeMap<String, String> {
    let mut env = base.clone();
    // The folder the runner puts a `needs_file` in, so the step finds it
    // there (docs/dev/step_protocol.md §"Files your runs read").
    if let Ok(dir) = &models.dir {
        env.insert(
            datalib_runtime::models::MODELS_DIR_ENV.into(),
            dir.to_string_lossy().into_owned(),
        );
    }
    env.insert(
        datalib_step_protocol::env::DATALIB_DAG_INVOCATION_ID.into(),
        invocation.into(),
    );
    env.insert(
        datalib_step_protocol::env::DATALIB_DAG_RUN_ID.into(),
        invocation.into(),
    );
    env.insert(
        datalib_step_protocol::env::DATALIB_DAG_NOW.into(),
        now.into(),
    );
    env
}

/// A fresh invocation id. UUID v7, so ids sort in the order the
/// invocations started while still being unique by construction.
pub fn new_invocation_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

use crate::supervisor::tick::RetryPolicy;

pub struct Runner {
    pub data_root: PathBuf,
    /// Slots for named locks, over what the config declares: what
    /// `--parallelism N` sets for `network` and `cpu`.
    pub lock_slots: BTreeMap<String, usize>,
    pub sink: Arc<dyn EventSink>,
    pub retry: RetryPolicy,
    /// Extra environment applied to every subprocess step, such as `PATH`
    /// with the binary dir prepended; each invocation's own id and "now"
    /// go on top. A step's own `env:` entries win on key collision.
    /// [`Runner::run_forever`] builds it again from the host before each
    /// tick that starts something.
    child_env: std::sync::RwLock<Arc<BTreeMap<String, String>>>,
    /// Every invocation's `DATALIB_DAG_NOW`, in place of the time its
    /// request was opened: for fixtures, whose output must not depend on
    /// the day they were built.
    pub now: Option<String>,
    /// Flipped to `true` to stop the round: running steps get SIGINT on
    /// their process group and nothing new starts.
    pub stop: Option<tokio::sync::watch::Receiver<bool>>,
    /// How long a stopped subprocess step has before it is killed.
    pub stop_grace: std::time::Duration,
    /// Where the loop re-reads its graph while it runs. `None` keeps the
    /// graph it was started with for the whole run.
    pub reload: Option<Arc<dyn crate::supervisor::reload::GraphSource>>,
    /// How long the loop hears no announcement before it looks at its
    /// store anyway (`supervisor::announce`).
    pub backstop: Duration,
    /// Where the files a step's `--prepare` names go, and where they come
    /// from (`crate::needed_files`).
    pub models: Arc<Models>,
}

impl Runner {
    pub fn new(data_root: impl Into<PathBuf>) -> Self {
        Self {
            data_root: data_root.into(),
            lock_slots: BTreeMap::new(),
            sink: Arc::new(NoopSink),
            retry: RetryPolicy::default(),
            child_env: Default::default(),
            now: None,
            stop: None,
            stop_grace: crate::step::STOP_GRACE,
            reload: None,
            backstop: datalib_supervisor_store::announce::BACKSTOP,
            models: Arc::new(Models::from_env()),
        }
    }

    pub fn models(mut self, models: Models) -> Self {
        self.models = Arc::new(models);
        self
    }

    pub fn stop_on(mut self, rx: tokio::sync::watch::Receiver<bool>) -> Self {
        self.stop = Some(rx);
        self
    }

    pub fn sink(mut self, sink: Arc<dyn EventSink>) -> Self {
        self.sink = sink;
        self
    }

    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn child_env(self, env: BTreeMap<String, String>) -> Self {
        self.set_steps_env(Arc::new(env));
        self
    }

    pub fn pin_now(mut self, now: Option<String>) -> Self {
        self.now = now;
        self
    }

    /// The `DATALIB_DAG_NOW` of an invocation whose oldest request (or
    /// job) was opened at `opened_at`, to the second as a step reads it;
    /// the pinned one when there is one.
    pub(crate) fn now_for(&self, opened_at: Option<&str>) -> String {
        if let Some(now) = &self.now {
            return now.clone();
        }
        let at = opened_at
            .and_then(|s| datalib_time::parse_strict(s).ok())
            .unwrap_or_else(datalib_time::IsoOffsetTimestamp::now_local);
        at.to_rfc3339_secs()
    }

    /// The environment a step started now gets on top of the host's.
    pub(crate) fn steps_env(&self) -> Arc<BTreeMap<String, String>> {
        self.child_env
            .read()
            .expect("the steps' environment")
            .clone()
    }

    pub(crate) fn set_steps_env(&self, env: Arc<BTreeMap<String, String>>) {
        *self.child_env.write().expect("the steps' environment") = env;
    }

    /// `--parallelism N`: N downloads and N renders at once, whatever the
    /// config says of `network` and `cpu`.
    pub fn parallelism(mut self, n: usize) -> Self {
        for lock in [datalib_config::locks::NETWORK, datalib_config::locks::CPU] {
            self.lock_slots.insert(lock.to_string(), n);
        }
        self
    }

    pub fn reload_from(mut self, source: Arc<dyn crate::supervisor::reload::GraphSource>) -> Self {
        self.reload = Some(source);
        self
    }
}

impl Runner {
    /// `step` reset: invoked once with `--reset` when its program takes
    /// the verb, else its tree deleted. Its index, and the version its
    /// emptied tree is at. Emptied, not gone: what reads it sees a new
    /// version and runs, which is how the emptiness reaches the grid.
    pub(crate) async fn reset_one(
        &self,
        graph: &Graph,
        step: &StepId,
        serves: Serves,
    ) -> Result<(usize, String)> {
        let &i = graph
            .by_id
            .get(step)
            .ok_or_else(|| anyhow::anyhow!("reset {step}: no such step"))?;
        let fingerprint = &graph.fingerprints[i];
        let reported = if graph.steps[i].takes(Verb::Reset) {
            let (_, outcome) = self
                .invoke_once(graph, step, Verb::Reset, serves)
                .await
                .map_err(|e| anyhow::anyhow!("reset {step}: {e}"))?;
            reported_version(&graph.steps[i], fingerprint, &outcome.outputs)?
        } else {
            let tree = self.data_root.join(step);
            match std::fs::remove_dir_all(&tree) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(anyhow::Error::new(e))
                        .with_context(|| format!("reset {step}: delete {}", tree.display()))
                }
            }
            None
        };
        let version = reported.unwrap_or_else(|| {
            fresh_version(fingerprint, &format!("reset-{}", uuid::Uuid::now_v7()))
        });
        Ok((i, version))
    }

    /// `step` invoked once with `how`'s flag: the version it reports, and
    /// its store's size before and after when it had one.
    pub(crate) async fn shrink_one(
        &self,
        graph: &Graph,
        step: &StepId,
        how: Shrink,
        serves: Serves,
    ) -> std::result::Result<(Option<String>, Option<crate::step::StoreBytes>), String> {
        let (i, outcome) = self
            .invoke_once(graph, step, how.verb(), serves)
            .await
            .map_err(|e| e.to_string())?;
        let version = reported_version(&graph.steps[i], &graph.fingerprints[i], &outcome.outputs)
            .map_err(|e| format!("{e:#}"))?;
        Ok((version, outcome.store_bytes))
    }

    /// What `step` reports when run with `verb` appended, outside any run:
    /// its warnings when
    /// it succeeds, its error when it does not, and `Ok(Err)` when its
    /// process could not be started at all.
    pub(crate) async fn invoke_verb(
        &self,
        graph: &Graph,
        step: &StepId,
        verb: Verb,
    ) -> std::result::Result<std::result::Result<Vec<String>, String>, String> {
        let serves = Serves {
            requests: Vec::new(),
            now: self.now_for(None),
        };
        match self.invoke_once(graph, step, verb, serves).await {
            Ok((_, outcome)) => Ok(Ok(outcome.warnings)),
            Err(InvokeError::NotStarted(why)) => Ok(Err(why)),
            Err(e) => Err(e.to_string()),
        }
    }

    /// One invocation of `step` with `verb` appended to its argv, outside
    /// any run of the loop: no retries, no stop. Its params and its inputs
    /// go with it, as with any run.
    async fn invoke_once(
        &self,
        graph: &Graph,
        step: &StepId,
        verb: Verb,
        serves: Serves,
    ) -> std::result::Result<(usize, StepOutcome), InvokeError> {
        let &i = graph
            .by_id
            .get(step)
            .ok_or_else(|| InvokeError::Failed("no such step".to_string()))?;
        let outcome = self
            .verb_task(
                &graph.steps[i],
                &graph.fingerprints[i],
                &graph.resolved_inputs[i],
                verb,
                serves,
            )
            .await?;
        Ok((i, outcome))
    }

    /// [`Runner::invoke_once`] of one step, owning what it needs, so the
    /// loop can run it beside the steps it runs. An invocation of its own,
    /// for what `serves` names. The step's `inputs` go with it, as with a
    /// run: a verb may read what the step reads (the index's `--prepare`
    /// checks the render stores it read).
    pub(crate) fn verb_task(
        &self,
        spec: &crate::step::StepSpec,
        fingerprint: &str,
        inputs: &[crate::ArtifactPath],
        verb: Verb,
        serves: Serves,
    ) -> impl std::future::Future<Output = std::result::Result<StepOutcome, InvokeError>> + Send + 'static
    {
        let spec = spec.clone();
        let inputs = inputs.to_vec();
        let data_root = self.data_root.clone();
        let sink = self.sink.clone();
        let invocation = new_invocation_id();
        let child_env = invocation_env(&self.steps_env(), &self.models, &invocation, &serves.now);
        sink.emit(&Event::InvocationStart {
            step: spec.id.clone(),
            invocation: invocation.clone(),
            group: spec.group.clone(),
            verb: Some(verb),
            requests: serves.requests,
            now: serves.now,
            fingerprint: fingerprint.to_string(),
            reads: BTreeMap::new(),
        });
        async move {
            let StepRun::Subprocess(Command {
                argv,
                env,
                params,
                network,
            }) = &spec.run
            else {
                return Err(InvokeError::Failed("not a subprocess step".to_string()));
            };
            let ctx = StepCtx {
                step_id: spec.id.clone(),
                data_root,
                inputs,
                changed_inputs: vec![],
                failed_inputs: vec![],
                reads: BTreeMap::new(),
                progress: StepProgress::new(spec.id.clone(), sink.clone()),
                checkpoint: crate::step::CheckpointSink::disconnected(),
                stop: StopSignal::never(),
            };
            let argv: Vec<String> = argv.iter().cloned().chain([verb.flag()]).collect();
            sink.emit(&Event::StepStart {
                step: spec.id.clone(),
                attempt: 1,
            });
            let result = crate::subprocess::run_subprocess(
                &argv,
                env,
                params.as_deref(),
                *network,
                &child_env,
                1,
                &ctx,
                &sink,
            )
            .await;
            let error = result.as_ref().err().map(|e| format!("{:#}", e.error));
            let exit = match &result {
                Ok(o) => o.exit,
                Err(e) => e.exit,
            };
            let status = if error.is_none() {
                RunState::Succeeded
            } else {
                RunState::Failed
            };
            sink.emit(&Event::InvocationEnd {
                step: spec.id.clone(),
                invocation,
                status,
                error: error.clone(),
                exit_code: exit.and_then(|x| x.code),
                signal: exit.and_then(|x| x.signal),
                attempts: 1,
            });
            match result {
                Ok(o) => Ok(o),
                Err(e) if e.kind == FailureKind::Incompatible => {
                    Err(InvokeError::Refused(error.unwrap_or_default()))
                }
                // No exit: the process never started (its program is not there).
                Err(e) if e.exit.is_none() => {
                    Err(InvokeError::NotStarted(error.unwrap_or_default()))
                }
                Err(_) => Err(InvokeError::Failed(error.unwrap_or_default())),
            }
        }
    }
}

/// Why a verb's invocation did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InvokeError {
    /// The step refused: what it wrote is a newer program's.
    Refused(String),
    Failed(String),
    /// Its process could not be started.
    NotStarted(String),
}

impl std::fmt::Display for InvokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InvokeError::Refused(why) | InvokeError::Failed(why) | InvokeError::NotStarted(why) => {
                f.write_str(why)
            }
        }
    }
}

/// Who a step is turned off by when it refused `--prepare`: the start of
/// its `turned_off_by`, which the next prepare pass looks for to turn it
/// back on.
pub const REFUSED_PREPARE: &str = "the runner, because the step refused --prepare";

/// Applies what a step reported when run with a verb appended to the
/// loop's in-memory copy of `system/supervisor.sqlite`. A step that
/// reports a new version is recorded at it, so what reads it is stale; one
/// that reports `needs_rerun` is marked so, and the tick treats it as due
/// until it next succeeds. Everything else the store says of the step
/// stands.
pub(crate) fn apply_verb_outcome(
    graph: &Graph,
    i: usize,
    outcome: &StepOutcome,
    state: &mut datalib_supervisor_store::record::LoopState,
) -> Result<()> {
    let version = reported_version(&graph.steps[i], &graph.fingerprints[i], &outcome.outputs)?;
    let entry = state.steps.entry(graph.steps[i].id.clone()).or_default();
    if let Some(version) = version {
        entry.version = Some(version);
    }
    entry.needs_rerun |= outcome.needs_rerun;
    Ok(())
}

/// Why a step's `--prepare` did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareError {
    /// What it wrote is a newer program's; the step is turned off until a
    /// later `--prepare` does not refuse.
    Refused(String),
    Failed(String),
}

/// How one invocation's process ended, as the loop records it.
#[derive(Debug, Clone)]
pub(crate) struct Ended {
    pub outcome: RunState,
    pub failure: Option<FailureKind>,
    pub error: Option<String>,
    pub exit: Option<crate::step::Exit>,
    pub attempts: u32,
}

impl Ended {
    pub fn failed(
        kind: FailureKind,
        error: String,
        exit: Option<crate::step::Exit>,
        attempts: u32,
    ) -> Ended {
        Ended {
            // A cancel is the one failure kind that is not a failure: the
            // person asked for it, and the step did as asked.
            outcome: match kind {
                FailureKind::Cancelled => RunState::Stopped,
                _ => RunState::Failed,
            },
            failure: Some(kind),
            error: Some(error),
            exit,
            attempts,
        }
    }
}

/// A step's invocation ended: its record says how, at once, whether or not
/// it runs again on its producer's next seal.
pub(crate) fn record_end(state: &mut LoopState, id: &StepId, e: &Ended) {
    let stamp = now_stamp();
    let entry = state.steps.entry(id.clone()).or_default();
    let last = entry.last_invocation.get_or_insert_with(|| LastInvocation {
        started_at: stamp.clone(),
        ..Default::default()
    });
    last.finished_at = Some(stamp.clone());
    last.status = e.outcome.as_str().to_string();
    last.attempts = e.attempts;
    last.error = e.error.clone();
    last.failure = e.failure;
    if e.outcome == RunState::Succeeded {
        entry.last_success_at = Some(stamp);
    }
}

/// A request reached a step and ran nothing of it: it was up to date, or
/// blocked. Its record keeps its last invocation's id, which is where the
/// step's log is, and names the requests that reached it.
pub(crate) fn record_unrun(
    state: &mut LoopState,
    id: &StepId,
    outcome: RunState,
    requests: Vec<String>,
) {
    let stamp = now_stamp();
    let entry = state.steps.entry(id.clone()).or_default();
    let last = entry.last_invocation.get_or_insert_with(|| LastInvocation {
        started_at: stamp.clone(),
        ..Default::default()
    });
    last.requests = requests;
    last.finished_at = Some(stamp.clone());
    last.status = outcome.as_str().to_string();
    last.attempts = 0;
    last.error = None;
    last.failure = None;
    if outcome == RunState::SkippedUpToDate {
        entry.last_success_at = Some(stamp);
    }
}

/// To the microsecond, as a request's stamps are: a reader asks whether a
/// step started after a request opened, and the two may share a second.
pub(crate) fn now_stamp() -> String {
    datalib_time::IsoOffsetTimestamp::now_local().to_rfc3339_micros()
}

/// Open a step's record of its invocation as the loop starts it, so a
/// reader can tell "running" from "not reached yet".
pub(crate) fn mark_running(
    state: &mut LoopState,
    id: &StepId,
    stamp: &str,
    invocation: &str,
    serves: &Serves,
) {
    state.steps.entry(id.clone()).or_default().last_invocation = Some(LastInvocation {
        invocation_id: invocation.to_string(),
        requests: serves.requests.clone(),
        started_at: stamp.to_string(),
        finished_at: None,
        status: String::new(),
        attempts: 0,
        error: None,
        failure: None,
    });
}

/// The version a step reported for the tree it writes, with its
/// fingerprint folded in; `None` when it reported none. Reporting on any
/// other tree is a contract violation.
///
/// The fingerprint is folded in because a step reports on its content and
/// cannot know its own definition changed: without it a bumped
/// `code_version` re-runs the step while the version stays the same, and
/// its consumers skip what the new definition wrote.
pub(crate) fn reported_version(
    spec: &StepSpec,
    fingerprint: &str,
    reported: &[ArtifactState],
) -> Result<Option<String>> {
    let output = spec.output();
    let mut version = None;
    for r in reported {
        anyhow::ensure!(
            r.path.as_str() == output.as_str(),
            "step {:?} reported on {:?}, but a step writes only the tree its id names ({:?})",
            spec.id,
            r.path.as_str(),
            output.as_str()
        );
        version = Some(format!("{fingerprint}:{}", r.version));
    }
    Ok(version)
}

/// The version of a step's tree when the step reported none: new every
/// time, so each success reaches its consumers, as `make` would have it
/// with no timestamps to compare.
pub(crate) fn fresh_version(fingerprint: &str, invocation: &str) -> String {
    format!("{fingerprint}:run-{invocation}")
}

/// What each consumer has not read yet, per producer: the seals (a
/// checkpoint, or the producer finishing) recorded after the version the
/// consumer last read, with the rows each added. Published as the
/// consumer's `queued{from=<producer>}` metric — the S of USE, kept by
/// the runner from what producers say, so no store is opened to measure
/// it.
#[derive(Default)]
pub(crate) struct ConsumerQueues {
    /// Per consumer id, per producer id: seals not yet consumed.
    pending: BTreeMap<String, BTreeMap<String, Vec<Seal>>>,
    /// Per consumer, per producer: the version last put on the queue,
    /// consumed or not. A producer reports a seal again until its
    /// consumer has run (a checkpoint arriving while the consumer runs is
    /// dropped by design), and the repeat must not count its rows twice.
    last_seen: BTreeMap<String, BTreeMap<String, String>>,
    /// Per consumer, per producer: the rows taken off the queue so far —
    /// the `dequeued_total{from=<producer>}` running total.
    taken: BTreeMap<String, BTreeMap<String, u64>>,
    /// Per consumer, per producer: the rows the consumer's running process
    /// says it has read of the seals on the queue (its `read{from=…}`),
    /// never more than they hold. Already counted in `taken` and left off
    /// `queued`, so a process that reads one large seal for half an hour
    /// drains its queue as it goes rather than all at once when it ends.
    reading: BTreeMap<String, BTreeMap<String, u64>>,
}

/// One seal as [`ConsumerQueues`] keeps it: the qualified version, and the rows
/// it added if the producer counted.
type Seal = (String, Option<u64>);

impl ConsumerQueues {
    pub(crate) fn sealed(
        &mut self,
        graph: &Graph,
        producer: usize,
        qualified: &str,
        rows: Option<u64>,
        sink: &dyn EventSink,
    ) {
        let p = &graph.steps[producer].id;
        for &c in &graph.dependents[producer] {
            let c = &graph.steps[c].id;
            let seen = self.last_seen.entry(c.clone()).or_default();
            if seen.get(p).map(String::as_str) == Some(qualified) {
                continue;
            }
            seen.insert(p.clone(), qualified.to_string());
            self.pending
                .entry(c.clone())
                .or_default()
                .entry(p.clone())
                .or_default()
                .push((qualified.to_string(), rows));
            self.publish(c, p, sink);
        }
    }

    /// A process of `consumer` finished having read its inputs as of
    /// `consumed`: every seal up to the version it read is off the queue.
    /// A version not among the seals is one recorded before this
    /// `ConsumerQueues` began (a previous run's), or a producer that finished without a
    /// row count; either way, if the producer is done there is nothing
    /// more to come. A producer the graph no longer has is left alone.
    pub(crate) fn consumed(
        &mut self,
        graph: &Graph,
        consumer: usize,
        consumed: &HashMap<String, String>,
        producer_done: impl Fn(usize) -> bool,
        sink: &dyn EventSink,
    ) {
        let c = &graph.steps[consumer].id;
        let mut credited = self.reading.remove(c).unwrap_or_default();
        let producers: Vec<String> = self
            .pending
            .get(c)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for p in producers {
            let Some(&pi) = graph.by_id.get(&p) else {
                continue;
            };
            let out = graph.steps[pi].output().as_str().to_string();
            let Some(read) = consumed.get(&out) else {
                continue;
            };
            let seals = self
                .pending
                .entry(c.clone())
                .or_default()
                .entry(p.clone())
                .or_default();
            let read_up_to = match seals.iter().position(|(v, _)| v == read) {
                Some(idx) => idx + 1,
                None if producer_done(pi) => seals.len(),
                None => 0,
            };
            let rows = rows_of(seals.drain(..read_up_to));
            let already = credited.remove(&p).unwrap_or(0);
            self.take_off(c, &p, rows.saturating_sub(already));
            self.publish(c, &p, sink);
        }
        for p in credited.into_keys() {
            self.publish(c, &p, sink);
        }
    }

    /// A consumer found up to date read everything there was.
    pub(crate) fn cleared(&mut self, graph: &Graph, consumer: usize, sink: &dyn EventSink) {
        let c = &graph.steps[consumer].id;
        let mut credited = self.reading.remove(c).unwrap_or_default();
        let Some(pending) = self.pending.get_mut(c) else {
            return;
        };
        let emptied: Vec<(String, u64)> = pending
            .iter_mut()
            .map(|(p, seals)| (p.clone(), rows_of(std::mem::take(seals).into_iter())))
            .collect();
        for (p, rows) in emptied {
            let already = credited.remove(&p).unwrap_or(0);
            self.take_off(c, &p, rows.saturating_sub(already));
            self.publish(c, &p, sink);
        }
    }

    /// The consumer's running process says it has read `rows` of what
    /// `producer` sealed. What it reads beyond the seals on the queue is
    /// not on the queue, and a smaller figure than it said before takes
    /// nothing back: `dequeued_total` only grows.
    pub(crate) fn read(&mut self, consumer: &str, producer: &str, rows: u64, sink: &dyn EventSink) {
        let on_queue = self
            .pending
            .get(consumer)
            .and_then(|m| m.get(producer))
            .map_or(0, |seals| rows_of(seals.iter().cloned()));
        let read = self
            .reading
            .entry(consumer.to_string())
            .or_default()
            .entry(producer.to_string())
            .or_default();
        let now = rows.min(on_queue);
        if now <= *read {
            return;
        }
        let more = now - *read;
        *read = now;
        self.take_off(consumer, producer, more);
        self.publish(consumer, producer, sink);
    }

    /// A process of `consumer` ended without reading its inputs to the end
    /// (it failed or was stopped): its seals are still owed, all of them,
    /// to the next one. What it read stays counted as taken off.
    pub(crate) fn abandoned(&mut self, graph: &Graph, consumer: usize, sink: &dyn EventSink) {
        let c = &graph.steps[consumer].id;
        for p in self.reading.remove(c).unwrap_or_default().into_keys() {
            self.publish(c, &p, sink);
        }
    }

    fn take_off(&mut self, consumer: &str, producer: &str, rows: u64) {
        *self
            .taken
            .entry(consumer.to_string())
            .or_default()
            .entry(producer.to_string())
            .or_default() += rows;
    }

    /// Both halves of a queue: what is on it, and what has come off.
    fn publish(&self, consumer: &str, producer: &str, sink: &dyn EventSink) {
        let queued: u64 = self
            .pending
            .get(consumer)
            .and_then(|m| m.get(producer))
            .map(|seals| rows_of(seals.iter().cloned()))
            .unwrap_or(0)
            .saturating_sub(
                self.reading
                    .get(consumer)
                    .and_then(|m| m.get(producer))
                    .copied()
                    .unwrap_or(0),
            );
        let taken = self
            .taken
            .get(consumer)
            .and_then(|m| m.get(producer))
            .copied()
            .unwrap_or(0);
        let labels = BTreeMap::from([("from".to_string(), producer.to_string())]);
        for (name, value) in [
            (datalib_metrics::QUEUED, queued),
            (datalib_metrics::DEQUEUED, taken),
        ] {
            sink.emit(&Event::Metric {
                step: consumer.to_string(),
                name: name.to_string(),
                labels: labels.clone(),
                value: value as i64,
            });
        }
    }
}

/// The rows some seals added, counting a seal whose producer did not
/// say as none.
fn rows_of(seals: impl Iterator<Item = Seal>) -> u64 {
    seals.map(|(_, n)| n.unwrap_or(0)).sum()
}

/// What a run needs before its process starts.
pub(crate) enum Before {
    /// `--prepare` has run for the step as the config has it, and named
    /// these files, or none.
    Place(Option<Needs>),
    /// It has not: the loop was already going when the step was added or
    /// changed, or the last one failed.
    Prepare,
}

/// One attempt at a step: one process, or one call of an in-process step,
/// after what `before` says. Whether it is tried again is the tick's to
/// say. Beside how it ended, what `--prepare` reported, if this ran it and
/// it succeeded.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn invoke(
    run: &StepRun,
    ctx: StepCtx,
    attempt: u32,
    retry: &RetryPolicy,
    sink: &Arc<dyn EventSink>,
    child_env: &BTreeMap<String, String>,
    models: &Models,
    before: Before,
) -> (Option<StepOutcome>, Result<StepOutcome, StepError>) {
    sink.emit(&Event::StepStart {
        step: ctx.step_id.clone(),
        attempt,
    });
    let mut prepared = None;
    let res = async {
        let needs = match before {
            Before::Place(needs) => needs,
            Before::Prepare => {
                let outcome = prepare_first(run, &ctx, attempt, sink, child_env).await?;
                Needs::of(&prepared.insert(outcome).needs_files)
            }
        };
        if let Some(needs) = needs {
            crate::needed_files::put_in_place(&ctx.step_id, models, &needs, &ctx.progress).await?;
        }
        run_step(run, &ctx, attempt, sink, child_env, None).await
    }
    .await;
    // A step interrupted mid-request can come back `transient`; trying it
    // again would start it after the stop.
    let res = res.map_err(|mut e| {
        if ctx.stop.is_requested() && retry.max_attempts(e.kind) > 1 {
            e.kind = FailureKind::Cancelled;
        }
        e
    });
    (prepared, res)
}

/// The step's `--prepare`, as part of the run it comes before: its output
/// is in that run's log, and a stop reaches it.
async fn prepare_first(
    run: &StepRun,
    ctx: &StepCtx,
    attempt: u32,
    sink: &Arc<dyn EventSink>,
    child_env: &BTreeMap<String, String>,
) -> Result<StepOutcome, StepError> {
    let ctx = StepCtx {
        changed_inputs: Vec::new(),
        failed_inputs: Vec::new(),
        reads: BTreeMap::new(),
        checkpoint: crate::step::CheckpointSink::disconnected(),
        ..ctx.clone()
    };
    run_step(run, &ctx, attempt, sink, child_env, Some(Verb::Prepare))
        .await
        .map_err(|mut e| {
            e.error = e.error.context("the --prepare that runs before it failed");
            e
        })
}

async fn run_step(
    run: &StepRun,
    ctx: &StepCtx,
    attempt: u32,
    sink: &Arc<dyn EventSink>,
    child_env: &BTreeMap<String, String>,
    verb: Option<Verb>,
) -> Result<StepOutcome, StepError> {
    match run {
        StepRun::InProcess(f) => match verb {
            None => f(ctx.clone()).await,
            Some(_) => Err(StepError::new(
                FailureKind::Data,
                anyhow::anyhow!("not a subprocess step"),
            )),
        },
        StepRun::Subprocess(Command {
            argv,
            env,
            params,
            network,
        }) => {
            let argv: Vec<String> = argv.iter().cloned().chain(verb.map(|v| v.flag())).collect();
            crate::subprocess::run_subprocess(
                &argv,
                env,
                params.as_deref(),
                *network,
                child_env,
                attempt,
                ctx,
                sink,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    /// A runner and the sources a request of its names, run as one.
    struct Subset<'a>(Runner, &'a [&'a str]);

    impl Subset<'_> {
        async fn run(&self, graph: &Graph) -> Result<Report> {
            self.0.run_roots(graph, self.1).await
        }
    }

    use crate::supervisor::round::Report;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;

    use super::*;
    use crate::step::StepOutcome;

    /// Records every event for assertions.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<Event>>);
    impl EventSink for Recorder {
        fn emit(&self, event: &Event) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    fn runner(root: &std::path::Path) -> Runner {
        Runner::new(root).retry(RetryPolicy {
            backoff: Duration::ZERO,
            ..RetryPolicy::default()
        })
    }

    fn download(name: &str, content: Arc<Mutex<String>>, runs: Arc<AtomicU32>) -> StepSpec {
        StepSpec::new(
            format!("{name}/raw"),
            StepRun::in_process(move |ctx: StepCtx| {
                let content = content.clone();
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    let new = content.lock().unwrap().clone();
                    std::fs::write(dir.join("data.txt"), &new).unwrap();
                    ctx.progress.set_length(Some(1));
                    ctx.progress.inc(1);
                    let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                    // Stands in for a real download reporting its raw
                    // store's dolt commit: derived from what was
                    // written, so an unchanged poll reports the same
                    // string without the step having to remember it.
                    let version = blake3::hash(new.as_bytes()).to_hex().to_string();
                    Ok(StepOutcome {
                        outputs: vec![ArtifactState::versioned(&pat, version)],
                        exit: None,
                        needs_rerun: false,
                        read_files: Default::default(),
                        store_bytes: None,
                        warnings: Vec::new(),
                        needs_files: Vec::new(),
                    })
                }
            }),
        )
    }

    fn render(name: &str, runs: Arc<AtomicU32>) -> StepSpec {
        let inp = format!("{name}/raw");
        StepSpec::new(
            format!("{name}/rendered_md"),
            StepRun::in_process(move |ctx: StepCtx| {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    let src = ctx.path(&ctx.inputs[0]).join("data.txt");
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    let text = std::fs::read_to_string(&src)
                        .map_err(|e| StepError::new(FailureKind::Data, e))?;
                    std::fs::write(dir.join("data.md"), text.to_uppercase()).unwrap();
                    Ok(StepOutcome::default())
                }
            }),
        )
        .input(&inp)
    }

    /// The fan-in index step: concatenates every input tree's files
    /// into `unified_grid_and_search_index/grid/index.txt`. Its inputs are named, not
    /// globbed. Counts invocations and remembers `changed_inputs`.
    fn index(runs: Arc<AtomicU32>, seen_changed: Arc<Mutex<Vec<String>>>) -> StepSpec {
        StepSpec::new(
            "unified_grid_and_search_index/grid",
            StepRun::in_process(move |ctx: StepCtx| {
                let runs = runs.clone();
                let seen_changed = seen_changed.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    *seen_changed.lock().unwrap() = ctx
                        .changed_inputs
                        .iter()
                        .map(|a| a.as_str().to_string())
                        .collect();
                    let mut combined = String::new();
                    let mut inputs = ctx.inputs.clone();
                    inputs.sort_by(|a, b| a.as_str().cmp(b.as_str()));
                    for a in &inputs {
                        let mut files: Vec<_> = walkdir::WalkDir::new(ctx.path(a))
                            .into_iter()
                            .filter_map(|e| e.ok())
                            .filter(|e| e.file_type().is_file())
                            .map(|e| e.path().to_path_buf())
                            .collect();
                        files.sort();
                        for f in files {
                            combined.push_str(&std::fs::read_to_string(f).unwrap());
                            combined.push('\n');
                        }
                    }
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("index.txt"), combined).unwrap();
                    Ok(StepOutcome::default())
                }
            }),
        )
        .input("email/rendered_md")
        .input("slack/rendered_md")
    }

    struct Fixture {
        root: tempfile::TempDir,
        slack_content: Arc<Mutex<String>>,
        email_content: Arc<Mutex<String>>,
        runs: BTreeMap<&'static str, Arc<AtomicU32>>,
        index_changed_inputs: Arc<Mutex<Vec<String>>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
                slack_content: Arc::new(Mutex::new("slack v1".to_string())),
                email_content: Arc::new(Mutex::new("email v1".to_string())),
                runs: [
                    "slack/raw",
                    "email/raw",
                    "slack/rendered_md",
                    "email/rendered_md",
                    "unified_grid_and_search_index/grid",
                ]
                .into_iter()
                .map(|k| (k, Arc::new(AtomicU32::new(0))))
                .collect(),
                index_changed_inputs: Arc::default(),
            }
        }

        fn graph(&self) -> Graph {
            Graph::build(vec![
                download(
                    "slack",
                    self.slack_content.clone(),
                    self.runs["slack/raw"].clone(),
                ),
                render("slack", self.runs["slack/rendered_md"].clone()),
                download(
                    "email",
                    self.email_content.clone(),
                    self.runs["email/raw"].clone(),
                ),
                render("email", self.runs["email/rendered_md"].clone()),
                index(
                    self.runs["unified_grid_and_search_index/grid"].clone(),
                    self.index_changed_inputs.clone(),
                ),
            ])
            .unwrap()
        }

        fn run_count(&self, id: &str) -> u32 {
            self.runs[id].load(Ordering::SeqCst)
        }
    }

    // ── streaming dispatch ────────────────────────────────────────────
    //
    // Synthetic steps only: a "producer" that checkpoints on demand and a
    // "consumer" that counts its invocations. No store, no provider, no
    // subprocess — the scheduler's rules are what is under test, and
    // anything real would make a failure ambiguous between the two.

    /// A producer that seals `checkpoints` times, sending each checkpoint
    /// again until an invocation of the consumer has actually observed it.
    ///
    /// The repeating is not test scaffolding — it is what a real producer
    /// does, and it is required by the design: a checkpoint that arrives
    /// while the consumer is already running is **dropped**, so a
    /// producer that sent it once and waited would wait forever. Modeling
    /// that is what makes these assertions deterministic instead of timing
    /// dependent.
    fn streaming_producer(name: &str, batches: u32, passes: Arc<AtomicU32>) -> StepSpec {
        StepSpec::new(
            format!("{name}/raw"),
            StepRun::in_process(move |ctx: StepCtx| {
                let passes = passes.clone();
                async move {
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    for k in 0..batches {
                        std::fs::write(dir.join("data.txt"), format!("batch{k}")).unwrap();
                        while passes.load(Ordering::SeqCst) < k + 1 {
                            ctx.checkpoint(&format!("v{k}"));
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                    }
                    std::fs::write(dir.join("data.txt"), "final").unwrap();
                    let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                    Ok(StepOutcome {
                        outputs: vec![ArtifactState::versioned(&pat, "final")],
                        exit: None,
                        needs_rerun: false,
                        read_files: Default::default(),
                        store_bytes: None,
                        warnings: Vec::new(),
                        needs_files: Vec::new(),
                    })
                }
            }),
        )
        .streams_output()
    }

    /// Counts its invocations; that count is the only thing the tests
    /// assert on.
    fn counting_consumer(id: &str, input: &str, passes: Arc<AtomicU32>) -> StepSpec {
        StepSpec::new(
            id.to_string(),
            StepRun::in_process(move |ctx: StepCtx| {
                let passes = passes.clone();
                async move {
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("out.txt"), "x").unwrap();
                    passes.fetch_add(1, Ordering::SeqCst);
                    Ok(StepOutcome::default())
                }
            }),
        )
        .input(input)
    }

    // Reads whatever `slack/raw` has written and reports a version derived
    // from it, so an early invocation over a new batch is new output.
    fn copying_middle() -> StepSpec {
        StepSpec::new(
            "slack/rendered",
            StepRun::in_process(move |ctx: StepCtx| async move {
                let dir = ctx.path_str(&ctx.step_id);
                std::fs::create_dir_all(&dir).unwrap();
                let read = std::fs::read_to_string(ctx.path_str("slack/raw").join("data.txt"))
                    .unwrap_or_default();
                std::fs::write(dir.join("out.txt"), &read).unwrap();
                let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                let version = blake3::hash(read.as_bytes()).to_hex().to_string();
                Ok(StepOutcome {
                    outputs: vec![ArtifactState::versioned(&pat, version)],
                    exit: None,
                    needs_rerun: false,
                    read_files: Default::default(),
                    store_bytes: None,
                    warnings: Vec::new(),
                    needs_files: Vec::new(),
                })
            }),
        )
        .input("slack/raw")
        .streams_output()
    }

    /// A step that finishes on the version it last sealed moves nothing, so
    /// the consumer that read that seal does not run a second time. The
    /// loop compares the strings, so a step spells one version one way on
    /// both lines.
    #[tokio::test]
    async fn finishing_on_the_version_already_sealed_does_not_run_the_consumer_again() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));
        let producer = StepSpec::new(
            "src/rendered_md",
            StepRun::in_process({
                let passes = passes.clone();
                move |ctx: StepCtx| {
                    let passes = passes.clone();
                    async move {
                        ctx.checkpoint("c1");
                        let deadline = std::time::Instant::now() + Duration::from_secs(10);
                        while passes.load(Ordering::SeqCst) == 0 {
                            assert!(std::time::Instant::now() < deadline, "no pass on the seal");
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "c1")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }
            }),
        )
        .streams_output();
        let graph = Graph::build(vec![
            producer,
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "src/rendered_md",
                passes.clone(),
            ),
        ])
        .unwrap();

        let report = runner(root.path()).run(&graph).await.unwrap();
        assert!(report.all_ok(), "{report:#?}");
        assert_eq!(passes.load(Ordering::SeqCst), 1, "{report:#?}");
    }

    /// What a running consumer says it has read comes off its queue at
    /// once, and its process's end takes off only the rest. Guards the
    /// three ways that could miscount: a figure larger than the queue, a
    /// smaller figure than the one before, and a process that fails.
    #[test]
    fn what_a_running_consumer_reads_comes_off_its_queue_once() {
        let noop = || StepRun::in_process(|_ctx| async { Ok(StepOutcome::default()) });
        let graph = Graph::build(vec![
            StepSpec::new("src/rendered_md", noop()),
            StepSpec::new("unified_grid_and_search_index/grid", noop()).input("src/rendered_md"),
        ])
        .unwrap();
        let (p, c) = (0, 1);
        let (cid, pid) = ("unified_grid_and_search_index/grid", "src/rendered_md");
        let rec = Recorder::default();
        let last = |name: &str| -> Option<i64> {
            rec.0.lock().unwrap().iter().rev().find_map(|e| match e {
                Event::Metric {
                    step,
                    name: n,
                    value,
                    ..
                } if step == cid && n == name => Some(*value),
                _ => None,
            })
        };
        let mut q = ConsumerQueues::default();
        q.sealed(&graph, p, "f:v1", Some(100), &rec);
        q.read(cid, pid, 30, &rec);
        assert_eq!(
            (last("queued"), last("dequeued_total")),
            (Some(70), Some(30))
        );
        q.read(cid, pid, 20, &rec);
        assert_eq!(
            last("dequeued_total"),
            Some(30),
            "a smaller figure took some back"
        );
        q.read(cid, pid, 500, &rec);
        assert_eq!(
            (last("queued"), last("dequeued_total")),
            (Some(0), Some(100))
        );

        // A failed process leaves the seal for the next, whose end takes
        // off what it did not say it read.
        q.abandoned(&graph, c, &rec);
        assert_eq!(last("queued"), Some(100));
        q.read(cid, pid, 10, &rec);
        let consumed = HashMap::from([(pid.to_string(), "f:v1".to_string())]);
        q.consumed(&graph, c, &consumed, |_| false, &rec);
        assert_eq!(
            (last("queued"), last("dequeued_total")),
            (Some(0), Some(200))
        );
    }

    /// The S of USE, from what the producer says: each seal's rows go on
    /// the consumer's queue, and each invocation the consumer completes
    /// takes off everything up to the version it read. The sequence is the
    /// assertion — it has to rise on a seal and fall to zero once the
    /// consumer has caught up, and end at zero when the run does.
    #[tokio::test]
    async fn a_consumers_queue_rises_on_seals_and_drains_as_it_reads() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));
        // Like `streaming_producer`, but each seal says it added 10 rows,
        // and the final outcome says its last segment added 5.
        let producer = {
            let passes = passes.clone();
            StepSpec::new(
                "slack/raw",
                StepRun::in_process(move |ctx: StepCtx| {
                    let passes = passes.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        for k in 0..2u32 {
                            std::fs::write(dir.join("data.txt"), format!("batch{k}")).unwrap();
                            while passes.load(Ordering::SeqCst) < k + 1 {
                                ctx.checkpoint_rows(&format!("v{k}"), 10);
                                tokio::time::sleep(Duration::from_millis(2)).await;
                            }
                        }
                        std::fs::write(dir.join("data.txt"), "final").unwrap();
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "final").with_rows(5)],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };
        let graph = Graph::build(vec![
            producer,
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "slack/raw",
                passes.clone(),
            ),
        ])
        .unwrap();

        let rec = Arc::new(Recorder::default());
        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = r.run(&graph).await.unwrap();
        assert!(report.all_ok(), "{report:#?}");

        let queued: Vec<i64> = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Metric {
                    step,
                    name,
                    labels,
                    value,
                } if step == "unified_grid_and_search_index/grid"
                    && name == "queued"
                    && labels.get("from").map(String::as_str) == Some("slack/raw") =>
                {
                    Some(*value)
                }
                _ => None,
            })
            .collect();
        // A checkpoint sent again while the consumer runs adds the same
        // version again only as a metric refresh, so the exact
        // sequence has repeats; what must hold is the shape.
        assert!(!queued.is_empty(), "no queued metric was published");
        assert!(
            queued.contains(&10),
            "a seal of 10 rows never showed: {queued:?}"
        );
        assert!(
            queued.contains(&5),
            "the outcome's last segment of 5 rows never showed: {queued:?}"
        );
        assert_eq!(
            *queued.last().unwrap(),
            0,
            "the run ended with rows unread: {queued:?}"
        );
        assert!(
            queued.windows(2).any(|w| w[0] > 0 && w[1] == 0),
            "the queue never drained after a pass: {queued:?}"
        );
    }

    /// The point of the whole feature: a consumer runs *before* its
    /// producer has finished, once per checkpoint, plus a last invocation.
    #[tokio::test]
    async fn a_checkpoint_dispatches_the_consumer_before_the_producer_finishes() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));
        let graph = Graph::build(vec![
            streaming_producer("slack", 3, passes.clone()),
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "slack/raw",
                passes.clone(),
            ),
        ])
        .unwrap();

        let rec = Arc::new(Recorder::default());
        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = r.run(&graph).await.unwrap();

        assert!(report.all_ok(), "{report:#?}");
        // Three checkpoints each dispatched an invocation. The fourth is
        // the last one, which runs because the producer's real output
        // version ("final") differs from the last checkpoint's.
        assert_eq!(
            passes.load(Ordering::SeqCst),
            4,
            "expected one pass per checkpoint plus the final pass"
        );
        let checkpoints = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, Event::Checkpoint { .. }))
            .count();
        assert_eq!(checkpoints, 3, "every checkpoint reaches the event stream");
    }

    /// A chain of three. The middle step's early invocation writes new
    /// output, and that output has to reach the last step while the first
    /// is still running: an early invocation that completes is a seal for
    /// the next hop, exactly as a checkpoint is. Without that a chain
    /// streams one hop only -- the first consumer runs early, but nothing
    /// downstream of it moves until it goes terminal, which is after the
    /// producer has finished. For `ingest -> render ->
    /// unified_grid_and_search_index` that means no row reaches the grid
    /// until the download is over.
    #[tokio::test]
    async fn an_early_invocation_that_produced_output_dispatches_its_own_consumers() {
        let root = tempfile::tempdir().unwrap();
        let sink_passes = Arc::new(AtomicU32::new(0));
        // How many times the sink had run by the time the producer
        // finished: the number this test is about.
        let sink_passes_at_producer_end = Arc::new(AtomicU32::new(0));

        // Two batches. After sealing each, wait (bounded, so a regression
        // fails rather than hangs) for the sink to have caught up with it.
        // Each repeated checkpoint is a burst, so a seal is waiting
        // however quick the loop is: a loop that serves seals before joins starves
        // here on every machine, not only on a slow disk.
        let producer = {
            let sink_passes = sink_passes.clone();
            let at_end = sink_passes_at_producer_end.clone();
            StepSpec::new(
                "slack/raw",
                StepRun::in_process(move |ctx: StepCtx| {
                    let sink_passes = sink_passes.clone();
                    let at_end = at_end.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        for k in 0..2u32 {
                            std::fs::write(dir.join("data.txt"), format!("batch{k}")).unwrap();
                            let deadline = std::time::Instant::now() + Duration::from_secs(2);
                            while sink_passes.load(Ordering::SeqCst) < k + 1
                                && std::time::Instant::now() < deadline
                            {
                                for _ in 0..50 {
                                    ctx.checkpoint(&format!("v{k}"));
                                }
                                tokio::time::sleep(Duration::from_millis(2)).await;
                            }
                        }
                        at_end.store(sink_passes.load(Ordering::SeqCst), Ordering::SeqCst);
                        std::fs::write(dir.join("data.txt"), "final").unwrap();
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };
        let middle = copying_middle();
        let graph = Graph::build(vec![
            producer,
            middle,
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "slack/rendered",
                sink_passes.clone(),
            ),
        ])
        .unwrap();

        let report = runner(root.path()).run(&graph).await.unwrap();
        assert!(report.all_ok(), "{report:#?}");
        assert!(
            sink_passes_at_producer_end.load(Ordering::SeqCst) >= 2,
            "the last step ran {} time(s) before the first finished; \
             a middle step's early pass must wake its own consumers",
            sink_passes_at_producer_end.load(Ordering::SeqCst)
        );
    }

    /// A chain of three, the last step two hops from a producer still
    /// running. Once its early invocation ends, its row must read waiting:
    /// the middle step is waiting on the next seal, so a step upstream of
    /// the last one is still running or waiting. Reading it done would
    /// show the index up to date under a render and a download that both
    /// still read Running.
    #[tokio::test]
    async fn the_end_of_a_chain_stays_running_while_its_first_step_runs() {
        let root = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let sink_passes = Arc::new(AtomicU32::new(0));
        let finished_early = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let ended = |events: &[Event]| {
            events.iter().any(|e| {
                matches!(e, Event::InvocationEnd { step, .. }
                    if step == "unified_grid_and_search_index/grid")
            })
        };

        let producer = {
            let (rec, sink_passes, finished_early) =
                (rec.clone(), sink_passes.clone(), finished_early.clone());
            StepSpec::new(
                "slack/raw",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (rec, sink_passes, finished_early) =
                        (rec.clone(), sink_passes.clone(), finished_early.clone());
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.txt"), "batch0").unwrap();
                        // Bounded, so a regression fails rather than hangs.
                        let deadline = std::time::Instant::now() + Duration::from_secs(10);
                        let sink_ran = || {
                            let events = rec.0.lock().unwrap();
                            sink_passes.load(Ordering::SeqCst) >= 1 && ended(events.as_slice())
                        };
                        while !sink_ran() && std::time::Instant::now() < deadline {
                            ctx.checkpoint("v0");
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        let waits = || async {
                            let record =
                                crate::supervisor::recorded::saved_state(&ctx.data_root).await;
                            record
                                .steps
                                .get("unified_grid_and_search_index/grid")
                                .is_some_and(|s| {
                                    s.state
                                        == Some(datalib_supervisor_store::state::StateKind::Waiting)
                                })
                        };
                        while !waits().await && std::time::Instant::now() < deadline {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        finished_early.store(!waits().await, Ordering::SeqCst);
                        std::fs::write(dir.join("data.txt"), "final").unwrap();
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };
        let middle = copying_middle();
        let graph = Graph::build(vec![
            producer,
            middle,
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "slack/rendered",
                sink_passes.clone(),
            ),
        ])
        .unwrap();

        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = r.run(&graph).await.unwrap();
        assert!(report.all_ok(), "{report:#?}");
        assert!(
            ended(rec.0.lock().unwrap().as_slice()),
            "the last step never ran while the first was running"
        );
        assert!(
            !finished_early.load(Ordering::SeqCst),
            "the last step finished while the first was still running"
        );
    }

    /// Without the capability nothing streams, and the consumer runs once.
    /// This is the guard that keeps a sink which cannot be read mid-write
    /// from being read mid-write.
    #[tokio::test]
    async fn a_producer_that_does_not_declare_streams_output_dispatches_nobody_early() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));
        // Same producer, capability removed. One batch only: with no early
        // dispatch its loop that sends each checkpoint again would never
        // see an invocation, so the producer must not depend on one.
        let mut producer = StepSpec::new(
            "slack/raw",
            StepRun::in_process(move |ctx: StepCtx| async move {
                let dir = ctx.path_str(&ctx.step_id);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("data.txt"), "batch0").unwrap();
                for k in 0..3 {
                    ctx.checkpoint(&format!("v{k}"));
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                Ok(StepOutcome {
                    outputs: vec![ArtifactState::versioned(&pat, "final")],
                    exit: None,
                    needs_rerun: false,
                    read_files: Default::default(),
                    store_bytes: None,
                    warnings: Vec::new(),
                    needs_files: Vec::new(),
                })
            }),
        );
        producer.streams_output = false;
        let graph = Graph::build(vec![
            producer,
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "slack/raw",
                passes.clone(),
            ),
        ])
        .unwrap();

        let rec = Arc::new(Recorder::default());
        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = r.run(&graph).await.unwrap();

        assert!(report.all_ok(), "{report:#?}");
        assert_eq!(
            passes.load(Ordering::SeqCst),
            1,
            "no capability means no early dispatch: one final pass only"
        );
        // And it says why, rather than ignoring the checkpoints silently.
        let warned = rec.0.lock().unwrap().iter().any(|e| {
            matches!(e, Event::Log { msg, level: crate::events::LogLevel::Warn, .. }
                if msg.contains("streams_output"))
        });
        assert!(
            warned,
            "a checkpoint on a non-streaming sink must be reported"
        );
    }

    /// At most one instance of a step in flight.
    /// `unified_grid_and_search_index` is a fan-in that every source's
    /// seals start, so two producers checkpointing at once is the ordinary
    /// case — and a second dispatch would put two writers on
    /// one tree, which single-writer-per-file forbids everywhere here.
    #[tokio::test]
    async fn two_producers_checkpointing_never_run_the_consumer_twice_at_once() {
        let root = tempfile::tempdir().unwrap();
        let concurrent = Arc::new(AtomicU32::new(0));
        let max_seen = Arc::new(AtomicU32::new(0));
        let passes = Arc::new(AtomicU32::new(0));

        let consumer = {
            let concurrent = concurrent.clone();
            let max_seen = max_seen.clone();
            let passes = passes.clone();
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (concurrent, max_seen, passes) =
                        (concurrent.clone(), max_seen.clone(), passes.clone());
                    async move {
                        let now = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
                        max_seen.fetch_max(now, Ordering::SeqCst);
                        passes.fetch_add(1, Ordering::SeqCst);
                        // Long enough that a second dispatch would overlap.
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("out.txt"), "x").unwrap();
                        concurrent.fetch_sub(1, Ordering::SeqCst);
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("slack/raw")
            .input("email/raw")
        };

        // Both producers checkpoint repeatedly with no handshake, so the
        // consumer is poked far more often than it can run.
        let chatty = |name: &str| {
            StepSpec::new(
                format!("{name}/raw"),
                StepRun::in_process(move |ctx: StepCtx| async move {
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    for k in 0..25 {
                        std::fs::write(dir.join("data.txt"), format!("b{k}")).unwrap();
                        ctx.checkpoint(&format!("v{k}"));
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                    Ok(StepOutcome {
                        outputs: vec![ArtifactState::versioned(&pat, "final")],
                        exit: None,
                        needs_rerun: false,
                        read_files: Default::default(),
                        store_bytes: None,
                        warnings: Vec::new(),
                        needs_files: Vec::new(),
                    })
                }),
            )
            .streams_output()
        };

        let graph = Graph::build(vec![chatty("slack"), chatty("email"), consumer]).unwrap();
        let report = runner(root.path()).run(&graph).await.unwrap();

        assert!(report.all_ok(), "{report:#?}");
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "two instances of one step ran at once; single-writer-per-file forbids it"
        );
        // Checkpoints arriving while it runs are dropped, not queued, so
        // the invocation count stays far below the 50 checkpoints emitted.
        let n = passes.load(Ordering::SeqCst);
        assert!(
            n < 50,
            "checkpoints must be dropped while the consumer runs, not queued (ran {n} times)"
        );
    }

    /// A seal that arrives while the fan-in runs does not start a second
    /// instance -- that would be a second writer on one tree -- but it is
    /// not dropped either: one more invocation starts as soon as the
    /// current one ends, and reads what the seal reported. Without that,
    /// rows sealed by one source while the index was busy with another
    /// would sit there until the next seal from anyone, or the end of the
    /// run.
    ///
    /// Two producers, forced to interleave: `email` seals only once the
    /// fan-in is inside its invocation over `slack`, and that invocation
    /// waits until the seal has been sent. Both producers then stay alive
    /// until the fan-in has run again -- bounded, so a regression fails
    /// rather than hangs -- and record how many invocations it had made
    /// when they finished.
    #[tokio::test]
    async fn a_seal_arriving_mid_invocation_gets_one_more_invocation_after_it() {
        use std::sync::atomic::AtomicBool;
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));
        let concurrent = Arc::new(AtomicU32::new(0));
        let max_seen = Arc::new(AtomicU32::new(0));
        let in_pass = Arc::new(AtomicBool::new(false));
        let email_sealed = Arc::new(AtomicBool::new(false));
        // The fewest invocations any producer had seen when it finished.
        // The minimum, because a producer giving up its wait and finishing
        // is itself a seal that starts an invocation -- the *other*
        // producer would then see two, and the maximum would pass for the
        // wrong reason.
        let passes_at_producers_end = Arc::new(AtomicU32::new(u32::MAX));

        async fn until(flag: impl Fn() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !flag() && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        let producer = |name: &str, seal_when: Arc<AtomicBool>, sealed: Arc<AtomicBool>| {
            let passes = passes.clone();
            let at_end = passes_at_producers_end.clone();
            StepSpec::new(
                format!("{name}/rendered_md"),
                StepRun::in_process(move |ctx: StepCtx| {
                    let (seal_when, sealed, passes, at_end) = (
                        seal_when.clone(),
                        sealed.clone(),
                        passes.clone(),
                        at_end.clone(),
                    );
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.md"), "rows").unwrap();
                        until(|| seal_when.load(Ordering::SeqCst)).await;
                        ctx.checkpoint("v1");
                        sealed.store(true, Ordering::SeqCst);
                        until(|| passes.load(Ordering::SeqCst) >= 2).await;
                        at_end.fetch_min(passes.load(Ordering::SeqCst), Ordering::SeqCst);
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };
        let always = Arc::new(AtomicBool::new(true));
        let slack = producer("slack", always, Arc::new(AtomicBool::new(false)));
        let email = producer("email", in_pass.clone(), email_sealed.clone());

        let index_step = {
            let (passes, concurrent, max_seen, in_pass, email_sealed) = (
                passes.clone(),
                concurrent.clone(),
                max_seen.clone(),
                in_pass.clone(),
                email_sealed.clone(),
            );
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (passes, concurrent, max_seen, in_pass, email_sealed) = (
                        passes.clone(),
                        concurrent.clone(),
                        max_seen.clone(),
                        in_pass.clone(),
                        email_sealed.clone(),
                    );
                    async move {
                        let now = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
                        max_seen.fetch_max(now, Ordering::SeqCst);
                        // The first invocation waits until email has
                        // sealed, so that seal is guaranteed to arrive while
                        // it runs.
                        if passes.load(Ordering::SeqCst) == 0 {
                            in_pass.store(true, Ordering::SeqCst);
                            until(|| email_sealed.load(Ordering::SeqCst)).await;
                            // The scheduler reads the seal off a channel;
                            // give it a moment to have done so before this
                            // invocation ends.
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("index.txt"), "x").unwrap();
                        passes.fetch_add(1, Ordering::SeqCst);
                        concurrent.fetch_sub(1, Ordering::SeqCst);
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("slack/rendered_md")
            .input("email/rendered_md")
        };

        let graph = Graph::build(vec![slack, email, index_step]).unwrap();
        let rec = Arc::new(Recorder::default());
        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = tokio::time::timeout(Duration::from_secs(15), r.run(&graph))
            .await
            .expect("the run must terminate")
            .unwrap();
        assert!(report.all_ok(), "{report:#?}");
        let trace: Vec<String> = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::StepStart { step, .. } => Some(format!("start {step}")),
                Event::InvocationEnd { step, .. } => Some(format!("end {step}")),
                Event::Checkpoint { step, version, .. } => Some(format!("seal {step} {version}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "two instances of the fan-in ran at once"
        );
        assert!(
            passes_at_producers_end.load(Ordering::SeqCst) >= 2,
            "email's seal landed while the fan-in was busy with slack and was then \
             forgotten: only {} pass(es) had run when the producers finished; \
             events: {trace:#?}",
            passes_at_producers_end.load(Ordering::SeqCst)
        );
    }

    /// Many seals arriving while the fan-in runs collapse into *one*
    /// follow-up invocation, and that invocation reads all of them. Each
    /// producer seals once to get the fan-in started, then five more times
    /// while that first invocation waits; when it ends, exactly one more
    /// invocation runs before the producers finish -- not one per seal,
    /// and not zero -- and the queue the runner keeps per producer goes
    /// from everything sealed during the first invocation straight to
    /// empty.
    #[tokio::test]
    async fn seals_arriving_mid_invocation_collapse_into_one_follow_up_invocation() {
        use std::sync::atomic::AtomicBool;
        const SEALS_EACH: u32 = 5;
        const ROWS_EACH: u64 = 10;
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));
        let concurrent = Arc::new(AtomicU32::new(0));
        let max_seen = Arc::new(AtomicU32::new(0));
        let in_pass = Arc::new(AtomicBool::new(false));
        let sealed = Arc::new(AtomicU32::new(0));
        // Each producer's reading of the invocation count as it finished,
        // after giving a wrongly started third invocation time to show up.
        let slack_saw = Arc::new(AtomicU32::new(0));
        let email_saw = Arc::new(AtomicU32::new(0));
        // Neither producer finishes until both have read the count: a
        // finishing producer publishes a new version, which rightly earns
        // a third invocation, and a sibling still reading would count it.
        let read = Arc::new(AtomicU32::new(0));

        async fn until(flag: impl Fn() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !flag() && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        let producer = |name: &str, saw: Arc<AtomicU32>| {
            let (passes, in_pass, sealed, read) = (
                passes.clone(),
                in_pass.clone(),
                sealed.clone(),
                read.clone(),
            );
            StepSpec::new(
                format!("{name}/rendered_md"),
                StepRun::in_process(move |ctx: StepCtx| {
                    let (passes, in_pass, sealed, saw, read) = (
                        passes.clone(),
                        in_pass.clone(),
                        sealed.clone(),
                        saw.clone(),
                        read.clone(),
                    );
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.md"), "rows").unwrap();
                        // One seal to start the fan-in; every other
                        // arrives while it is busy.
                        ctx.checkpoint_rows("v0", ROWS_EACH);
                        until(|| in_pass.load(Ordering::SeqCst)).await;
                        for k in 1..=SEALS_EACH {
                            ctx.checkpoint_rows(&format!("v{k}"), ROWS_EACH);
                            sealed.fetch_add(1, Ordering::SeqCst);
                        }
                        until(|| passes.load(Ordering::SeqCst) >= 2).await;
                        // An invocation wrongly started per seal would be
                        // dispatched the moment the follow-up ends; give it
                        // room.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        saw.store(passes.load(Ordering::SeqCst), Ordering::SeqCst);
                        read.fetch_add(1, Ordering::SeqCst);
                        until(|| read.load(Ordering::SeqCst) >= 2).await;
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };

        let index_step = {
            let (passes, concurrent, max_seen, in_pass, sealed) = (
                passes.clone(),
                concurrent.clone(),
                max_seen.clone(),
                in_pass.clone(),
                sealed.clone(),
            );
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (passes, concurrent, max_seen, in_pass, sealed) = (
                        passes.clone(),
                        concurrent.clone(),
                        max_seen.clone(),
                        in_pass.clone(),
                        sealed.clone(),
                    );
                    async move {
                        let now = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
                        max_seen.fetch_max(now, Ordering::SeqCst);
                        if passes.load(Ordering::SeqCst) == 0 {
                            in_pass.store(true, Ordering::SeqCst);
                            until(|| sealed.load(Ordering::SeqCst) >= 2 * SEALS_EACH).await;
                            // The seals cross a channel; let the scheduler
                            // read every one before this invocation ends.
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("index.txt"), "x").unwrap();
                        passes.fetch_add(1, Ordering::SeqCst);
                        concurrent.fetch_sub(1, Ordering::SeqCst);
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("slack/rendered_md")
            .input("email/rendered_md")
        };

        let graph = Graph::build(vec![
            producer("slack", slack_saw.clone()),
            producer("email", email_saw.clone()),
            index_step,
        ])
        .unwrap();
        let rec = Arc::new(Recorder::default());
        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = tokio::time::timeout(Duration::from_secs(15), r.run(&graph))
            .await
            .expect("the run must terminate")
            .unwrap();
        assert!(report.all_ok(), "{report:#?}");
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "two fan-in passes overlapped"
        );
        for (name, saw) in [("slack", &slack_saw), ("email", &email_saw)] {
            assert_eq!(
                saw.load(Ordering::SeqCst),
                2,
                "{name}: {SEALS_EACH} seals each from two producers, landing mid-pass, \
                 must wake the fan-in exactly once more",
            );
        }

        // The queue the runner keeps per producer: every seal piles on
        // while the fan-in is busy, and the one follow-up invocation takes
        // the whole pile off in a single step. (The first invocation, as it
        // ends, may take its own starting seal off first, for the producer
        // whose seal dispatched it -- so the pile just before the drain is
        // at least the seals sent while it ran, not exactly all of them.)
        let events = rec.0.lock().unwrap();
        for producer in ["slack/rendered_md", "email/rendered_md"] {
            let mut queued: Vec<i64> = events
                .iter()
                .filter_map(|e| match e {
                    Event::Metric {
                        step,
                        name,
                        labels,
                        value,
                    } if step == "unified_grid_and_search_index/grid"
                        && name == "queued"
                        && labels.get("from").map(String::as_str) == Some(producer) =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .collect();
            queued.dedup();
            let mid_pass = (SEALS_EACH as u64 * ROWS_EACH) as i64;
            assert!(
                queued.contains(&(mid_pass + ROWS_EACH as i64)),
                "{producer}: the queue never held the starting seal plus every mid-pass one: {queued:?}"
            );
            let n = queued.len();
            assert!(
                n >= 2 && queued[n - 1] == 0 && queued[n - 2] >= mid_pass,
                "{producer}: one pass must drain the whole queue in one step, not one seal of it: {queued:?}"
            );

            // Its running total of what came off: it only grows, and once
            // the queue is empty it has taken off everything put on.
            let dequeued: Vec<i64> = events
                .iter()
                .filter_map(|e| match e {
                    Event::Metric {
                        step,
                        name,
                        labels,
                        value,
                    } if step == "unified_grid_and_search_index/grid"
                        && name == datalib_metrics::DEQUEUED
                        && labels.get("from").map(String::as_str) == Some(producer) =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .collect();
            assert!(
                dequeued.windows(2).all(|w| w[0] <= w[1]),
                "{producer}: the dequeued total fell: {dequeued:?}"
            );
            let put_on: i64 = std::iter::once(0)
                .chain(queued.iter().copied())
                .collect::<Vec<_>>()
                .windows(2)
                .map(|w| (w[1] - w[0]).max(0))
                .sum();
            assert_eq!(
                dequeued.last().copied(),
                Some(put_on),
                "{producer}: what came off is not what went on (queue {queued:?})"
            );
        }
    }

    /// A streaming consumer's invocation must not wait behind
    /// `parallelism`. With every
    /// ordinary slot occupied by producers, a consumer that competed for
    /// those slots would never run — losing the whole point of the
    /// feature in exactly the case it exists for.
    #[tokio::test]
    async fn a_streaming_consumer_runs_even_when_every_ordinary_slot_is_busy() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));

        // One producer streams; the others just occupy slots until the
        // streaming consumer has run.
        let mut specs = vec![streaming_producer("slack", 1, passes.clone())];
        for name in ["email", "github", "notion"] {
            // Their own signal, not the producer's semaphore: the producer
            // *consumes* a permit, so sharing one made this a race rather
            // than a wait.
            let ran = passes.clone();
            specs.push(StepSpec::new(
                format!("{name}/raw"),
                StepRun::in_process(move |ctx: StepCtx| {
                    let ran = ran.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.txt"), "x").unwrap();
                        // Hold the ordinary slot until the streaming
                        // consumer has actually run. If streaming competed for these
                        // slots, this would never return.
                        while ran.load(Ordering::SeqCst) == 0 {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        Ok(StepOutcome::default())
                    }
                }),
            ));
        }
        specs.push(counting_consumer(
            "unified_grid_and_search_index/grid",
            "slack/raw",
            passes.clone(),
        ));
        let graph = Graph::build(specs).unwrap();

        let mut r = runner(root.path());
        r = r.parallelism(4); // exactly the number of producers
        let report = tokio::time::timeout(Duration::from_secs(10), r.run(&graph))
            .await
            .expect("a streaming pass competing for ordinary slots would deadlock here")
            .unwrap();

        assert!(report.all_ok(), "{report:#?}");
        assert!(
            passes.load(Ordering::SeqCst) >= 2,
            "the consumer must have run early, while all four slots were held"
        );
    }

    /// The `render -> unified_grid_and_search_index` shape specifically: several producers
    /// that both checkpoint *and* finish at about the same moment.
    ///
    /// Two different code paths can make the fan-in ready — a checkpoint
    /// (streaming dispatch) and `release_dependents` when the last producer
    /// goes terminal — and they can fire in the same scheduler iteration.
    /// The consumer writes one doltlite store, so two instances of it is a
    /// second writer on one file, which this repo forbids everywhere.
    ///
    /// The barrier makes the collision reliable rather than hoping for it:
    /// neither producer returns until both have reached the end.
    #[tokio::test]
    async fn producers_finishing_together_still_run_the_fan_in_one_at_a_time() {
        let root = tempfile::tempdir().unwrap();
        let concurrent = Arc::new(AtomicU32::new(0));
        let max_seen = Arc::new(AtomicU32::new(0));
        let passes = Arc::new(AtomicU32::new(0));
        // 2 producers; `wait()` releases only when both have arrived.
        let barrier = Arc::new(tokio::sync::Barrier::new(2));

        let render = |name: &str, barrier: Arc<tokio::sync::Barrier>| {
            StepSpec::new(
                format!("{name}/rendered_md"),
                StepRun::in_process(move |ctx: StepCtx| {
                    let barrier = barrier.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.md"), "rows").unwrap();
                        // Seal once, then finish in lockstep with the other
                        // producer so the checkpoint-driven dispatch and the
                        // deps-satisfied dispatch race each other.
                        ctx.checkpoint("v1");
                        barrier.wait().await;
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };

        let index_step = {
            let (concurrent, max_seen, passes) =
                (concurrent.clone(), max_seen.clone(), passes.clone());
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (concurrent, max_seen, passes) =
                        (concurrent.clone(), max_seen.clone(), passes.clone());
                    async move {
                        let now = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
                        max_seen.fetch_max(now, Ordering::SeqCst);
                        passes.fetch_add(1, Ordering::SeqCst);
                        // Long enough that an overlapping dispatch overlaps.
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("index.txt"), "x").unwrap();
                        concurrent.fetch_sub(1, Ordering::SeqCst);
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("slack/rendered_md")
            .input("email/rendered_md")
        };

        let graph = Graph::build(vec![
            render("slack", barrier.clone()),
            render("email", barrier),
            index_step,
        ])
        .unwrap();
        let report = tokio::time::timeout(Duration::from_secs(10), runner(root.path()).run(&graph))
            .await
            .expect("the fan-in must not deadlock when both producers finish together")
            .unwrap();

        assert!(report.all_ok(), "{report:#?}");
        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "two instances of the fan-in ran at once; it writes one store, \
             and single-writer-per-file forbids that"
        );
        // It has to actually run: the last invocation sees "final", which no
        // checkpoint reported, so the index is never left stale.
        assert!(
            passes.load(Ordering::SeqCst) >= 1,
            "the fan-in never ran at all"
        );
        let idx = report
            .steps
            .iter()
            .find(|s| s.step == "unified_grid_and_search_index/grid")
            .unwrap();
        assert!(idx.outcome.is_ok(), "{:?}", idx.outcome);
        // And the invocation that followed the first one read *both* finals:
        // the second producer's finish arrived while the fan-in was busy
        // with the first's, and not starting at once is not the same as
        // dropping it.
        let st = crate::supervisor::recorded::saved_state(root.path()).await;
        let read = &st.steps["unified_grid_and_search_index/grid"].reads;
        for producer in ["slack/rendered_md", "email/rendered_md"] {
            assert!(
                read.get(producer).is_some_and(|v| v.ends_with(":final")),
                "the fan-in's last pass never read {producer}'s final output: {read:?}"
            );
        }
    }

    /// A producer *finishing* should start the fan-in, not just a
    /// checkpoint from one.
    ///
    /// With several renders feeding `unified_grid_and_search_index`, the fast ones are done
    /// long before the slow one. Waiting for `remaining_deps` to reach zero
    /// means none of their documents reach the grid until the slowest
    /// source finishes — which for a mirror with one big source is nearly
    /// the whole run.
    ///
    /// Neither producer checkpoints here, deliberately: this is about the
    /// completion path on its own. A render that finishes in under the
    /// cadence never checkpoints at all, so this is the common case rather
    /// than an exotic one.
    #[tokio::test]
    async fn a_finished_producer_starts_the_fan_in_before_its_slow_sibling() {
        let root = tempfile::tempdir().unwrap();
        let slow_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Was the slow producer still running the first time the fan-in ran?
        let ran_early = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let passes = Arc::new(AtomicU32::new(0));

        let fast = StepSpec::new(
            "fast/rendered_md",
            StepRun::in_process(move |ctx: StepCtx| async move {
                let dir = ctx.path_str(&ctx.step_id);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("data.md"), "rows").unwrap();
                let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                Ok(StepOutcome {
                    outputs: vec![ArtifactState::versioned(&pat, "fast-v1")],
                    exit: None,
                    needs_rerun: false,
                    read_files: Default::default(),
                    store_bytes: None,
                    warnings: Vec::new(),
                    needs_files: Vec::new(),
                })
            }),
        )
        .streams_output();

        let slow = {
            let slow_done = slow_done.clone();
            let passes = passes.clone();
            StepSpec::new(
                "slow/rendered_md",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (slow_done, passes) = (slow_done.clone(), passes.clone());
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.md"), "rows").unwrap();
                        // Stay running until the fan-in has had an
                        // invocation, so the assertion does not depend on
                        // sleep lengths.
                        for _ in 0..400 {
                            if passes.load(Ordering::SeqCst) > 0 {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        slow_done.store(true, std::sync::atomic::Ordering::SeqCst);
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "slow-v1")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };

        let index_step = {
            let (slow_done, ran_early, passes) =
                (slow_done.clone(), ran_early.clone(), passes.clone());
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (slow_done, ran_early, passes) =
                        (slow_done.clone(), ran_early.clone(), passes.clone());
                    async move {
                        if passes.fetch_add(1, Ordering::SeqCst) == 0
                            && !slow_done.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            ran_early.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("index.txt"), "x").unwrap();
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("fast/rendered_md")
            .input("slow/rendered_md")
        };

        let graph = Graph::build(vec![fast, slow, index_step]).unwrap();
        let report = tokio::time::timeout(Duration::from_secs(15), runner(root.path()).run(&graph))
            .await
            .expect("the fan-in never ran, so the slow producer never returned")
            .unwrap();

        assert!(report.all_ok(), "{report:#?}");
        assert!(
            ran_early.load(std::sync::atomic::Ordering::SeqCst),
            "the fan-in waited for every producer: a source that finished early \
             contributed nothing until the slowest one was done"
        );
    }

    /// A step that writes one versioned file into its own tree.
    fn quick(id: &str, inputs: &[&str]) -> StepSpec {
        let version = format!("{id}-v1");
        let mut spec = StepSpec::new(
            id,
            StepRun::in_process(move |ctx: StepCtx| {
                let version = version.clone();
                async move {
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("out.txt"), &version).unwrap();
                    let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                    Ok(StepOutcome {
                        outputs: vec![ArtifactState::versioned(&pat, version)],
                        exit: None,
                        needs_rerun: false,
                        read_files: Default::default(),
                        store_bytes: None,
                        warnings: Vec::new(),
                        needs_files: Vec::new(),
                    })
                }
            }),
        );
        for i in inputs {
            spec = spec.input(i);
        }
        spec
    }

    /// Whether the loop's saved record says `step` is done for now: up to
    /// date, its last outcome `outcome`, and serving no request.
    async fn recorded_done(root: &std::path::Path, step: &str, outcome: &str) -> bool {
        let record = crate::supervisor::recorded::saved_state(root).await;
        record.steps.get(step).is_some_and(|s| {
            s.state == Some(datalib_supervisor_store::state::StateKind::Fresh)
                && s.requests.is_empty()
                && s.last_invocation
                    .as_ref()
                    .is_some_and(|l| l.status == outcome)
        })
    }

    /// A source's own steps are done while another source is still running,
    /// and the fan-in that reads them all runs last. The search steps had
    /// a fan-in upstream of them, and every source's search steps read
    /// Running until the slowest source in the sync was done.
    #[tokio::test]
    async fn a_sources_steps_finish_before_a_slower_source_and_the_fan_in_after() {
        let root = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let saw_fast_finish = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let slow = {
            let saw = saw_fast_finish.clone();
            StepSpec::new(
                "slow/render",
                StepRun::in_process(move |ctx: StepCtx| {
                    let saw = saw.clone();
                    async move {
                        // Bounded, so a regression fails rather than hangs.
                        let deadline = std::time::Instant::now() + Duration::from_secs(10);
                        let done = || recorded_done(&ctx.data_root, "fast/keyword", "succeeded");
                        while !done().await && std::time::Instant::now() < deadline {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        saw.store(done().await, Ordering::SeqCst);
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "slow-v1")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
        };
        let graph = Graph::build(vec![
            quick("fast/render", &[]),
            quick("fast/keyword", &["fast/render"]),
            slow,
            quick("slow/keyword", &["slow/render"]),
            quick(
                "unified_grid_and_search_index/index",
                &["fast/keyword", "slow/keyword"],
            ),
        ])
        .unwrap();

        let mut r = runner(root.path());
        r.sink = rec.clone();
        let report = r.run(&graph).await.unwrap();
        assert!(report.all_ok(), "{report:#?}");
        assert!(
            saw_fast_finish.load(Ordering::SeqCst),
            "fast/keyword had not finished when the slow source did: a source's own \
             steps waited on another source"
        );
        let finishes: Vec<String> = rec
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::InvocationEnd { step, .. } => Some(step.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            finishes.last().map(String::as_str),
            Some("unified_grid_and_search_index/index"),
            "{finishes:?}"
        );
    }

    /// A step with nothing to do says so once nothing above it can still
    /// change, not when the sync ends. Guards against a skipped step's row
    /// getting its final state only when the request closed, so it read
    /// Running behind the slowest source in the sync.
    #[tokio::test]
    async fn a_skipped_step_reports_before_a_slower_source_finishes() {
        let root = tempfile::tempdir().unwrap();
        let saw_skip = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let second_run = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let slow = {
            let (saw, second) = (saw_skip.clone(), second_run.clone());
            StepSpec::new(
                "slow/render",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (saw, second) = (saw.clone(), second.clone());
                    async move {
                        if second.load(Ordering::SeqCst) {
                            // Bounded, so a regression fails rather than hangs.
                            let deadline = std::time::Instant::now() + Duration::from_secs(10);
                            let skipped = || {
                                recorded_done(&ctx.data_root, "fast/keyword", "skipped_up_to_date")
                            };
                            while !skipped().await && std::time::Instant::now() < deadline {
                                tokio::time::sleep(Duration::from_millis(2)).await;
                            }
                            saw.store(skipped().await, Ordering::SeqCst);
                        }
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "slow-v1")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
        };
        let graph = Graph::build(vec![
            quick("fast/render", &[]),
            quick("fast/keyword", &["fast/render"]),
            slow,
        ])
        .unwrap();

        let first = runner(root.path()).run(&graph).await.unwrap();
        assert!(first.all_ok(), "{first:#?}");

        second_run.store(true, Ordering::SeqCst);
        let r = runner(root.path());
        let report = r.run(&graph).await.unwrap();
        assert!(
            matches!(
                report.step("fast/keyword").outcome,
                RunState::SkippedUpToDate
            ),
            "{report:#?}"
        );
        assert!(
            saw_skip.load(Ordering::SeqCst),
            "fast/keyword was up to date, but said so only after the slow source finished"
        );
    }

    /// A second run where nothing moved must not run the fan-in at all.
    ///
    /// This is the steady-state case, and it is the one streaming can
    /// quietly ruin: if an early invocation leaves the consumer's recorded
    /// `reads` incomplete, the next run sees the missing entries as
    /// movement and re-runs the consumer once per producer — every run,
    /// forever, each invocation reading nothing.
    #[tokio::test]
    async fn a_second_run_with_nothing_moved_does_not_run_the_fan_in() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));

        let producer = |name: &str| {
            StepSpec::new(
                format!("{name}/rendered_md"),
                StepRun::in_process(move |ctx: StepCtx| async move {
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("data.md"), "rows").unwrap();
                    let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                    // Same version both runs: nothing moved.
                    Ok(StepOutcome {
                        outputs: vec![ArtifactState::versioned(&pat, "stable")],
                        exit: None,
                        needs_rerun: false,
                        read_files: Default::default(),
                        store_bytes: None,
                        warnings: Vec::new(),
                        needs_files: Vec::new(),
                    })
                }),
            )
            .streams_output()
        };
        let build = || {
            Graph::build(vec![
                producer("a"),
                producer("b"),
                producer("c"),
                counting_consumer(
                    "unified_grid_and_search_index/grid",
                    "a/rendered_md",
                    passes.clone(),
                )
                .input("b/rendered_md")
                .input("c/rendered_md"),
            ])
            .unwrap()
        };

        let r1 = runner(root.path()).run(&build()).await.unwrap();
        assert!(r1.all_ok(), "{r1:#?}");
        let after_first = passes.load(Ordering::SeqCst);
        assert!(after_first >= 1, "the fan-in never ran on the first run");

        let r2 = runner(root.path()).run(&build()).await.unwrap();
        assert!(r2.all_ok(), "{r2:#?}");
        assert_eq!(
            passes.load(Ordering::SeqCst),
            after_first,
            "nothing moved, so the second run must not run the fan-in at all \
             -- not an early pass, not a final one"
        );
        let idx = r2
            .steps
            .iter()
            .find(|s| s.step == "unified_grid_and_search_index/grid")
            .unwrap();
        assert!(
            matches!(idx.outcome, RunState::SkippedUpToDate),
            "expected the fan-in to be skipped up-to-date, got {:?}",
            idx.outcome
        );
    }

    /// A step may only claim to have consumed what it could actually see.
    ///
    /// This is the shape that lost a whole source. An early invocation of
    /// the consumer starts, and a producer it has not read yet *finishes
    /// while that invocation is running*. If the invocation records its
    /// `reads` from whatever is current when it ends, it claims that
    /// producer's final version — a version it never read. The last
    /// invocation then finds nothing changed, is skipped up-to-date, and
    /// that producer's documents are simply absent from the index.
    ///
    /// The fixture pipeline caught it two runs in six. This one is
    /// deterministic: the interleaving is forced, not raced.
    #[tokio::test]
    async fn an_invocation_may_not_claim_a_producer_that_finished_after_it_started() {
        let root = tempfile::tempdir().unwrap();
        // Set when the consumer's first invocation begins; `late` waits for
        // it, so the consumer is guaranteed to be running when `late`
        // finishes.
        let consumer_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let late_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Did `late`'s output exist on each invocation? The last entry is what
        // matters: by the end, the consumer must have seen it.
        let saw_late = Arc::new(Mutex::new(Vec::<bool>::new()));

        // Checkpoints, which is what makes an early dispatch happen at all.
        let early = {
            let consumer_running = consumer_running.clone();
            StepSpec::new(
                "early/rendered_md",
                StepRun::in_process(move |ctx: StepCtx| {
                    let consumer_running = consumer_running.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.md"), "early").unwrap();
                        while !consumer_running.load(std::sync::atomic::Ordering::SeqCst) {
                            ctx.checkpoint("early-v1");
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "early-final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };

        // Writes nothing until the consumer is already running, then
        // finishes. Its output therefore cannot have been read by that
        // invocation.
        let late = {
            let (consumer_running, late_done) = (consumer_running.clone(), late_done.clone());
            StepSpec::new(
                "late/rendered_md",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (consumer_running, late_done) =
                        (consumer_running.clone(), late_done.clone());
                    async move {
                        while !consumer_running.load(std::sync::atomic::Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.md"), "late").unwrap();
                        late_done.store(true, std::sync::atomic::Ordering::SeqCst);
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "late-final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }),
            )
            .streams_output()
        };

        let consumer = {
            let (consumer_running, late_done, saw_late) = (
                consumer_running.clone(),
                late_done.clone(),
                saw_late.clone(),
            );
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(move |ctx: StepCtx| {
                    let (consumer_running, late_done, saw_late) = (
                        consumer_running.clone(),
                        late_done.clone(),
                        saw_late.clone(),
                    );
                    async move {
                        // Read *first*, before `late` is unblocked: that is
                        // the whole point. On the first invocation this
                        // sees nothing from `late`, which is the truth the
                        // invocation must not then contradict.
                        let seen = ctx.path_str("late/rendered_md").join("data.md").is_file();
                        saw_late.lock().unwrap().push(seen);
                        // Now let `late` run, and stay alive until it has
                        // finished, so this invocation spans its
                        // completion. That
                        // is what creates the false claim.
                        consumer_running.store(true, std::sync::atomic::Ordering::SeqCst);
                        for _ in 0..500 {
                            if late_done.load(std::sync::atomic::Ordering::SeqCst) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("index.txt"), "x").unwrap();
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("early/rendered_md")
            .input("late/rendered_md")
        };

        let graph = Graph::build(vec![early, late, consumer]).unwrap();
        let report = tokio::time::timeout(Duration::from_secs(20), runner(root.path()).run(&graph))
            .await
            .expect("deadlock")
            .unwrap();
        assert!(report.all_ok(), "{report:#?}");

        let passes = saw_late.lock().unwrap().clone();
        assert!(
            passes.last().copied().unwrap_or(false),
            "the consumer's last pass never saw `late`'s output, so a source \
             is missing from the index: an early pass claimed a producer that \
             finished after it started, and the final pass was skipped as \
             up-to-date (passes saw: {passes:?})"
        );
    }

    /// An early invocation records its `reads` the ordinary way, so the
    /// last invocation meets the existing staleness predicate and is
    /// *skipped* when nothing moved after the last checkpoint. Streaming is the same rules, earlier.
    #[tokio::test]
    async fn the_final_invocation_is_skipped_when_the_last_checkpoint_saw_everything() {
        let root = tempfile::tempdir().unwrap();
        let passes = Arc::new(AtomicU32::new(0));

        // Reports the *same* version it last checkpointed, so by the time
        // the producer exits the consumer has already seen everything.
        let producer = StepSpec::new(
            "slack/raw",
            StepRun::in_process({
                let passes = passes.clone();
                move |ctx: StepCtx| {
                    let passes = passes.clone();
                    async move {
                        let dir = ctx.path_str(&ctx.step_id);
                        std::fs::create_dir_all(&dir).unwrap();
                        std::fs::write(dir.join("data.txt"), "all-of-it").unwrap();
                        while passes.load(Ordering::SeqCst) == 0 {
                            ctx.checkpoint("v-final");
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                        Ok(StepOutcome {
                            outputs: vec![ArtifactState::versioned(&pat, "v-final")],
                            exit: None,
                            needs_rerun: false,
                            read_files: Default::default(),
                            store_bytes: None,
                            warnings: Vec::new(),
                            needs_files: Vec::new(),
                        })
                    }
                }
            }),
        )
        .streams_output();

        let graph = Graph::build(vec![
            producer,
            counting_consumer(
                "unified_grid_and_search_index/grid",
                "slack/raw",
                passes.clone(),
            ),
        ])
        .unwrap();
        let report = runner(root.path()).run(&graph).await.unwrap();

        assert!(report.all_ok(), "{report:#?}");
        assert_eq!(
            passes.load(Ordering::SeqCst),
            1,
            "the early pass consumed the final version, so the final pass had nothing to do"
        );
        let consumer = report
            .steps
            .iter()
            .find(|s| s.step == "unified_grid_and_search_index/grid")
            .unwrap();
        assert!(
            matches!(consumer.outcome, RunState::Succeeded),
            "its one pass is its outcome, got {:?}",
            consumer.outcome
        );
    }

    #[tokio::test]
    async fn first_run_runs_everything_second_run_skips_downstream() {
        let fx = Fixture::new();
        let g = fx.graph();
        let r = runner(fx.root.path());

        let rep1 = r.run(&g).await.unwrap();
        assert!(rep1.all_ok(), "{rep1:#?}");
        for id in [
            "slack/raw",
            "slack/rendered_md",
            "email/raw",
            "email/rendered_md",
            "unified_grid_and_search_index/grid",
        ] {
            assert_eq!(fx.run_count(id), 1, "{id} should have run once");
            assert!(
                matches!(rep1.step(id).outcome, RunState::Succeeded),
                "{id}: {:?}",
                rep1.step(id).outcome
            );
        }
        let idx = fx
            .root
            .path()
            .join("unified_grid_and_search_index/grid/index.txt");
        assert_eq!(
            std::fs::read_to_string(&idx).unwrap(),
            "EMAIL V1\nSLACK V1\n"
        );

        // Nothing changed upstream: downloads are re-invoked (they must
        // poll the remote) but report unchanged; everything downstream
        // skips.
        let rep2 = r.run(&g).await.unwrap();
        assert!(rep2.all_ok(), "{rep2:#?}");
        assert_eq!(fx.run_count("slack/raw"), 2);
        assert_eq!(fx.run_count("email/raw"), 2);
        assert_eq!(fx.run_count("slack/rendered_md"), 1, "render must skip");
        assert_eq!(fx.run_count("email/rendered_md"), 1, "render must skip");
        assert_eq!(
            fx.run_count("unified_grid_and_search_index/grid"),
            1,
            "index must skip"
        );
        assert_eq!(
            rep2.step("slack/rendered_md").outcome,
            RunState::SkippedUpToDate
        );
        assert_eq!(
            rep2.step("unified_grid_and_search_index/grid").outcome,
            RunState::SkippedUpToDate
        );
    }

    /// The record names each step's last invocation by the id the event
    /// stream (and so the run store) announced it under, so the Manage
    /// screen's log link finds its lines; and a pinned "now" is the one
    /// every invocation is handed.
    #[tokio::test]
    async fn the_invocation_the_record_names_is_the_one_the_stream_announced() {
        let fx = Fixture::new();
        let g = fx.graph();
        let pinned = "2026-08-31T12:34:56+02:00";
        let seen = Arc::new(Recorder::default());
        let r = runner(fx.root.path())
            .pin_now(Some(pinned.to_string()))
            .sink(seen.clone());
        assert!(r.run(&g).await.unwrap().all_ok());

        let started: Vec<(String, String, String)> = seen
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::InvocationStart {
                    step,
                    invocation,
                    now,
                    ..
                } => Some((step.clone(), invocation.clone(), now.clone())),
                _ => None,
            })
            .collect();
        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        for (step, invocation, now) in &started {
            assert_eq!(now, pinned, "{step}: a pinned now is every invocation's");
            let last = st.steps[step].last_invocation.as_ref().unwrap();
            assert_eq!(&last.invocation_id, invocation, "{step}");
            assert_eq!(last.requests.len(), 1, "{step}: the one request it served");
        }
        assert_eq!(started.len(), g.steps.len());
    }

    /// Two runs pinned to the same clock still give every invocation an
    /// id of its own.
    #[tokio::test]
    async fn every_invocation_gets_an_id_of_its_own() {
        let fx = Fixture::new();
        let g = fx.graph();
        let mut ids = Vec::new();
        for content in ["slack v1", "slack v2"] {
            *fx.slack_content.lock().unwrap() = content.to_string();
            let r = runner(fx.root.path()).pin_now(Some("2026-08-31T12:34:56+02:00".to_string()));
            assert!(r.run(&g).await.unwrap().all_ok());
            ids.push(
                crate::supervisor::recorded::saved_state(fx.root.path())
                    .await
                    .steps["slack/raw"]
                    .last_invocation
                    .clone()
                    .unwrap()
                    .invocation_id,
            );
        }
        assert_ne!(ids[0], ids[1]);
        assert!(uuid::Uuid::parse_str(&ids[0]).is_ok(), "{}", ids[0]);
    }

    #[tokio::test]
    async fn a_run_records_every_step_outcome() {
        let fx = Fixture::new();
        let g = fx.graph();
        let r = runner(fx.root.path());
        assert!(r.run(&g).await.unwrap().all_ok());

        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        let every: Vec<&str> = g.steps.iter().map(|s| s.id.as_str()).collect();
        for id in &every {
            let last = st.steps[*id]
                .last_invocation
                .as_ref()
                .expect("{id}: no last_invocation");
            assert_eq!(last.status, "succeeded");
            assert!(last.finished_at.is_some());
            assert!(!last.started_at.is_empty());
        }

        // Second run: everything downstream is up to date, and a skip is
        // a terminal state like any other — the loop's store says so
        // rather than leaving last run's state in place.
        assert!(r.run(&g).await.unwrap().all_ok());
        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        assert_eq!(
            st.steps["slack/rendered_md"]
                .last_invocation
                .as_ref()
                .unwrap()
                .status,
            "skipped_up_to_date"
        );
    }

    /// A failure has to be legible without reading the log: the step's
    /// `last_run` carries the status, the attempt count and the message.
    #[tokio::test]
    async fn a_failed_step_records_its_error_and_blocks_its_dependent() {
        let fx = Fixture::new();
        let failing = StepSpec::new(
            "email/rendered_md",
            StepRun::in_process(|_ctx| async {
                Err(StepError::new(
                    FailureKind::Data,
                    anyhow::anyhow!("bad json"),
                ))
            }),
        )
        .input("email/raw");
        let g = Graph::build(vec![
            download(
                "email",
                fx.email_content.clone(),
                fx.runs["email/raw"].clone(),
            ),
            failing,
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(|_ctx| async { Ok(StepOutcome::default()) }),
            )
            .input("email/rendered_md"),
        ])
        .unwrap();
        let _ = runner(fx.root.path()).run(&g).await.unwrap();

        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        let failed = st.steps["email/rendered_md"]
            .last_invocation
            .as_ref()
            .unwrap();
        assert_eq!(failed.status, "failed");
        assert!(failed.error.as_deref().unwrap().contains("bad json"));
        assert_eq!(failed.attempts, 1, "a Data failure is not retried");

        // A step that never ran still gets a `last_run` — "blocked, and on
        // what" is what the table needs.
        let blocked = st.steps["unified_grid_and_search_index/grid"]
            .last_invocation
            .as_ref()
            .unwrap();
        assert_eq!(blocked.status, "blocked");
        assert!(blocked.finished_at.is_some());
    }

    /// A step that reports `cancelled` is recorded as stopped, not failed:
    /// the person asked for it. Its dependents still wait, and the next
    /// run takes the step again — a stop is not "done".
    #[tokio::test]
    async fn a_cancelled_step_is_recorded_as_stopped_and_runs_again_next_time() {
        let fx = Fixture::new();
        let stops = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let stop_once = stops.clone();
        let stopping = StepSpec::new(
            "email/rendered_md",
            StepRun::in_process(move |_ctx| {
                let first = stop_once.swap(false, std::sync::atomic::Ordering::SeqCst);
                async move {
                    if first {
                        Err(StepError::new(
                            FailureKind::Cancelled,
                            anyhow::anyhow!("interrupted"),
                        ))
                    } else {
                        Ok(StepOutcome::default())
                    }
                }
            }),
        )
        .input("email/raw");
        let g = Graph::build(vec![
            download(
                "email",
                fx.email_content.clone(),
                fx.runs["email/raw"].clone(),
            ),
            stopping,
            StepSpec::new(
                "unified_grid_and_search_index/grid",
                StepRun::in_process(|_ctx| async { Ok(StepOutcome::default()) }),
            )
            .input("email/rendered_md"),
        ])
        .unwrap();
        let r = runner(fx.root.path());
        let rep = r.run(&g).await.unwrap();
        assert!(!rep.all_ok(), "a stopped run is not a clean one");

        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        let stopped = st.steps["email/rendered_md"]
            .last_invocation
            .as_ref()
            .unwrap();
        assert_eq!(stopped.status, "stopped");
        assert_eq!(stopped.attempts, 1, "a cancel is not retried");

        // Next run: the stopped step is taken again, and the chain
        // completes.
        let rep = r.run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        assert_eq!(
            st.steps["email/rendered_md"]
                .last_invocation
                .as_ref()
                .unwrap()
                .status,
            "succeeded"
        );
    }

    /// A failure moves `last_invocation` and leaves `last_success_at` where the
    /// last good run put it — the Manage screen's "last success" (#646).
    #[tokio::test]
    async fn a_failure_keeps_the_last_success_it_follows() {
        let fx = Fixture::new();
        let fails = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_now = fails.clone();
        let flaky = StepSpec::new(
            "email/rendered_md",
            StepRun::in_process(move |_ctx| {
                let fail = fail_now.load(std::sync::atomic::Ordering::SeqCst);
                async move {
                    if fail {
                        Err(StepError::new(
                            FailureKind::Data,
                            anyhow::anyhow!("bad json"),
                        ))
                    } else {
                        Ok(StepOutcome::default())
                    }
                }
            }),
        )
        .input("email/raw");
        let g = Graph::build(vec![
            download(
                "email",
                fx.email_content.clone(),
                fx.runs["email/raw"].clone(),
            ),
            flaky,
        ])
        .unwrap();
        let r = runner(fx.root.path());
        r.run(&g).await.unwrap();
        let mut st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        let good = st.steps.get_mut("email/rendered_md").unwrap();
        let succeeded_at = good.last_invocation.as_ref().unwrap().finished_at.clone();
        assert!(succeeded_at.is_some());
        assert_eq!(good.last_success_at, succeeded_at);
        // Both runs finish within the same second, so a stamp the
        // failure wrongly wrote would equal the real one. Back-date it.
        let succeeded_at = Some("2026-01-01T00:00:00+00:00".to_string());
        good.last_success_at = succeeded_at.clone();
        crate::supervisor::recorded::record(fx.root.path(), &st).await;

        fails.store(true, std::sync::atomic::Ordering::SeqCst);
        // Moving the input is what makes the step run again rather than
        // skip as up to date.
        *fx.email_content.lock().unwrap() = "email v2".to_string();
        r.run(&g).await.unwrap();
        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        let after = &st.steps["email/rendered_md"];
        assert_eq!(after.last_invocation.as_ref().unwrap().status, "failed");
        assert_eq!(after.last_success_at, succeeded_at);
    }

    #[tokio::test]
    async fn upstream_change_reruns_only_the_affected_chain() {
        let fx = Fixture::new();
        let g = fx.graph();
        let r = runner(fx.root.path());
        r.run(&g).await.unwrap();

        *fx.slack_content.lock().unwrap() = "slack v2".to_string();
        let rep = r.run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");

        assert_eq!(fx.run_count("slack/rendered_md"), 2, "slack chain reruns");
        assert_eq!(fx.run_count("email/rendered_md"), 1, "email chain skips");
        assert_eq!(
            fx.run_count("unified_grid_and_search_index/grid"),
            2,
            "fan-in reruns"
        );
        // The fan-in saw exactly which input moved.
        assert_eq!(
            *fx.index_changed_inputs.lock().unwrap(),
            vec!["slack/rendered_md".to_string()]
        );
        let idx = fx
            .root
            .path()
            .join("unified_grid_and_search_index/grid/index.txt");
        assert_eq!(
            std::fs::read_to_string(&idx).unwrap(),
            "EMAIL V1\nSLACK V2\n"
        );
    }

    #[tokio::test]
    async fn subset_sync_runs_only_selected_downloads() {
        let fx = Fixture::new();
        let g = fx.graph();
        let r = runner(fx.root.path());
        r.run(&g).await.unwrap();

        // Both upstreams change, but only slack is selected for sync:
        // email's download must not be invoked, its stale chain must
        // count as up to date, and the fan-in must rerun on slack's
        // change alone.
        *fx.slack_content.lock().unwrap() = "slack v2".to_string();
        *fx.email_content.lock().unwrap() = "email v2".to_string();
        let r2 = Subset(runner(fx.root.path()), &["slack/raw"]);
        let rep = r2.run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");

        assert_eq!(fx.run_count("slack/raw"), 2);
        assert_eq!(fx.run_count("email/raw"), 1, "email must not sync");
        assert!(rep.is_absent("email/raw"), "email/raw is in no request");
        assert!(
            rep.is_absent("email/rendered_md"),
            "email/rendered_md is in no request"
        );
        assert_eq!(fx.run_count("slack/rendered_md"), 2);
        assert_eq!(fx.run_count("unified_grid_and_search_index/grid"), 2);
        // The index saw only the synced chain as changed, and the
        // output still carries email's OLD content.
        assert_eq!(
            *fx.index_changed_inputs.lock().unwrap(),
            vec!["slack/rendered_md".to_string()]
        );
        let idx = fx
            .root
            .path()
            .join("unified_grid_and_search_index/grid/index.txt");
        assert_eq!(
            std::fs::read_to_string(&idx).unwrap(),
            "EMAIL V1\nSLACK V2\n"
        );

        // A full run afterwards picks up email's pending change.
        let rep = r.run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(fx.run_count("email/raw"), 2);
        assert_eq!(fx.run_count("email/rendered_md"), 2);
        assert_eq!(fx.run_count("slack/rendered_md"), 2, "slack unchanged now");
        assert_eq!(
            std::fs::read_to_string(&idx).unwrap(),
            "EMAIL V2\nSLACK V2\n"
        );
    }

    /// Regression: "running" has to reach the *file*, while the step is
    /// still running.
    #[tokio::test]
    async fn a_running_step_is_visible_on_disk_while_it_runs() {
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());

        let g = Graph::build(vec![StepSpec::new("gate/raw", {
            let (started, release) = (started.clone(), release.clone());
            StepRun::in_process(move |ctx: StepCtx| {
                let (started, release) = (started.clone(), release.clone());
                async move {
                    std::fs::create_dir_all(ctx.path_str(&ctx.step_id)).unwrap();
                    started.notify_one();
                    release.notified().await;
                    Ok(StepOutcome::default())
                }
            })
        })])
        .unwrap();

        let r = runner(root.path());
        let run = tokio::spawn(async move { r.run(&g).await });

        started.notified().await;
        // The step is waiting inside its body. Whatever the file says
        // now is what a poller would see for as long as the step runs.
        let seen = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let st = crate::supervisor::recorded::saved_state(root.path()).await;
                if let Some(step) = st.steps.get("gate/raw") {
                    if step.state == Some(datalib_supervisor_store::state::StateKind::Running) {
                        return (step.state, step.last_invocation.clone());
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a step in flight must be readable as running from the record");

        assert_eq!(
            seen.0,
            Some(datalib_supervisor_store::state::StateKind::Running)
        );
        let last = seen
            .1
            .expect("a dispatched step has an open last_invocation");
        assert!(
            last.finished_at.is_none(),
            "an in-flight step has no finish time yet: {last:?}"
        );
        assert!(
            !last.started_at.is_empty(),
            "…but it does have a start time, which is what the grid shows"
        );

        release.notify_one();
        assert!(run.await.unwrap().unwrap().all_ok());
    }

    /// Regression: a subset sync must not rewrite the history of the
    /// steps it did not select.
    #[tokio::test]
    async fn a_subset_sync_leaves_unselected_steps_history_alone() {
        let fx = Fixture::new();
        let g = fx.graph();
        let r = runner(fx.root.path());
        assert!(r.run(&g).await.unwrap().all_ok());

        let before = crate::supervisor::recorded::saved_state(fx.root.path())
            .await
            .steps["email/raw"]
            .last_invocation
            .clone()
            .expect("the first run recorded email/raw");
        assert_eq!(before.status, "succeeded");

        // A sync of a different source: nothing happened to email/raw.
        let r2 = Subset(runner(fx.root.path()), &["slack/raw"]);
        let rep = r2.run(&g).await.unwrap();
        assert!(rep.is_absent("email/raw"), "email/raw is in no request");

        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        let after = st.steps["email/raw"]
            .last_invocation
            .as_ref()
            .expect("email/raw keeps its record");
        assert_eq!(
            after.status, "succeeded",
            "a run that did not select this step must not restate what it did"
        );
        assert_eq!(
            after.finished_at, before.finished_at,
            "nor when it did it — this is the timestamp the grid shows as \
             'last synced', and it moved on every unrelated sync"
        );
    }

    /// A step no request has ever reached has no history to keep, and
    /// must not acquire a fake one: it stays "never run" rather than
    /// becoming a row stamped with a run that skipped it.
    #[tokio::test]
    async fn a_never_selected_step_has_no_last_invocation_at_all() {
        let fx = Fixture::new();
        let g = fx.graph();
        let r = Subset(runner(fx.root.path()), &["slack/raw"]);
        assert!(r.run(&g).await.unwrap().all_ok());

        let st = crate::supervisor::recorded::saved_state(fx.root.path()).await;
        assert!(
            st.steps
                .get("email/raw")
                .and_then(|s| s.last_invocation.as_ref())
                .is_none(),
            "a step this run never selected has not run, and must not \
             claim to have: {:#?}",
            st.steps.get("email/raw"),
        );
    }

    /// Regression: subset-sync on a *fresh* data root. Out-of-scope
    /// steps must stay untouched even when nothing has ever run here.
    /// A step with no recorded successful run counts as dirty; if that
    /// check runs ahead of the subset-sync skip, an unselected chain's
    /// render is invoked with no raw store underneath it — it fails with
    /// `Data`, and the failure poisons the fan-in, so the chain the user
    /// *did* select never reaches the index.
    #[tokio::test]
    async fn subset_sync_on_a_first_run_skips_unselected_chains() {
        let fx = Fixture::new();
        let g = fx.graph();
        // No prior run: nothing in this root has ever succeeded.
        let r = Subset(runner(fx.root.path()), &["slack/raw"]);
        let rep = r.run(&g).await.unwrap();

        // The selected chain does its work.
        assert_eq!(fx.run_count("slack/raw"), 1);
        assert_eq!(fx.run_count("slack/rendered_md"), 1);

        // The unselected chain must not be touched at all — not the
        // download (that part already worked), and not the render.
        assert!(rep.is_absent("email/raw"), "email/raw is in no request");
        assert_eq!(
            fx.run_count("email/rendered_md"),
            0,
            "render of an unselected chain must not be invoked: its raw \
             store does not exist yet"
        );
        assert!(
            rep.is_absent("email/rendered_md"),
            "email/rendered_md is in no request"
        );

        // ...so nothing is poisoned, and the fan-in still indexes the
        // chain the user asked to sync.
        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(fx.run_count("unified_grid_and_search_index/grid"), 1);
        assert_eq!(
            std::fs::read_to_string(
                fx.root
                    .path()
                    .join("unified_grid_and_search_index/grid/index.txt")
            )
            .unwrap(),
            "SLACK V1\n"
        );
    }

    /// "Sync yolink" means yolink, not "yolink plus whatever else is
    /// pending". Yesterday's email download landed but its render
    /// failed; today's subset sync of a different source leaves that
    /// alone rather than quietly dragging it along. The next full run
    /// picks it up.
    #[tokio::test]
    async fn subset_sync_leaves_pending_work_in_other_chains_alone() {
        let fx = Fixture::new();
        let failing_email_render = StepSpec::new(
            "email/rendered_md",
            StepRun::in_process(|_ctx| async {
                Err(StepError::new(
                    FailureKind::Data,
                    anyhow::anyhow!("boom: unparseable row"),
                ))
            }),
        )
        .input("email/raw");
        let broken = Graph::build(vec![
            download(
                "slack",
                fx.slack_content.clone(),
                fx.runs["slack/raw"].clone(),
            ),
            render("slack", fx.runs["slack/rendered_md"].clone()),
            download(
                "email",
                fx.email_content.clone(),
                fx.runs["email/raw"].clone(),
            ),
            failing_email_render,
            index(
                fx.runs["unified_grid_and_search_index/grid"].clone(),
                fx.index_changed_inputs.clone(),
            ),
        ])
        .unwrap();

        // Run 1 (full): email downloads fine, its render fails. Now
        // `email/raw` is real but has never been rendered.
        let rep1 = runner(fx.root.path()).run(&broken).await.unwrap();
        assert!(!rep1.all_ok());
        assert!(matches!(
            rep1.step("email/rendered_md").outcome,
            RunState::Failed
        ));

        // Run 2: sync slack only. The email chain is untouched — no
        // poll, no retry — and slack still reaches the index.
        let g = fx.graph();
        let r2 = Subset(runner(fx.root.path()), &["slack/raw"]);
        let rep2 = r2.run(&g).await.unwrap();
        assert!(rep2.all_ok(), "{rep2:#?}");
        assert_eq!(fx.run_count("email/raw"), 1, "no poll");
        assert_eq!(fx.run_count("email/rendered_md"), 0, "no retry");
        assert!(
            rep2.is_absent("email/rendered_md"),
            "email/rendered_md is in no request"
        );
        // The index was blocked in run 1 (email.render failed), so this
        // is its first run: slack reaches it, email contributes nothing.
        assert_eq!(fx.run_count("unified_grid_and_search_index/grid"), 1);

        // Run 3 (full): the pending render is picked back up.
        let rep3 = runner(fx.root.path()).run(&g).await.unwrap();
        assert!(rep3.all_ok(), "{rep3:#?}");
        assert_eq!(fx.run_count("email/rendered_md"), 1, "full run recovers it");
        assert_eq!(
            std::fs::read_to_string(
                fx.root
                    .path()
                    .join("unified_grid_and_search_index/grid/index.txt")
            )
            .unwrap(),
            "EMAIL V1\nSLACK V1\n"
        );
    }

    /// A step this run isn't touching is never content-hashed, however
    /// much data its output tree holds.
    #[tokio::test]
    async fn an_unselected_step_with_data_on_disk_is_not_hashed() {
        let fx = Fixture::new();
        // Writes its store, then fails without reporting a version.
        let aborted_email_download = StepSpec::new(
            "email/raw",
            StepRun::in_process(|ctx: StepCtx| async move {
                let dir = ctx.path_str(&ctx.step_id);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("data.txt"), "email v1").unwrap();
                Err(StepError::new(
                    FailureKind::Data,
                    anyhow::anyhow!("boom: unparseable page 3"),
                ))
            }),
        );
        let broken = Graph::build(vec![
            download(
                "slack",
                fx.slack_content.clone(),
                fx.runs["slack/raw"].clone(),
            ),
            render("slack", fx.runs["slack/rendered_md"].clone()),
            aborted_email_download,
            render("email", fx.runs["email/rendered_md"].clone()),
            index(
                fx.runs["unified_grid_and_search_index/grid"].clone(),
                fx.index_changed_inputs.clone(),
            ),
        ])
        .unwrap();

        // Run 1 (full): email's download writes and then fails.
        let rep1 = runner(fx.root.path()).run(&broken).await.unwrap();
        assert!(matches!(rep1.step("email/raw").outcome, RunState::Failed));
        let store = fx.root.path().join("email/raw/data.txt");
        assert!(
            store.exists(),
            "the test needs data on disk, which the loop must not read"
        );

        // Run 2: sync slack only. `email/raw` is out of scope and has
        // no recorded version, and the runner says so rather than
        // reading the store to invent one.
        let g = fx.graph();
        let r = Subset(runner(fx.root.path()), &["slack/raw"]);
        let rep2 = r.run(&g).await.unwrap();
        assert!(rep2.all_ok(), "{rep2:#?}");
        assert!(rep2.is_absent("email/raw"), "email/raw is in no request");
        // The chain that was asked for still reaches the index.
        assert_eq!(fx.run_count("unified_grid_and_search_index/grid"), 1);

        // Run 3, identical: "we don't know" compares equal to itself,
        // so the fan-in is not dirtied every single run. This is the
        // property that makes dropping the hash safe — the hash was
        // stable across runs too, just three billion bytes slower.
        let rep3 = Subset(runner(fx.root.path()), &["slack/raw"])
            .run(&g)
            .await
            .unwrap();
        assert!(rep3.all_ok(), "{rep3:#?}");
        assert_eq!(
            fx.run_count("unified_grid_and_search_index/grid"),
            1,
            "an unversioned unselected input must not re-dirty the fan-in"
        );
    }

    /// A step's config changed but its inputs did not: it re-runs.
    #[tokio::test]
    async fn config_change_reruns_the_step_with_unchanged_inputs() {
        let fx = Fixture::new();
        let runs = Arc::new(AtomicU32::new(0));
        // Same id, same inputs, same outputs — only the step's own
        // definition differs, which is what a params edit amounts to.
        let render_v = |tag: &'static str, runs: Arc<AtomicU32>| {
            StepSpec::new(
                "slack/rendered_md",
                StepRun::in_process(move |ctx: StepCtx| {
                    let runs = runs.clone();
                    async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        let src = ctx.path_str("slack/raw/data.txt");
                        let dir = ctx.path_str("slack/rendered_md");
                        std::fs::create_dir_all(&dir).unwrap();
                        let text = std::fs::read_to_string(&src).unwrap_or_default();
                        std::fs::write(
                            std::path::Path::new(&dir).join("data.md"),
                            format!("{tag}:{text}"),
                        )
                        .unwrap();
                        Ok(StepOutcome::default())
                    }
                }),
            )
            .input("slack/raw")
            .code_version(tag)
        };
        let graph_with = |tag: &'static str, runs: Arc<AtomicU32>| {
            Graph::build(vec![
                download(
                    "slack",
                    fx.slack_content.clone(),
                    fx.runs["slack/raw"].clone(),
                ),
                render_v(tag, runs),
            ])
            .unwrap()
        };

        let rep1 = runner(fx.root.path())
            .run(&graph_with("v1", runs.clone()))
            .await
            .unwrap();
        assert!(rep1.all_ok(), "{rep1:#?}");
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // Same config again: nothing moved, nothing re-runs.
        let rep2 = runner(fx.root.path())
            .run(&graph_with("v1", runs.clone()))
            .await
            .unwrap();
        assert_eq!(
            rep2.step("slack/rendered_md").outcome,
            RunState::SkippedUpToDate
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "idempotent re-run");

        // Config edited. The raw store is untouched, so only the
        // fingerprint can catch this.
        let rep3 = runner(fx.root.path())
            .run(&graph_with("v2", runs.clone()))
            .await
            .unwrap();
        assert!(rep3.all_ok(), "{rep3:#?}");
        assert!(
            matches!(rep3.step("slack/rendered_md").outcome, RunState::Succeeded),
            "a config change must re-run the step: {:?}",
            rep3.step("slack/rendered_md").outcome
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert_eq!(
            std::fs::read_to_string(fx.root.path().join("slack/rendered_md/data.md")).unwrap(),
            "v2:slack v1",
            "the tree must be rebuilt under the new config"
        );
    }

    /// A step added to the config after a successful run, consuming an
    /// output that has *not* changed. It has no recorded success, so it
    /// is stale and runs — same clause that retries an aborted step.
    #[tokio::test]
    async fn step_added_to_the_config_runs_against_unchanged_inputs() {
        let fx = Fixture::new();
        let g1 = Graph::build(vec![
            download(
                "slack",
                fx.slack_content.clone(),
                fx.runs["slack/raw"].clone(),
            ),
            render("slack", fx.runs["slack/rendered_md"].clone()),
        ])
        .unwrap();
        assert!(runner(fx.root.path()).run(&g1).await.unwrap().all_ok());

        let audit_runs = Arc::new(AtomicU32::new(0));
        let ar = audit_runs.clone();
        let audit = StepSpec::new(
            "slack/audit",
            StepRun::in_process(move |ctx: StepCtx| {
                let ar = ar.clone();
                async move {
                    ar.fetch_add(1, Ordering::SeqCst);
                    let dir = ctx.path_str("slack/audit");
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(std::path::Path::new(&dir).join("a.txt"), "audited").unwrap();
                    Ok(StepOutcome::default())
                }
            }),
        )
        .input("slack/raw");

        let g2 = Graph::build(vec![
            download(
                "slack",
                fx.slack_content.clone(),
                fx.runs["slack/raw"].clone(),
            ),
            render("slack", fx.runs["slack/rendered_md"].clone()),
            audit,
        ])
        .unwrap();
        let rep = runner(fx.root.path()).run(&g2).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        // The download re-polled and found nothing new...
        let raw = rep.step("slack/raw");
        assert_eq!(
            (raw.outcome, raw.changed),
            (RunState::Succeeded, false),
            "{raw:?}"
        );
        // ...the existing render is up to date...
        assert_eq!(
            rep.step("slack/rendered_md").outcome,
            RunState::SkippedUpToDate
        );
        // ...and the new step still runs.
        assert_eq!(audit_runs.load(Ordering::SeqCst), 1);
        assert!(fx.root.path().join("slack/audit/a.txt").is_file());
    }
    /// A producer that reports no version gives every success a new one,
    /// so what reads it runs again each time; one that reports the same
    /// version run after run lets its reader skip. The loop never reads a
    /// tree to tell the two apart.
    #[tokio::test]
    async fn an_unversioned_producer_reruns_its_reader_after_every_success() {
        let root = tempfile::tempdir().unwrap();
        let producer = |id: &'static str, version: Option<&'static str>| {
            StepSpec::new(
                id,
                StepRun::in_process(move |ctx: StepCtx| async move {
                    let dir = ctx.path_str(&ctx.step_id);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("same.txt"), "unchanged").unwrap();
                    let pat = crate::ArtifactPath::parse(&ctx.step_id).unwrap();
                    Ok(StepOutcome {
                        outputs: version
                            .map(|v| ArtifactState::versioned(&pat, v))
                            .into_iter()
                            .collect(),
                        exit: None,
                        needs_rerun: false,
                        read_files: Default::default(),
                        store_bytes: None,
                        warnings: Vec::new(),
                        needs_files: Vec::new(),
                    })
                }),
            )
        };
        let reads_plain = Arc::new(AtomicU32::new(0));
        let reads_versioned = Arc::new(AtomicU32::new(0));
        let g = Graph::build(vec![
            producer("plain/raw", None),
            producer("versioned/raw", Some("v1")),
            counting_consumer("plain/rendered_md", "plain/raw", reads_plain.clone()),
            counting_consumer(
                "versioned/rendered_md",
                "versioned/raw",
                reads_versioned.clone(),
            ),
        ])
        .unwrap();

        let r = runner(root.path());
        for _ in 0..3 {
            assert!(r.run(&g).await.unwrap().all_ok());
        }
        assert_eq!(reads_plain.load(Ordering::SeqCst), 3);
        assert_eq!(reads_versioned.load(Ordering::SeqCst), 1);
    }

    /// One source's broken render must not keep the others out of the
    /// grid: the index reads what every render has committed.
    #[tokio::test]
    async fn a_failed_render_leaves_the_index_to_the_sources_that_worked() {
        let fx = Fixture::new();
        // Break slack.render by removing its input mid-way: simplest is
        // a fresh graph where slack.render always fails.
        let failing_render = StepSpec::new(
            "slack/rendered_md",
            StepRun::in_process(|_ctx| async {
                Err(StepError::new(
                    FailureKind::Data,
                    anyhow::anyhow!("boom: unparseable row"),
                ))
            }),
        )
        .input("slack/raw");
        let g = Graph::build(vec![
            download(
                "slack",
                fx.slack_content.clone(),
                fx.runs["slack/raw"].clone(),
            ),
            failing_render,
            download(
                "email",
                fx.email_content.clone(),
                fx.runs["email/raw"].clone(),
            ),
            render("email", fx.runs["email/rendered_md"].clone()),
            index(
                fx.runs["unified_grid_and_search_index/grid"].clone(),
                fx.index_changed_inputs.clone(),
            ),
        ])
        .unwrap();

        let rep = runner(fx.root.path()).run(&g).await.unwrap();
        assert!(!rep.all_ok());
        let md = rep.step("slack/rendered_md");
        assert_eq!(
            (md.outcome, md.failure),
            (RunState::Failed, Some(FailureKind::Data))
        );
        // Data errors don't retry.
        assert_eq!(rep.step("slack/rendered_md").attempts, 1);
        // The sibling chain still ran to completion...
        assert!(matches!(
            rep.step("email/rendered_md").outcome,
            RunState::Succeeded
        ));
        // ...and so did the fan-in, over what email committed.
        assert!(
            matches!(
                rep.step("unified_grid_and_search_index/grid").outcome,
                RunState::Succeeded
            ),
            "{rep:#?}"
        );
        assert_eq!(fx.run_count("unified_grid_and_search_index/grid"), 1);
    }

    /// A step stopped mid-request can come back `transient`. Retrying it
    /// would start it again after the stop, so the stop ends the retries
    /// and the step reads as stopped.
    #[tokio::test]
    async fn a_stopped_step_is_not_retried() {
        let root = tempfile::tempdir().unwrap();
        let runs = Arc::new(AtomicU32::new(0));
        let rn = runs.clone();
        let spec = StepSpec::new(
            "src/raw",
            StepRun::in_process(move |ctx: StepCtx| {
                let rn = rn.clone();
                async move {
                    rn.fetch_add(1, Ordering::SeqCst);
                    let mut stop = ctx.stop.clone();
                    stop.requested().await;
                    Err(StepError::new(
                        FailureKind::Transient,
                        anyhow::anyhow!("connection reset"),
                    ))
                }
            }),
        );
        let g = Graph::build(vec![spec]).unwrap();
        let (stop, rx) = tokio::sync::watch::channel(false);
        let r = runner(root.path()).stop_on(rx);
        let round = tokio::spawn(async move { r.run(&g).await });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while runs.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the step never started"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        stop.send(true).unwrap();
        round.await.unwrap().unwrap();

        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let record = crate::supervisor::recorded::saved_state(root.path()).await;
        let last = record.steps["src/raw"].last_invocation.clone().unwrap();
        assert_eq!(
            (last.status.as_str(), last.failure),
            ("stopped", Some(FailureKind::Cancelled))
        );
    }

    #[tokio::test]
    async fn transient_failures_retry_then_succeed() {
        let root = tempfile::tempdir().unwrap();
        let attempts_seen = Arc::new(AtomicU32::new(0));
        let a = attempts_seen.clone();
        let flaky = StepSpec::new(
            "flaky/raw",
            StepRun::in_process(move |ctx: StepCtx| {
                let a = a.clone();
                async move {
                    let n = a.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < 3 {
                        return Err(StepError::new(
                            FailureKind::Transient,
                            anyhow::anyhow!("connection reset"),
                        ));
                    }
                    let dir = ctx.path_str("flaky/raw");
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("x"), "ok").unwrap();
                    Ok(StepOutcome::default())
                }
            }),
        );
        let g = Graph::build(vec![flaky]).unwrap();
        let rep = runner(root.path()).run(&g).await.unwrap();
        assert!(rep.all_ok(), "{rep:#?}");
        assert_eq!(rep.step("flaky/raw").attempts, 3);
        assert_eq!(
            rep.step("flaky/raw").failed_before,
            0,
            "a retried failure is an attempt of the same run, not one a later run hid"
        );
    }

    #[tokio::test]
    async fn failed_step_stays_dirty_and_recovers_next_run() {
        let root = tempfile::tempdir().unwrap();
        let fail_now = Arc::new(Mutex::new(true));
        let runs = Arc::new(AtomicU32::new(0));
        let (f, rn) = (fail_now.clone(), runs.clone());
        let dl = StepSpec::new(
            "src/raw",
            StepRun::in_process(move |ctx: StepCtx| {
                let (f, rn) = (f.clone(), rn.clone());
                async move {
                    rn.fetch_add(1, Ordering::SeqCst);
                    let dir = ctx.path_str("src/raw");
                    std::fs::create_dir_all(&dir).unwrap();
                    // Partial progress lands even on the failing run —
                    // the step is incremental and commits before dying.
                    std::fs::write(dir.join("data.txt"), "partial").unwrap();
                    if *f.lock().unwrap() {
                        let pat = crate::ArtifactPath::parse("src/raw").unwrap();
                        return Err(
                            StepError::new(FailureKind::Auth, anyhow::anyhow!("HTTP 401"))
                                .with_outputs(vec![ArtifactState::versioned(
                                    &pat,
                                    blake3::hash(b"partial").to_hex().to_string(),
                                )]),
                        );
                    }
                    std::fs::write(dir.join("data.txt"), "complete").unwrap();
                    Ok(StepOutcome::default())
                }
            }),
        );
        let render_runs = Arc::new(AtomicU32::new(0));
        let g = Graph::build(vec![dl, render("src", render_runs.clone())]).unwrap();

        let r = runner(root.path());
        let rep1 = r.run(&g).await.unwrap();
        let raw = rep1.step("src/raw");
        assert_eq!(
            (raw.outcome, raw.failure),
            (RunState::Failed, Some(FailureKind::Auth))
        );
        // Auth doesn't retry.
        assert_eq!(rep1.step("src/raw").attempts, 1);
        // What the failed download committed, it reported, so the
        // render reads it (dag/README.md §"Versions: reported by the step").
        assert!(
            matches!(rep1.step("src/rendered_md").outcome, RunState::Succeeded),
            "{rep1:#?}"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("src/rendered_md/data.md")).unwrap(),
            "PARTIAL"
        );

        // "Fix the credentials" and rerun: everything completes.
        *fail_now.lock().unwrap() = false;
        let rep2 = r.run(&g).await.unwrap();
        assert!(rep2.all_ok(), "{rep2:#?}");
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert_eq!(render_runs.load(Ordering::SeqCst), 2);
        assert_eq!(
            std::fs::read_to_string(root.path().join("src/rendered_md/data.md")).unwrap(),
            "COMPLETE"
        );
    }

    #[tokio::test]
    async fn events_stream_start_progress_finish() {
        let fx = Fixture::new();
        let g = fx.graph();
        let rec = Arc::new(Recorder::default());
        let r = runner(fx.root.path()).sink(rec.clone());
        r.run(&g).await.unwrap();

        let events = rec.0.lock().unwrap();
        let starts: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                Event::StepStart { step, .. } => Some(step.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(starts.len(), 5, "every step started once: {starts:?}");
        assert!(events.iter().any(|e| matches!(
            e,
            Event::ProgressInc { step, .. } if step == "slack/raw"
        )));
        let ends = events
            .iter()
            .filter(|e| matches!(e, Event::InvocationEnd { .. }))
            .count();
        assert_eq!(ends, 5);
        let closed: Vec<usize> = events
            .iter()
            .filter_map(|e| match e {
                Event::RequestEnd { steps, .. } => Some(steps.len()),
                _ => None,
            })
            .collect();
        assert_eq!(closed, [5], "one request, with a row for every step");
    }
}
