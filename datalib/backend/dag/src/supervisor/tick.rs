//! The reconcile tick: from the graph, the open requests and the facts,
//! each step's state and the starts, stops and request closures to make.
//! Pure — no clock, no I/O: the host reads the clock into [`Facts::now`],
//! turns events into the rest of the [`Facts`] and acts on the [`Tick`].
//! The rules are `dag/README.md`
//! §"What the loop runs, and what makes a step stale".

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use datalib_supervisor_store::state::{StateKind, WaitKind};

use crate::step::FailureKind;
use datalib_config::locks::Hold;

/// How many times a step that fails is run, by failure kind, and how long
/// the loop waits between two attempts. Each attempt is an invocation of
/// its own; while the loop waits, the step holds no lock.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Max attempts (first try + retries) per failure kind.
    pub transient_attempts: u32,
    pub rate_limited_attempts: u32,
    /// The wait before the first retry, doubled for each further one.
    pub backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            transient_attempts: 3,
            rate_limited_attempts: 3,
            backoff: Duration::from_secs(1),
        }
    }
}

impl RetryPolicy {
    pub fn max_attempts(&self, kind: FailureKind) -> u32 {
        match kind {
            FailureKind::Transient => self.transient_attempts,
            FailureKind::RateLimited => self.rate_limited_attempts,
            // Auth: a human has to act. Data: retrying won't help.
            // Cancelled: the user asked us to stop. Incomplete: the
            // step's own retries already ran out. Incompatible: what it
            // wrote will not change by asking again.
            FailureKind::Auth
            | FailureKind::Permission
            | FailureKind::Data
            | FailureKind::Cancelled
            | FailureKind::Incomplete
            | FailureKind::Incompatible => 1,
        }
    }

    /// When attempt `number`, which failed with `kind` and ended at
    /// `ended`, is tried again; `None` when it is the last.
    pub fn retry_at(&self, number: u32, kind: FailureKind, ended: Instant) -> Option<Instant> {
        (number < self.max_attempts(kind))
            .then(|| ended + self.backoff * 2u32.saturating_pow(number.saturating_sub(1)))
    }
}

pub type StepIx = usize;
pub type SinkIx = usize;

/// A point in the supervisor's own order of events, handed out by the
/// host. Never a wall-clock stamp: "started after this request opened"
/// has to be exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seq(pub u64);

pub type LockIx = usize;

/// A named lock as the tick needs it (`locks.rs`).
#[derive(Debug, Clone)]
pub struct LockShape {
    pub name: String,
    pub slots: usize,
}

/// The graph as the tick needs it: who reads which sink. Each step writes
/// one, the one its own index names.
#[derive(Debug, Clone)]
pub struct Shape {
    pub steps: Vec<StepShape>,
    pub locks: Vec<LockShape>,
    /// Every step, producers before the steps that read them.
    pub topo: Vec<StepIx>,
    pub retry: RetryPolicy,
}

#[derive(Debug, Clone)]
pub struct StepShape {
    pub reads: Vec<SinkIx>,
    /// Its real input is outside the graph, so every request that wants
    /// it runs it once. A fan-in whose patterns match nothing reads
    /// nothing too, and is not one.
    pub source: bool,
    /// The hash of the step's own definition; a change makes it stale.
    pub fingerprint: String,
    /// The named locks it holds while it runs.
    pub locks: Vec<(LockIx, Hold)>,
    /// False for a step that reads its inputs off disk rather than at a
    /// pinned commit: it and a writer of what it reads never overlap.
    pub pins_reads: bool,
    /// It starts only once nothing upstream of it is running or due:
    /// one run on what its producers finished with, not one per seal.
    pub waits_for_settled_inputs: bool,
}

/// What people have asked for: the open requests and the steps turned off.
#[derive(Debug, Clone, Default)]
pub struct Intent {
    pub requests: Vec<Request>,
    pub turned_off: BTreeSet<StepIx>,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub roots: Vec<StepIx>,
    pub opened: Seq,
    /// Kept waiting while an upgrade runs: a step only it wants waits
    /// for the upgrade, and it does not close.
    pub held: bool,
    /// It wants only its roots and the steps between them, not what
    /// reads its last roots: the upgrade's re-runs, which end once the
    /// library is in this build's shape.
    pub ends_at_roots: bool,
}

/// What has happened, as the host last heard it.
#[derive(Debug, Clone)]
pub struct Facts {
    /// Each sink's published version; `None` if nothing was ever published.
    pub sinks: Vec<Option<String>>,
    pub steps: Vec<StepFacts>,
    /// The data root's disk is under the config's `[disk_space]` floor:
    /// nothing starts, and what runs is stopped.
    pub low_disk: bool,
    /// The host's clock as it read the rest: what a retry's backoff is
    /// measured against.
    pub now: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct StepFacts {
    pub last_success: Option<Consumed>,
    /// The latest invocation to finish, whatever its outcome.
    pub last_attempt: Option<Attempt>,
    pub running: Option<Running>,
    /// Whether the step said its consumers may read its sink before it
    /// finishes.
    pub streams_output: bool,
    /// Its `--prepare` run at the loop's start reported `needs_rerun`, and
    /// it has not succeeded since: due whatever it read.
    pub needs_rerun: bool,
    /// The prepare pass has not yet seen its `--prepare`, or that of a step
    /// it reads, exit: wanted, it waits rather than read or write a store
    /// in an older shape.
    pub preparing: bool,
}

/// What an invocation was started against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consumed {
    pub fingerprint: String,
    pub reads: BTreeMap<SinkIx, Option<String>>,
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub started: Seq,
    pub failed: bool,
    /// It was stopped — turned off, a stop, the host going — rather than
    /// ending on its own. That is neither a failure nor a run: the work is
    /// not done, and it runs again for a request that still wants it.
    pub stopped: bool,
    pub consumed: Consumed,
    /// Which attempt it was, from 1: a retry is the next.
    pub number: u32,
    /// For one that failed, how, and when its process ended: whether it is
    /// tried again, and when.
    pub failure: Option<(FailureKind, Instant)>,
}

#[derive(Debug, Clone)]
pub struct Running {
    pub started: Seq,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    /// One per step, indexed like [`Shape::steps`].
    pub states: Vec<StepState>,
    pub starts: Vec<Start>,
    /// Running steps nobody wants any more, or that are turned off.
    pub stops: Vec<StepIx>,
    /// Requests that close now, by index into [`Intent::requests`].
    pub closed: Vec<(usize, Outcome)>,
    /// What each open request wants, indexed like [`Intent::requests`]
    /// and then like [`Shape::steps`].
    pub scopes: Vec<Vec<bool>>,
    /// The earliest moment a step waiting out a backoff may be retried:
    /// when the host ticks again with nothing else to wake it.
    pub wake_at: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub step: StepIx,
    pub consumed: Consumed,
    /// Which attempt this is, from 1: `DATALIB_DAG_ATTEMPT`.
    pub attempt: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    /// No open request wants it, and it is up to date.
    Idle,
    /// No open request wants it, and it is out of date.
    Stale,
    /// Wanted, and up to date.
    Fresh,
    Running,
    Off,
    /// Its retries ran out and nothing it reads has moved since.
    Failed,
    /// Out of date, but a producer it reads has never published
    /// anything and is not going to run, so there is nothing to read.
    Blocked(StepIx),
    Waiting(Wait),
}

impl From<StepState> for StateKind {
    fn from(state: StepState) -> Self {
        match state {
            StepState::Idle => StateKind::Idle,
            StepState::Stale => StateKind::Stale,
            StepState::Fresh => StateKind::Fresh,
            StepState::Running => StateKind::Running,
            StepState::Off => StateKind::Off,
            StepState::Failed => StateKind::Failed,
            StepState::Blocked(_) => StateKind::Blocked,
            StepState::Waiting(_) => StateKind::Waiting,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// A producer it reads is running or about to.
    Upstream(StepIx),
    /// A step that reads its sink unpinned is running, and would read a
    /// write in progress.
    Reader(StepIx),
    /// A named lock it holds is held by others, as far as it can be.
    Lock(LockIx),
    /// The data root's disk is under the config's free-space floor.
    DiskSpace,
    /// The prepare pass has not yet reached it, or a step it reads.
    Prepare,
    /// Its last attempt failed in a way that is retried, and the backoff
    /// before the next has not run out.
    Backoff,
    /// Only a request kept waiting while an upgrade runs wants it. Nothing
    /// below it waits on it: it starts once the upgrade is over.
    Upgrade,
}

impl From<Wait> for WaitKind {
    fn from(w: Wait) -> Self {
        match w {
            Wait::Upstream(_) => WaitKind::Upstream,
            Wait::Reader(_) => WaitKind::Reader,
            Wait::Lock(_) => WaitKind::Lock,
            Wait::DiskSpace => WaitKind::DiskSpace,
            Wait::Prepare => WaitKind::Prepare,
            Wait::Backoff => WaitKind::Backoff,
            Wait::Upgrade => WaitKind::Upgrade,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The first step, in topological order, that failed for it or was
    /// blocked.
    Failed {
        step: StepIx,
    },
}

pub fn tick(shape: &Shape, intent: &Intent, facts: &Facts) -> Tick {
    let n = shape.steps.len();
    let mut readers: Vec<Vec<StepIx>> = vec![Vec::new(); n];
    for (i, s) in shape.steps.iter().enumerate() {
        for &r in &s.reads {
            readers[r].push(i);
        }
    }

    let scopes: Vec<Vec<bool>> = intent
        .requests
        .iter()
        .map(|r| {
            let below = scope(&readers, &r.roots);
            match r.ends_at_roots {
                true => {
                    let above = feeding(shape, &r.roots);
                    below.iter().zip(above).map(|(&b, a)| b && a).collect()
                }
                false => below,
            }
        })
        .collect();
    // A step at or below one the upgrade must re-run reads what that
    // re-run rewrites whole, so it runs once on the finished result.
    let mut rerun_at_or_above = vec![false; n];
    for &i in &shape.topo {
        rerun_at_or_above[i] = facts.steps[i].needs_rerun
            || shape.steps[i].reads.iter().any(|&w| rerun_at_or_above[w]);
    }
    let wanting: Vec<Vec<usize>> = (0..n)
        .map(|i| (0..scopes.len()).filter(|&r| scopes[r][i]).collect())
        .collect();

    let mut held = vec![Held::default(); shape.locks.len()];
    for (i, f) in facts.steps.iter().enumerate() {
        if f.running.is_some() {
            for &(l, hold) in &shape.steps[i].locks {
                held[l].take(hold);
            }
        }
    }

    let mut states = vec![StepState::Idle; n];
    let mut busy: Vec<bool> = facts.steps.iter().map(|f| f.running.is_some()).collect();
    // Running, or due to run: what a consumer must not race.
    let mut pending = busy.clone();
    let mut failed_for: Vec<Vec<bool>> = vec![vec![false; intent.requests.len()]; n];
    let mut starts = Vec::new();
    let mut stops = Vec::new();
    // Something upstream of the step, not the step itself, is running or
    // due. Every producer comes first in `topo`, so its state is final.
    let mut moving_above = vec![false; n];
    let mut wake_at: Option<Instant> = None;

    for &i in &shape.topo {
        let step = &shape.steps[i];
        let f = &facts.steps[i];
        let now = consumed_now(step, facts);
        moving_above[i] = step
            .reads
            .iter()
            .any(|&w| moving(states[w]) || moving_above[w]);

        if f.running.is_some() {
            states[i] = StepState::Running;
            if intent.turned_off.contains(&i) || wanting[i].is_empty() || facts.low_disk {
                stops.push(i);
            }
            continue;
        }
        if intent.turned_off.contains(&i) {
            states[i] = StepState::Off;
            continue;
        }
        let stale = f.needs_rerun || stale_by_inputs(f, &now);
        if wanting[i].is_empty() {
            states[i] = match (&f.last_attempt, stale) {
                (Some(a), _) if a.failed => StepState::Failed,
                (_, true) => StepState::Stale,
                (_, false) => StepState::Idle,
            };
            continue;
        }

        // Its last attempt failed, on what it reads now, in a way that is
        // tried again: which attempt is next, and when. Until then it has
        // not failed for anyone.
        let retry = f
            .last_attempt
            .as_ref()
            .filter(|a| a.failed && !a.stopped && a.consumed == now)
            .and_then(|a| {
                let (kind, ended) = a.failure?;
                Some((a.number + 1, shape.retry.retry_at(a.number, kind, ended)?))
            });
        for &r in &wanting[i] {
            failed_for[i][r] = retry.is_none()
                && f.last_attempt.as_ref().is_some_and(|a| {
                    a.failed
                        && !a.stopped
                        && a.started >= intent.requests[r].opened
                        && a.consumed == now
                });
        }
        let live: Vec<usize> = wanting[i]
            .iter()
            .copied()
            .filter(|&r| !failed_for[i][r])
            .collect();
        if live.is_empty() {
            states[i] = StepState::Failed;
            continue;
        }
        let due = retry.is_some()
            || stale
            || live
                .iter()
                .any(|&r| step.source && !started_since(f, intent.requests[r].opened));
        if !due {
            states[i] = StepState::Fresh;
            continue;
        }
        if live.iter().all(|&r| intent.requests[r].held) {
            states[i] = StepState::Waiting(Wait::Upgrade);
            continue;
        }
        if f.preparing {
            pending[i] = true;
            states[i] = StepState::Waiting(Wait::Prepare);
            continue;
        }
        if facts.low_disk {
            pending[i] = true;
            states[i] = StepState::Waiting(Wait::DiskSpace);
            continue;
        }
        if let Some((_, at)) = retry.filter(|&(_, at)| facts.now < at) {
            pending[i] = true;
            states[i] = StepState::Waiting(Wait::Backoff);
            wake_at = Some(wake_at.map_or(at, |w: Instant| w.min(at)));
            continue;
        }

        let unsettled = match step.waits_for_settled_inputs || rerun_at_or_above[i] {
            true => step
                .reads
                .iter()
                .copied()
                .find(|&w| moving(states[w]) || moving_above[w]),
            false => None,
        };
        if let Some(w) = unsettled.or_else(|| blocking_producer(i, shape, facts, &states)) {
            pending[i] = true;
            states[i] = StepState::Waiting(Wait::Upstream(w));
            continue;
        }
        if let Some(w) = nothing_to_read(step, facts) {
            if pending[w] {
                pending[i] = true;
                states[i] = StepState::Waiting(Wait::Upstream(w));
            } else {
                states[i] = StepState::Blocked(w);
            }
            continue;
        }
        pending[i] = true;
        if let Some(&r) = readers[i]
            .iter()
            .find(|&&r| busy[r] && !shape.steps[r].pins_reads)
        {
            states[i] = StepState::Waiting(Wait::Reader(r));
            continue;
        }
        let taken = step
            .locks
            .iter()
            .find(|&&(l, hold)| !held[l].allows(hold, shape.locks[l].slots));
        if let Some(&(l, _)) = taken {
            states[i] = StepState::Waiting(Wait::Lock(l));
            continue;
        }
        for &(l, hold) in &step.locks {
            held[l].take(hold);
        }
        busy[i] = true;
        states[i] = StepState::Running;
        starts.push(Start {
            step: i,
            consumed: now,
            attempt: retry.map_or(1, |(next, _)| next),
        });
    }

    let closed = (0..intent.requests.len())
        .filter(|&r| {
            !intent.requests[r].held
                && (0..n).all(|i| {
                    !scopes[r][i]
                        || !matches!(states[i], StepState::Running | StepState::Waiting(_))
                })
        })
        .map(|r| {
            let failed = shape.topo.iter().copied().find(|&i| {
                failed_for[i][r] || (scopes[r][i] && matches!(states[i], StepState::Blocked(_)))
            });
            let outcome = match failed {
                Some(step) => Outcome::Failed { step },
                None => Outcome::Done,
            };
            (r, outcome)
        })
        .collect();

    Tick {
        states,
        starts,
        stops,
        closed,
        scopes,
        wake_at,
    }
}

/// Running, or due and not started: what it writes may still move.
pub(crate) fn moving(state: StepState) -> bool {
    match state {
        StepState::Running => true,
        StepState::Waiting(w) => w != Wait::Upgrade,
        _ => false,
    }
}

/// How much of one named lock the running steps hold.
#[derive(Debug, Clone, Copy, Default)]
struct Held {
    shared: usize,
    exclusive: bool,
}

impl Held {
    fn allows(&self, hold: Hold, slots: usize) -> bool {
        match hold {
            Hold::Shared => !self.exclusive && self.shared < slots,
            Hold::Exclusive => !self.exclusive && self.shared == 0,
        }
    }

    fn take(&mut self, hold: Hold) {
        match hold {
            Hold::Shared => self.shared += 1,
            Hold::Exclusive => self.exclusive = true,
        }
    }
}

/// The roots and everything that reads, transitively, what they write.
fn scope(readers: &[Vec<StepIx>], roots: &[StepIx]) -> Vec<bool> {
    let mut seen = vec![false; readers.len()];
    let mut stack: Vec<StepIx> = roots.to_vec();
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        stack.extend(readers[i].iter().copied());
    }
    seen
}

/// The roots and everything they read, transitively.
fn feeding(shape: &Shape, roots: &[StepIx]) -> Vec<bool> {
    let mut seen = vec![false; shape.steps.len()];
    let mut stack: Vec<StepIx> = roots.to_vec();
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        stack.extend(shape.steps[i].reads.iter().copied());
    }
    seen
}

fn consumed_now(step: &StepShape, facts: &Facts) -> Consumed {
    Consumed {
        fingerprint: step.fingerprint.clone(),
        reads: step
            .reads
            .iter()
            .map(|&s| (s, facts.sinks[s].clone()))
            .collect(),
    }
}

/// Never succeeded, its definition changed, or something it reads moved
/// since its last success. For a step with no reads this is only the
/// first two; whether a source is due is a question about requests.
fn stale_by_inputs(f: &StepFacts, now: &Consumed) -> bool {
    f.last_success.as_ref() != Some(now)
}

/// Running, or ran to an end of its own, since `opened`. A stopped run
/// did not.
fn started_since(f: &StepFacts, opened: Seq) -> bool {
    let running = f.running.as_ref().is_some_and(|r| r.started >= opened);
    let attempted = f
        .last_attempt
        .as_ref()
        .is_some_and(|a| !a.stopped && a.started >= opened);
    running || attempted
}

/// A producer of what the step reads, when nothing it reads has ever been
/// published. A fan-in reads whichever of its sources exist.
fn nothing_to_read(step: &StepShape, facts: &Facts) -> Option<StepIx> {
    if step.reads.iter().any(|&s| facts.sinks[s].is_some()) {
        return None;
    }
    step.reads.first().copied()
}

/// A producer of something `i` reads that `i` must wait for. Two reasons,
/// and only two: it is running and does not stream, so its sink may be
/// half-written; or it is about to run, waiting only for a lock or a reader,
/// and will rewrite what `i` would read. A producer that is
/// itself waiting on something upstream may not run for a long time, and a
/// fan-in that waited on it would wait for its slowest source. A step that
/// reads unpinned treats even a streaming producer as half-written.
fn blocking_producer(
    i: StepIx,
    shape: &Shape,
    facts: &Facts,
    states: &[StepState],
) -> Option<StepIx> {
    shape.steps[i].reads.iter().copied().find(|&w| {
        w != i
            && match states[w] {
                StepState::Running => !facts.steps[w].streams_output || !shape.steps[i].pins_reads,
                StepState::Waiting(Wait::Lock(_) | Wait::Reader(_) | Wait::Backoff) => true,
                // What it wrote is in a shape nothing reads until it runs.
                StepState::Waiting(_) => facts.steps[w].needs_rerun,
                _ => false,
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default locks, as the loader declares them, with room for one
    /// index at a time.
    const NETWORK: LockIx = 0;
    const CPU: LockIx = 1;
    const INDEX: LockIx = 2;

    fn default_locks() -> Vec<LockShape> {
        [("network", 4), ("cpu", 4), ("index", 1)]
            .into_iter()
            .map(|(name, slots)| LockShape {
                name: name.into(),
                slots,
            })
            .collect()
    }

    /// `reads` are step indices, which are also sink indices.
    fn shape(reads: &[&[StepIx]]) -> Shape {
        let steps: Vec<StepShape> = reads
            .iter()
            .enumerate()
            .map(|(i, r)| StepShape {
                reads: r.to_vec(),
                source: r.is_empty(),
                fingerprint: format!("fp{i}"),
                locks: vec![(if r.is_empty() { NETWORK } else { CPU }, Hold::Shared)],
                pins_reads: true,
                waits_for_settled_inputs: false,
            })
            .collect();
        Shape {
            topo: (0..steps.len()).collect(),
            steps,
            locks: default_locks(),
            retry: RetryPolicy::default(),
        }
    }

    /// source 0 → render 1 → index 2.
    fn chain() -> Shape {
        let mut s = shape(&[&[], &[0], &[1]]);
        s.steps[2].locks = vec![(INDEX, Hold::Shared)];
        s
    }

    /// Every step succeeded against the sinks as they are now.
    fn all_fresh(shape: &Shape, at: u64) -> Facts {
        let sinks: Vec<Option<String>> = (0..shape.steps.len())
            .map(|s| Some(format!("v{s}")))
            .collect();
        let steps = shape
            .steps
            .iter()
            .map(|st| {
                let consumed = Consumed {
                    fingerprint: st.fingerprint.clone(),
                    reads: st.reads.iter().map(|&r| (r, sinks[r].clone())).collect(),
                };
                StepFacts {
                    last_success: Some(consumed.clone()),
                    last_attempt: Some(Attempt {
                        started: Seq(at),
                        failed: false,
                        stopped: false,
                        consumed,
                        number: 1,
                        failure: None,
                    }),
                    running: None,
                    streams_output: false,
                    needs_rerun: false,
                    preparing: false,
                }
            })
            .collect();
        Facts {
            sinks,
            steps,
            low_disk: false,
            now: Instant::now(),
        }
    }

    fn request(roots: &[StepIx], opened: u64) -> Intent {
        Intent {
            requests: vec![Request {
                roots: roots.to_vec(),
                opened: Seq(opened),
                held: false,
                ends_at_roots: false,
            }],
            turned_off: BTreeSet::new(),
        }
    }

    fn started(t: &Tick) -> Vec<StepIx> {
        t.starts.iter().map(|s| s.step).collect()
    }

    fn run(facts: &mut Facts, step: StepIx, at: u64) {
        facts.steps[step].running = Some(Running { started: Seq(at) });
    }

    /// The step finishes: it succeeds against `consumed` and publishes
    /// `version`, or fails having published nothing.
    fn finish(facts: &mut Facts, step: StepIx, consumed: Consumed, outcome: Result<&str, ()>) {
        let r = facts.steps[step].running.take().expect("was running");
        if let Ok(version) = outcome {
            facts.sinks[step] = Some(version.to_string());
            facts.steps[step].last_success = Some(consumed.clone());
        }
        facts.steps[step].last_attempt = Some(Attempt {
            started: r.started,
            failed: outcome.is_err(),
            stopped: false,
            consumed,
            number: 1,
            failure: None,
        });
    }

    fn start_of(t: &Tick, step: StepIx) -> Consumed {
        t.starts
            .iter()
            .find(|s| s.step == step)
            .unwrap_or_else(|| panic!("step {step} was not started: {t:?}"))
            .consumed
            .clone()
    }

    #[test]
    fn a_graph_all_fresh_under_a_derived_root_starts_nothing() {
        let s = chain();
        let facts = all_fresh(&s, 1);
        let t = tick(&s, &request(&[1], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);
    }

    #[test]
    fn stale_steps_with_no_open_request_start_nothing() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        for f in &mut facts.steps {
            f.last_success = None;
        }
        let t = tick(&s, &Intent::default(), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states, vec![StepState::Stale; 3]);
    }

    #[test]
    fn a_request_starts_its_source_and_the_rest_wait_until_it_lands() {
        let s = chain();
        let facts = all_fresh(&s, 1);
        let t = tick(&s, &request(&[0], 5), &facts);
        assert_eq!(started(&t), vec![0]);
        assert_eq!(t.states[1], StepState::Fresh);
        assert!(t.closed.is_empty());
    }

    #[test]
    fn a_whole_chain_runs_one_hop_at_a_time_and_then_closes() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let intent = request(&[0], 5);

        let t = tick(&s, &intent, &facts);
        let c0 = start_of(&t, 0);
        run(&mut facts, 0, 6);
        finish(&mut facts, 0, c0, Ok("v0'"));

        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
        assert_eq!(
            t.states[2],
            StepState::Fresh,
            "up to date with what 1 has published"
        );
        assert!(t.closed.is_empty(), "1 is running");
        let c1 = start_of(&t, 1);
        assert_eq!(c1.reads[&0].as_deref(), Some("v0'"));
        run(&mut facts, 1, 7);
        finish(&mut facts, 1, c1, Ok("v1'"));

        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![2]);
        let c2 = start_of(&t, 2);
        run(&mut facts, 2, 8);
        finish(&mut facts, 2, c2, Ok("v2'"));

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);
    }

    #[test]
    fn a_render_that_moved_nothing_leaves_the_index_alone() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let intent = request(&[0], 5);
        let c0 = start_of(&tick(&s, &intent, &facts), 0);
        run(&mut facts, 0, 6);
        finish(&mut facts, 0, c0, Ok("v0'"));
        let c1 = start_of(&tick(&s, &intent, &facts), 1);
        run(&mut facts, 1, 7);
        finish(&mut facts, 1, c1, Ok("v1"));

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[2], StepState::Fresh);
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);
    }

    #[test]
    fn a_source_running_since_before_the_request_runs_once_more() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 0, 3);
        let intent = request(&[0], 5);

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty());
        assert_eq!(t.states[0], StepState::Running);
        assert!(t.stops.is_empty(), "a wanted step is not stopped");

        let c0 = facts.steps[0].last_success.clone().unwrap();
        finish(&mut facts, 0, c0, Ok("v0"));
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![0]);
    }

    #[test]
    fn a_source_that_ran_after_the_request_opened_is_fresh_for_it() {
        let s = chain();
        let facts = all_fresh(&s, 6);
        let t = tick(&s, &request(&[0], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);
    }

    #[test]
    fn a_consumer_does_not_start_while_a_producer_that_does_not_stream_runs() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.steps[1].last_success = None;
        run(&mut facts, 0, 6);
        facts.sinks[0] = Some("v0-sealed".into());

        let t = tick(&s, &request(&[0], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[1], StepState::Waiting(Wait::Upstream(0)));
    }

    #[test]
    fn a_streaming_producer_lets_its_consumer_start_once_it_has_published() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.steps[0].streams_output = true;
        run(&mut facts, 0, 6);
        let intent = request(&[0], 5);

        let t = tick(&s, &intent, &facts);
        assert_eq!(
            t.states[1],
            StepState::Fresh,
            "nothing published yet, so nothing to read"
        );

        facts.sinks[0] = Some("v0-sealed".into());
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
        assert_eq!(start_of(&t, 1).reads[&0].as_deref(), Some("v0-sealed"));
    }

    /// After an upgrade, the index read a render that was still
    /// streaming, and every seal after cost it another pass over a
    /// half-rewritten store.
    #[test]
    fn a_consumer_of_an_upgrade_re_run_waits_for_it_to_finish_streaming() {
        // render 0 streams → index 1; both re-run by the upgrade.
        let s = shape(&[&[], &[0]]);
        let mut facts = all_fresh(&s, 1);
        facts.steps[0].streams_output = true;
        facts.steps[0].needs_rerun = true;
        facts.steps[1].needs_rerun = true;
        run(&mut facts, 0, 6);
        facts.sinks[0] = Some("v0-sealed".into());
        let intent = request(&[0, 1], 5);

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[1], StepState::Waiting(Wait::Upstream(0)), "{t:?}");

        facts.steps[0].needs_rerun = false;
        let c0 = consumed_now(&s.steps[0], &facts);
        finish(&mut facts, 0, c0, Ok("v0-done"));
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
        assert_eq!(start_of(&t, 1).reads[&0].as_deref(), Some("v0-done"));
    }

    /// The re-run's rule reaches below the step that needs it: an index
    /// whose own store kept its shape still waits for a render the
    /// upgrade re-runs.
    #[test]
    fn a_step_below_an_upgrade_re_run_waits_for_it_to_finish_streaming() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.steps[1].streams_output = true;
        facts.steps[1].needs_rerun = true;
        run(&mut facts, 1, 6);
        facts.sinks[1] = Some("v1-sealed".into());

        let t = tick(&s, &request(&[1], 5), &facts);
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)), "{t:?}");
    }

    /// While an upgrade runs, a sync asked for meanwhile waits for it,
    /// rather than downloading into stores the upgrade is rewriting.
    #[test]
    fn a_held_request_starts_nothing_and_stays_open() {
        let s = chain();
        let facts = all_fresh(&s, 1);
        let mut intent = request(&[0], 5);
        intent.requests[0].held = true;

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert!(t.closed.is_empty(), "{t:?}");
        assert_eq!(t.states[0], StepState::Waiting(Wait::Upgrade));
        assert!(!moving(t.states[0]), "nothing below it waits on it");

        intent.requests[0].held = false;
        assert_eq!(started(&tick(&s, &intent, &facts)), vec![0]);
    }

    /// The upgrade held the library until every embed below the index
    /// had run, though browsing reads none of them. It ends at its last
    /// re-run, and what reads that is left for a sync.
    #[test]
    fn a_request_that_ends_at_its_roots_wants_nothing_below_them() {
        // source 0 → render 1 → index 2 → embed 3; the upgrade re-runs 1 and 2.
        let s = shape(&[&[], &[0], &[1], &[2]]);
        let mut facts = all_fresh(&s, 1);
        facts.steps[1].needs_rerun = true;
        facts.steps[2].needs_rerun = true;
        let mut intent = request(&[1, 2], 5);
        intent.requests[0].ends_at_roots = true;

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.scopes[0], vec![false, true, true, false]);
        let c1 = start_of(&t, 1);
        run(&mut facts, 1, 6);
        facts.steps[1].needs_rerun = false;
        finish(&mut facts, 1, c1, Ok("v1'"));
        let c2 = start_of(&tick(&s, &intent, &facts), 2);
        run(&mut facts, 2, 7);
        facts.steps[2].needs_rerun = false;
        finish(&mut facts, 2, c2, Ok("v2'"));

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[3], StepState::Stale, "{t:?}");
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);

        intent.requests[0].ends_at_roots = false;
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![3], "an ordinary request reaches it");
    }

    /// A download held for the upgrade sits above a render the upgrade
    /// re-runs, which waits for everything above it to settle: were the
    /// held download moving, the two would wait on each other for ever.
    #[test]
    fn a_held_download_does_not_keep_the_upgrade_s_re_run_waiting() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.steps[1].needs_rerun = true;
        let mut sync = request(&[0], 5).requests.remove(0);
        sync.held = true;
        let upgrade = request(&[1], 5).requests.remove(0);
        let intent = Intent {
            requests: vec![sync, upgrade],
            turned_off: BTreeSet::new(),
        };

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[0], StepState::Waiting(Wait::Upgrade));
        assert_eq!(started(&t), vec![1]);
    }

    #[test]
    fn a_seal_during_an_invocation_owes_exactly_one_more() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.steps[0].streams_output = true;
        run(&mut facts, 0, 6);
        let intent = request(&[0], 5);

        facts.sinks[0] = Some("seal-1".into());
        let c1 = start_of(&tick(&s, &intent, &facts), 1);
        run(&mut facts, 1, 7);
        facts.sinks[0] = Some("seal-2".into());
        facts.sinks[0] = Some("seal-3".into());
        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "one instance at a time: {t:?}");

        finish(&mut facts, 1, c1, Ok("v1-a"));
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
        let c1 = start_of(&t, 1);
        assert_eq!(c1.reads[&0].as_deref(), Some("seal-3"));
        run(&mut facts, 1, 8);
        finish(&mut facts, 1, c1, Ok("v1-b"));

        let t = tick(&s, &intent, &facts);
        assert!(!started(&t).contains(&1), "{t:?}");
    }

    #[test]
    fn an_exhausted_failure_closes_the_request_failed_and_is_not_restarted() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let intent = request(&[0], 5);
        let c0 = start_of(&tick(&s, &intent, &facts), 0);
        run(&mut facts, 0, 6);
        finish(&mut facts, 0, c0, Err(()));

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[0], StepState::Failed);
        assert_eq!(t.closed, vec![(0, Outcome::Failed { step: 0 })]);
    }

    #[test]
    fn a_new_request_retries_a_failed_step() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let c0 = start_of(&tick(&s, &request(&[0], 5), &facts), 0);
        run(&mut facts, 0, 6);
        finish(&mut facts, 0, c0, Err(()));

        let t = tick(&s, &request(&[0], 9), &facts);
        assert_eq!(started(&t), vec![0]);
    }

    #[test]
    fn a_failed_consumer_tries_again_when_its_producer_moves() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.steps[0].streams_output = true;
        run(&mut facts, 0, 6);
        let intent = request(&[0], 5);
        facts.sinks[0] = Some("seal-1".into());
        let c1 = start_of(&tick(&s, &intent, &facts), 1);
        run(&mut facts, 1, 7);
        finish(&mut facts, 1, c1, Err(()));

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[1], StepState::Failed);
        assert!(t.starts.is_empty());

        facts.sinks[0] = Some("seal-2".into());
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
    }

    #[test]
    fn a_consumer_reads_what_a_failed_producer_committed() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let intent = request(&[0], 5);
        let c0 = start_of(&tick(&s, &intent, &facts), 0);
        run(&mut facts, 0, 6);
        facts.sinks[0] = Some("partial".into());
        finish(&mut facts, 0, c0, Err(()));

        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
        assert_eq!(start_of(&t, 1).reads[&0].as_deref(), Some("partial"));
    }

    /// Two streaming sources into one index, on a first sync. `a` has
    /// sealed and its render has run; `b` has sealed nothing, so its render
    /// waits. The index must not wait with it: `a`'s rows reach the grid
    /// while `b` is still downloading.
    #[test]
    fn a_fan_in_does_not_wait_for_a_render_still_waiting_on_its_download() {
        //  a 0 → render 1 ┐
        //                  ├→ index 4
        //  b 2 → render 3 ┘
        let mut s = shape(&[&[], &[0], &[], &[2], &[1, 3]]);
        s.steps[4].locks = vec![(INDEX, Hold::Shared)];
        let mut facts = all_fresh(&s, 1);
        for i in [0, 2] {
            facts.steps[i].streams_output = true;
            run(&mut facts, i, 6);
        }
        for i in [2, 3, 4] {
            facts.steps[i].last_success = None;
        }
        facts.sinks[2] = None;
        facts.sinks[3] = None;

        let t = tick(&s, &request(&[0, 2], 5), &facts);
        assert_eq!(t.states[3], StepState::Waiting(Wait::Upstream(2)));
        assert!(started(&t).contains(&4), "{t:?}");
    }

    /// A step with `start = "after_inputs_settle"` reads a streaming
    /// producer as one that does not stream, and waits for what is above
    /// that too: a render between its download's seals is still waiting.
    #[test]
    fn a_step_waiting_for_settled_inputs_starts_once_after_its_producers_end() {
        let mut s = chain();
        s.steps[2].waits_for_settled_inputs = true;
        let mut facts = all_fresh(&s, 1);
        facts.steps[0].streams_output = true;
        facts.steps[1].streams_output = true;
        run(&mut facts, 0, 6);
        let intent = request(&[0], 5);

        facts.sinks[0] = Some("seal-1".into());
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1], "the render reads each seal");
        let c1 = start_of(&t, 1);
        run(&mut facts, 1, 7);
        facts.sinks[1] = Some("v1-sealed".into());
        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)));

        finish(&mut facts, 1, c1, Ok("v1-a"));
        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "the download still runs: {t:?}");
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)));

        let c0 = facts.steps[0].last_success.clone().unwrap();
        finish(&mut facts, 0, c0, Ok("v0-final"));
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![1]);
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)));
        let c1 = start_of(&t, 1);
        run(&mut facts, 1, 8);
        finish(&mut facts, 1, c1, Ok("v1-final"));

        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![2]);
        assert_eq!(start_of(&t, 2).reads[&1].as_deref(), Some("v1-final"));
    }

    /// A render that is about to start will rewrite what the index would
    /// read, so the index lets it go first rather than running twice.
    #[test]
    fn a_consumer_waits_for_a_producer_waiting_only_for_a_lock() {
        let mut s = chain();
        s.steps[1].locks = vec![(CPU, Hold::Shared)];
        let mut facts = all_fresh(&s, 1);
        facts.sinks[0] = Some("v0-new".into());
        facts.steps[2].last_success = None;
        s.locks[CPU].slots = 0;
        let t = tick(&s, &request(&[1], 5), &facts);
        assert_eq!(t.states[1], StepState::Waiting(Wait::Lock(CPU)));
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)));
    }

    /// After an upgrade the index's `--prepare` reports `needs_rerun`: its
    /// file is in a shape nothing reads until it runs. An `embed` that read
    /// it while the index waited on its renders failed on that shape.
    #[test]
    fn a_consumer_waits_for_a_producer_that_needs_a_rerun_and_waits_on_its_own_upstream() {
        //  source 0 → render 1 → index 2 → embed 3
        let mut s = shape(&[&[], &[0], &[1], &[2]]);
        s.steps[2].locks = vec![(INDEX, Hold::Shared)];
        s.steps[3].pins_reads = false;
        s.steps[3].locks = Vec::new();
        s.locks[CPU].slots = 0;
        let mut facts = all_fresh(&s, 1);
        for i in [1, 2] {
            facts.steps[i].needs_rerun = true;
        }
        facts.steps[3].last_success = None;
        let intent = request(&[1, 2], 5);

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[1], StepState::Waiting(Wait::Lock(CPU)));
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)));
        assert_eq!(t.states[3], StepState::Waiting(Wait::Upstream(2)), "{t:?}");
        assert!(t.starts.is_empty(), "{t:?}");

        facts.steps[2].needs_rerun = false;
        let t = tick(&s, &intent, &facts);
        assert_eq!(
            started(&t),
            vec![3],
            "an index in this build's shape is read as it is"
        );
    }

    /// The search index globs a render's `.md` files off disk, so it must not
    /// read while the render writes — streaming or not — and the render
    /// must not write while it reads.
    #[test]
    fn an_unpinned_reader_waits_for_a_streaming_producer_to_finish() {
        let mut s = chain();
        s.steps[2].pins_reads = false;
        let mut facts = all_fresh(&s, 1);
        facts.steps[1].streams_output = true;
        run(&mut facts, 1, 6);
        facts.sinks[1] = Some("v1-sealed".into());

        let t = tick(&s, &request(&[1], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(1)));

        s.steps[2].pins_reads = true;
        let t = tick(&s, &request(&[1], 5), &facts);
        assert_eq!(started(&t), vec![2], "a pinned reader reads each seal");
    }

    #[test]
    fn a_writer_waits_while_an_unpinned_reader_of_its_sink_runs() {
        let mut s = chain();
        s.steps[2].pins_reads = false;
        let mut facts = all_fresh(&s, 1);
        facts.sinks[0] = Some("v0-new".into());
        run(&mut facts, 2, 6);

        let t = tick(&s, &request(&[1], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[1], StepState::Waiting(Wait::Reader(2)));

        s.steps[2].pins_reads = true;
        let t = tick(&s, &request(&[1], 5), &facts);
        assert_eq!(started(&t), vec![1], "a pinned reader holds nobody back");
    }

    /// A first sync whose download fails has written nothing. Its render
    /// has nothing to read, so it waits for a download that works instead
    /// of running against a store that is not there.
    #[test]
    fn a_consumer_of_a_producer_that_never_published_is_blocked() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.sinks[0] = None;
        facts.steps[0].last_success = None;
        let intent = request(&[0], 5);
        let c0 = start_of(&tick(&s, &intent, &facts), 0);
        run(&mut facts, 0, 6);
        finish(&mut facts, 0, c0, Err(()));

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[1], StepState::Blocked(0));
        assert_eq!(t.closed, vec![(0, Outcome::Failed { step: 0 })]);
    }

    #[test]
    fn a_blocked_step_fails_a_request_that_reaches_it_but_not_its_producer() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.sinks[0] = None;
        let t = tick(&s, &request(&[1], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.closed, vec![(0, Outcome::Failed { step: 1 })]);
    }

    #[test]
    fn a_turned_off_step_never_starts_and_does_not_hold_its_request_open() {
        let s = chain();
        let facts = all_fresh(&s, 1);
        let mut intent = request(&[0], 5);
        intent.turned_off.insert(0);

        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[0], StepState::Off);
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);
    }

    /// A source stopped by turning it off, and turned on while its request is
    /// still open, runs again: a stopped run is neither a failure nor a
    /// run. Before, it counted as both, and the request closed failed.
    #[test]
    fn a_step_stopped_by_a_turn_off_runs_again_on_turn_on() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let intent = request(&[0], 5);
        let c0 = start_of(&tick(&s, &intent, &facts), 0);
        run(&mut facts, 0, 6);
        finish(&mut facts, 0, c0, Err(()));
        facts.steps[0].last_attempt.as_mut().unwrap().stopped = true;

        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![0], "{t:?}");
        assert!(t.closed.is_empty());
    }

    #[test]
    fn turning_off_a_running_step_stops_it() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 0, 6);
        let mut intent = request(&[0], 5);
        intent.turned_off.insert(0);
        assert_eq!(tick(&s, &intent, &facts).stops, vec![0]);
    }

    #[test]
    fn a_running_step_no_open_request_wants_is_stopped() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 0, 6);
        let t = tick(&s, &Intent::default(), &facts);
        assert_eq!(t.stops, vec![0]);
        assert_eq!(t.states[0], StepState::Running);
    }

    #[test]
    fn stopping_one_request_leaves_the_fan_in_to_the_other() {
        // gmail 0 → render 1 ┐
        //                     ├→ index 4
        // slack 2 → render 3 ┘
        let mut s = shape(&[&[], &[0], &[], &[2], &[1, 3]]);
        s.steps[4].locks = vec![(INDEX, Hold::Shared)];
        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 4, 6);
        let both = Intent {
            requests: vec![
                Request {
                    roots: vec![0],
                    opened: Seq(5),
                    held: false,
                    ends_at_roots: false,
                },
                Request {
                    roots: vec![2],
                    opened: Seq(5),
                    held: false,
                    ends_at_roots: false,
                },
            ],
            turned_off: BTreeSet::new(),
        };
        assert!(tick(&s, &both, &facts).stops.is_empty());

        let slack_only = Intent {
            requests: vec![both.requests[1].clone()],
            turned_off: BTreeSet::new(),
        };
        let t = tick(&s, &slack_only, &facts);
        assert!(t.stops.is_empty(), "{t:?}");
        assert!(!started(&t).contains(&0), "gmail is nobody's any more");
        assert_eq!(t.states[0], StepState::Idle);
    }

    #[test]
    fn a_lock_holds_the_steps_past_its_slots() {
        let mut s = shape(&[&[], &[], &[]]);
        s.locks[NETWORK].slots = 2;
        let facts = all_fresh(&s, 1);
        let t = tick(&s, &request(&[0, 1, 2], 5), &facts);
        assert_eq!(started(&t), vec![0, 1]);
        assert_eq!(t.states[2], StepState::Waiting(Wait::Lock(NETWORK)));
        assert!(t.closed.is_empty());
    }

    #[test]
    fn a_running_step_counts_against_its_locks() {
        let mut s = shape(&[&[], &[]]);
        s.locks[NETWORK].slots = 1;
        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 0, 3);
        let t = tick(&s, &request(&[0, 1], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[1], StepState::Waiting(Wait::Lock(NETWORK)));
    }

    /// A lock of one slot is a mutex: two sources that share an account's
    /// quota never run together, whatever their budget allows.
    #[test]
    fn a_named_mutex_keeps_its_holders_apart_and_nobody_else() {
        let mut s = shape(&[&[], &[], &[]]);
        s.locks.push(LockShape {
            name: "quota".into(),
            slots: 1,
        });
        let quota = s.locks.len() - 1;
        for i in [0, 1] {
            s.steps[i].locks.push((quota, Hold::Shared));
        }
        let facts = all_fresh(&s, 1);
        let t = tick(&s, &request(&[0, 1, 2], 5), &facts);
        assert_eq!(started(&t), vec![0, 2]);
        assert_eq!(t.states[1], StepState::Waiting(Wait::Lock(quota)));
    }

    /// Exclusive takes every slot: it waits for every shared holder, and
    /// every shared holder waits for it.
    #[test]
    fn an_exclusive_holder_runs_alone() {
        let mut s = shape(&[&[], &[], &[]]);
        s.locks.push(LockShape {
            name: "gpu".into(),
            slots: 3,
        });
        let gpu = s.locks.len() - 1;
        s.steps[0].locks.push((gpu, Hold::Shared));
        s.steps[1].locks.push((gpu, Hold::Exclusive));
        s.steps[2].locks.push((gpu, Hold::Shared));

        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 0, 3);
        let t = tick(&s, &request(&[0, 1, 2], 5), &facts);
        assert_eq!(t.states[1], StepState::Waiting(Wait::Lock(gpu)));
        assert_eq!(started(&t), vec![2], "shared holders share");

        let mut facts = all_fresh(&s, 1);
        run(&mut facts, 1, 3);
        let t = tick(&s, &request(&[0, 1, 2], 5), &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[0], StepState::Waiting(Wait::Lock(gpu)));
        assert_eq!(t.states[2], StepState::Waiting(Wait::Lock(gpu)));
    }

    #[test]
    fn a_changed_definition_makes_a_fresh_step_stale() {
        let mut s = chain();
        let facts = all_fresh(&s, 1);
        s.steps[1].fingerprint = "fp1-edited".into();
        let t = tick(&s, &request(&[1], 5), &facts);
        assert_eq!(started(&t), vec![1]);
    }

    /// A step whose `--prepare` reported `needs_rerun` is due
    /// for the request that reaches it, though nothing it reads moved, and
    /// is left alone by a request that does not: a sync of one source never
    /// re-renders another.
    #[test]
    fn a_step_that_needs_a_rerun_runs_only_for_a_request_that_reaches_it() {
        let s = shape(&[&[], &[0], &[], &[2]]);
        let mut facts = all_fresh(&s, 1);
        facts.steps[3].needs_rerun = true;

        let t = tick(&s, &request(&[0], 5), &facts);
        assert_eq!(started(&t), vec![0]);
        assert_eq!(t.states[3], StepState::Stale);

        let t = tick(&s, &request(&[3], 5), &facts);
        assert_eq!(started(&t), vec![3]);
    }

    #[test]
    fn a_step_outside_every_request_is_left_alone_however_stale() {
        let s = shape(&[&[], &[0], &[], &[2]]);
        let mut facts = all_fresh(&s, 1);
        facts.steps[3].last_success = None;
        let t = tick(&s, &request(&[0], 5), &facts);
        assert_eq!(started(&t), vec![0]);
        assert_eq!(t.states[3], StepState::Stale);
    }

    /// Under the free-space floor nothing starts and what runs is
    /// stopped, but the request stays open, so the sync picks up where it
    /// was once space is freed rather than closing as done.
    #[test]
    fn a_low_disk_stops_what_runs_and_holds_the_request_open_until_it_clears() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        let intent = request(&[0], 5);
        let c0 = start_of(&tick(&s, &intent, &facts), 0);
        run(&mut facts, 0, 6);

        facts.low_disk = true;
        let t = tick(&s, &intent, &facts);
        assert_eq!(t.stops, vec![0], "the running download is stopped");
        assert!(t.starts.is_empty(), "{t:?}");

        let r = facts.steps[0].running.take().unwrap();
        facts.steps[0].last_attempt = Some(Attempt {
            started: r.started,
            failed: true,
            stopped: true,
            consumed: c0,
            number: 1,
            failure: None,
        });
        let t = tick(&s, &intent, &facts);
        assert!(t.starts.is_empty(), "{t:?}");
        assert_eq!(t.states[0], StepState::Waiting(Wait::DiskSpace));
        assert!(t.closed.is_empty(), "the request waits for space");

        facts.low_disk = false;
        let t = tick(&s, &intent, &facts);
        assert_eq!(
            started(&t),
            vec![0],
            "space is back: the download runs again"
        );
    }

    /// A step the prepare pass has not reached waits, and its request
    /// stays open; a step it does not keep waiting runs beside it.
    #[test]
    fn a_step_being_prepared_waits_and_holds_its_request_open() {
        let s = shape(&[&[], &[]]);
        let mut facts = all_fresh(&s, 1);
        facts.steps[0].preparing = true;
        let intent = request(&[0, 1], 5);
        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[0], StepState::Waiting(Wait::Prepare));
        assert_eq!(started(&t), vec![1], "the step it does not hold runs");
        assert!(t.closed.is_empty(), "the request waits for the pass");

        facts.steps[0].preparing = false;
        let t = tick(&s, &intent, &facts);
        assert!(started(&t).contains(&0), "{t:?}");
    }

    /// A step with nothing to do is not waiting on the disk: a request
    /// whose scope is up to date still closes while the disk is low.
    #[test]
    fn a_low_disk_does_not_hold_a_request_with_nothing_due() {
        let s = chain();
        let mut facts = all_fresh(&s, 1);
        facts.low_disk = true;
        let t = tick(&s, &request(&[1], 5), &facts);
        assert_eq!(t.closed, vec![(0, Outcome::Done)]);
    }

    /// The step fails `kind` as the attempt `start` was, its process
    /// ending at `ended`.
    fn fail(facts: &mut Facts, step: StepIx, start: &Start, kind: FailureKind, ended: Instant) {
        let r = facts.steps[step].running.take().expect("was running");
        facts.steps[step].last_attempt = Some(Attempt {
            started: r.started,
            failed: true,
            stopped: false,
            consumed: start.consumed.clone(),
            number: start.attempt,
            failure: Some((kind, ended)),
        });
    }

    /// A transient failure with attempts left is a wait, not a failure:
    /// the step holds no lock while it backs off, so another step takes
    /// the one slot; what reads it waits; the request stays open; and once
    /// the backoff is out it starts again as the next attempt, the wait
    /// doubling each time. Before, a retry waited inside its invocation,
    /// holding its lock and reading as running.
    #[test]
    fn a_failure_that_is_retried_waits_out_its_backoff_holding_no_lock() {
        // Sources 0 and 1 share the one network slot; 2 reads 0.
        let mut s = shape(&[&[], &[], &[0]]);
        s.locks[NETWORK].slots = 1;
        s.retry.backoff = Duration::from_secs(10);
        let mut facts = all_fresh(&s, 1);
        facts.steps[2].last_success = None;
        let t0 = Instant::now();
        facts.now = t0;
        let intent = request(&[0, 1], 5);

        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![0], "1 waits for the network slot");
        let first = t.starts[0].clone();
        assert_eq!(first.attempt, 1);
        run(&mut facts, 0, 6);
        fail(&mut facts, 0, &first, FailureKind::Transient, t0);

        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[0], StepState::Waiting(Wait::Backoff));
        assert_eq!(started(&t), vec![1], "0's slot is free while it backs off");
        assert_eq!(t.states[2], StepState::Waiting(Wait::Upstream(0)));
        assert_eq!(t.wake_at, Some(t0 + Duration::from_secs(10)));
        assert!(t.closed.is_empty(), "{t:?}");
        let one = t.starts[0].clone();
        run(&mut facts, 1, 7);
        finish(&mut facts, 1, one.consumed, Ok("v1"));

        facts.now = t0 + Duration::from_secs(10);
        let t = tick(&s, &intent, &facts);
        assert_eq!(started(&t), vec![0], "the backoff is out");
        let second = t.starts[0].clone();
        assert_eq!(second.attempt, 2);
        run(&mut facts, 0, 8);
        let ended = facts.now;
        fail(&mut facts, 0, &second, FailureKind::Transient, ended);
        let t = tick(&s, &intent, &facts);
        assert_eq!(
            t.wake_at,
            Some(t0 + Duration::from_secs(30)),
            "the second wait is twice the first"
        );
    }

    /// The last attempt's failure is the step's: it is not tried again,
    /// and the request closes failed. A failure of a kind that is not
    /// retried is the last attempt at once.
    #[test]
    fn the_last_attempt_fails_the_step_and_closes_its_request() {
        let mut s = shape(&[&[]]);
        s.retry.transient_attempts = 2;
        let mut facts = all_fresh(&s, 1);
        let t0 = Instant::now();
        facts.now = t0;
        let intent = request(&[0], 5);
        let mut start = tick(&s, &intent, &facts).starts[0].clone();
        start.attempt = 2;
        run(&mut facts, 0, 6);
        fail(&mut facts, 0, &start, FailureKind::Transient, t0);
        let t = tick(&s, &intent, &facts);
        assert_eq!(t.states[0], StepState::Failed);
        assert_eq!(t.wake_at, None);
        assert_eq!(t.closed, vec![(0, Outcome::Failed { step: 0 })]);

        let first = Start {
            attempt: 1,
            ..start
        };
        run(&mut facts, 0, 7);
        fail(&mut facts, 0, &first, FailureKind::Auth, t0);
        assert_eq!(tick(&s, &intent, &facts).states[0], StepState::Failed);
    }
}
