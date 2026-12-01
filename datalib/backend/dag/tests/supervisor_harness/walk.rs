//! A seeded random walk over everything the scenarios do one at a time:
//! sources `a` and `b`, a consumer `c` of `a`, a fan-in `d` of both, and
//! syncs (one at a time, or one per source at once, as Sync everything
//! opens them), stops, steps turned
//! off and on, and every way a step can end, in any order. The invariants are
//! checked as it goes (one process per step, on every start) and after
//! each episode. `HARNESS_SEED=<n>` replays one walk; `HARNESS_SEEDS=<n>`
//! runs that many.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use datalib_supervisor_store::state::StateKind;
use datalib_supervisor_store::store::RequestOutcome;

use crate::harness::{reads, source, Clocks, Harness, Progress, Seen};

/// At most this many walks at once, which the target's `cpu:4` tag
/// claims: more than the cores it is given is a test of the scheduler
/// under overload, where a writer descheduled between its commit and its
/// announcement for two backstops reads as a miss.
const AT_ONCE: usize = 4;
/// All the walks together, well inside the target's 60 s: past it, the
/// watchdog names every walk still running and what it is waiting for,
/// rather than leaving a bare TIMEOUT.
const BUDGET: Duration = Duration::from_secs(40);
const EPISODES: usize = 4;
const ACTIONS: usize = 12;
const STEPS: [&str; 4] = ["a", "b", "c", "d"];

/// splitmix64: enough randomness for a walk, and the same walk for a seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

/// What the walk knows of a puppet it may tell things to.
#[derive(Default)]
struct Puppet {
    /// The process now running, if it is reading instructions.
    listening: Option<i32>,
}

struct Walk {
    h: Harness,
    rng: Rng,
    puppets: BTreeMap<&'static str, Puppet>,
    open: Vec<String>,
    stopped: BTreeSet<String>,
    turned_off: BTreeSet<&'static str>,
    /// Per source: how many runs its requests and turn-ons allow.
    allowed: BTreeMap<&'static str, usize>,
    /// Per source: what the walk did that allows a run, for the message
    /// when a source runs more often than that.
    allowances: BTreeMap<&'static str, Vec<String>>,
    requests: Vec<String>,
    version: u32,
}

impl Walk {
    fn absorb(&mut self, step: &str, pid: i32, what: &str) {
        let Some(p) = self.puppets.get_mut(step) else {
            return;
        };
        if what.starts_with("started") {
            p.listening = Some(pid);
        } else if p.listening == Some(pid)
            && [
                "sigint",
                "did stall",
                "did spin",
                "did ok",
                "did fail",
                "did exit",
                "did crash",
                "did kill",
            ]
            .iter()
            .any(|end| what.starts_with(end))
        {
            p.listening = None;
        }
    }

    fn take_acks(&mut self) {
        for (step, pid, what) in self.h.take_acks() {
            self.absorb(&step, pid, &what);
        }
    }

    async fn sync(&mut self) {
        let roots: &[&str] = self.rng.pick(&[&["a"][..], &["b"], &["a", "b"], &["c"]]);
        self.open_sync(roots).await;
    }

    /// What Sync everything opens: a sync of each source, at once.
    async fn sync_everything(&mut self) {
        for source in ["a", "b"] {
            self.open_sync(&[source]).await;
        }
    }

    async fn open_sync(&mut self, roots: &[&'static str]) {
        for r in roots {
            if let Some(n) = self.allowed.get_mut(r) {
                *n += 1;
            }
            if let Some(log) = self.allowances.get_mut(r) {
                log.push(format!("sync {roots:?}"));
            }
        }
        // The walk goes on at once, without waiting for the loop to start
        // serving the request (`Store::serving_started`).
        let id = self.h.sync(roots).await;
        self.open.push(id.clone());
        self.requests.push(id);
    }

    async fn stop(&mut self) {
        if self.open.is_empty() {
            return;
        }
        let id = self.open.remove(self.rng.below(self.open.len()));
        self.stopped.insert(id.clone());
        self.h.stop(&id).await;
        self.h.closed(&id).await;
    }

    async fn turn_off(&mut self) {
        let step = *self.rng.pick(&STEPS);
        if !self.turned_off.insert(step) {
            return;
        }
        self.h.turn_off(step).await;
        let what = format!("{step} to read off");
        self.h
            .until(&what, |s| {
                let st = s.record.steps.get(step)?;
                (st.turned_off_by.as_deref() == Some("person")).then_some(())
            })
            .await;
    }

    async fn turn_on(&mut self) {
        let Some(&step) = self
            .turned_off
            .iter()
            .nth(self.rng.below(self.turned_off.len().max(1)))
        else {
            return;
        };
        self.turned_off.remove(step);
        if let Some(n) = self.allowed.get_mut(step) {
            *n += 1;
        }
        if let Some(log) = self.allowances.get_mut(step) {
            log.push("turn_on".to_string());
        }
        self.h.turn_on(step).await;
        let what = format!("{step} to read on");
        self.h
            .until(&what, |s| {
                let turned_off = s
                    .record
                    .steps
                    .get(step)
                    .and_then(|st| st.turned_off_by.as_ref());
                turned_off.is_none().then_some(())
            })
            .await;
    }

    /// Tell a puppet that is reading instructions to do something, and
    /// wait for it to say it did, or to be stopped first.
    async fn tell(&mut self) {
        self.take_acks();
        let listening: Vec<(&'static str, i32)> = self
            .puppets
            .iter()
            .filter_map(|(s, p)| Some((*s, p.listening?)))
            .collect();
        if listening.is_empty() {
            return;
        }
        let (step, pid) = *self.rng.pick(&listening);
        self.version += 1;
        let v = self.version;
        let mut choices = vec![
            format!("ok v{v}"),
            "fail transient".to_string(),
            "fail data".to_string(),
            "exit 3".to_string(),
            "crash".to_string(),
            "kill".to_string(),
            "stall".to_string(),
            "on_stop ignore".to_string(),
            "reads".to_string(),
            format!("metric rows {v}"),
        ];
        if step == "a" || step == "b" {
            choices.extend(["streams".to_string(), format!("seal s{v} {v}")]);
        }
        let instruction = self.rng.pick(&choices).clone();
        self.h.tell(step, &instruction);
        let want = if instruction == "reads" {
            "reads".to_string()
        } else {
            format!("did {instruction}")
        };
        let what = format!("{step} [{pid}] to do {instruction:?} or be stopped");
        let answer = self
            .h
            .wait_while_alive(pid, &what, |s| match s {
                Seen::Ack {
                    step: st,
                    pid: p,
                    what: w,
                } if st == step && *p == pid && (w.starts_with(&want) || w == "sigint") => {
                    Some((w.clone(), *p))
                }
                _ => None,
            })
            .await;
        match answer {
            Some((w, p)) => self.absorb(step, p, &w),
            // Killed before it could say so; the instruction waits in its
            // pipe for the step's next process.
            None => {
                if let Some(puppet) = self.puppets.get_mut(step) {
                    puppet.listening = None;
                }
            }
        }
    }

    /// A step names only requests still open, and only while it has work
    /// left in them: running, waiting, or up to date with something above
    /// it still moving. The requests are read before the `LoopState`, since
    /// the loop saves a step's row before it closes a request.
    async fn check_served(&mut self) {
        let requests = self.h.state().await.requests;
        let record = self.h.state().await.record;
        for (step, st) in &record.steps {
            if st.requests.is_empty() {
                continue;
            }
            let working = matches!(
                st.state,
                Some(StateKind::Running | StateKind::Waiting | StateKind::Fresh)
            );
            if !working {
                self.h.fail(&format!(
                    "{step} reads {:?} and still names {:?}",
                    st.state, st.requests
                ));
            }
            for id in &st.requests {
                let closed = requests.iter().any(|r| &r.id == id && r.closed.is_some());
                if closed {
                    self.h
                        .fail(&format!("{step} names {id}, which had already closed"));
                }
            }
        }
    }

    /// Stop everything and wait for the loop to be at rest; then check.
    async fn quiesce(&mut self) {
        for id in std::mem::take(&mut self.open) {
            self.stopped.insert(id.clone());
            self.h.stop(&id).await;
        }
        for step in std::mem::take(&mut self.turned_off) {
            self.h.turn_on(step).await;
        }
        let requests = self.requests.clone();
        self.h
            .until(
                "every request closed, every invocation ended, and no step naming a request",
                |s| {
                    let closed = requests.iter().all(|id| s.outcome(id).is_some());
                    let ended = s.invocations.iter().all(|(_, end)| end.is_some());
                    let named = s.record.steps.values().any(|st| !st.requests.is_empty());
                    (closed && ended && !named).then_some(())
                },
            )
            .await;
        let state = self.h.state().await;
        for id in &self.requests {
            let outcome = state.outcome(id).flatten();
            if outcome == Some(RequestOutcome::Stopped) && !self.stopped.contains(id) {
                self.h
                    .fail(&format!("{id} closed as stopped, and nobody stopped it"));
            }
        }
        for (step, allowed) in &self.allowed {
            // A retry is the same run tried again, not a run of its own.
            let ran = state
                .invocations
                .iter()
                .filter(|(row, end)| {
                    row.step == *step && end.as_ref().is_none_or(|e| e.attempts <= 1)
                })
                .count();
            if ran > *allowed {
                let runs: Vec<String> = state
                    .invocations
                    .iter()
                    .filter(|(row, _)| row.step == *step)
                    .map(|(row, end)| match end {
                        Some(e) => format!(
                            "{} {} (attempts {}, exit {:?}, signal {:?})",
                            row.started_at_utc, e.outcome, e.attempts, e.exit_code, e.signal
                        ),
                        None => format!("{} still open", row.started_at_utc),
                    })
                    .collect();
                self.h.fail(&format!(
                    "{step} ran {ran} times; its syncs and turn-ons allow {allowed}\n\
                     its runs:\n  {}\nwhat allowed them:\n  {}",
                    runs.join("\n  "),
                    self.allowances[step].join("\n  ")
                ));
            }
        }
        // Every invocation has ended, so every process it ran has.
        let live = self.h.live_puppets();
        if !live.is_empty() {
            self.h
                .fail(&format!("puppets outlived their invocations: {live:?}"));
        }
        self.take_acks();
        for p in self.puppets.values_mut() {
            p.listening = None;
        }
    }
}

/// Each walk still running, and its harness's progress once it has one.
type Running = Arc<Mutex<BTreeMap<u64, Option<Arc<Mutex<Progress>>>>>>;

async fn walk(seed: u64, running: Running) {
    running.lock().unwrap().insert(seed, None);
    let clocks = Clocks {
        stop_grace: Duration::from_millis(20),
        backoff: Duration::ZERO,
        ..Clocks::default()
    };
    let steps = [
        source("a"),
        source("b"),
        reads("c", &["a"]),
        reads("d", &["a", "b"]),
    ];
    let mut h = Harness::with(&steps, clocks).await;
    h.context = format!("walk seed {seed} (replay: HARNESS_SEED={seed}): ");
    running.lock().unwrap().insert(seed, Some(h.progress()));
    let mut w = Walk {
        h,
        rng: Rng(seed),
        puppets: STEPS.iter().map(|s| (*s, Puppet::default())).collect(),
        open: Vec::new(),
        stopped: BTreeSet::new(),
        turned_off: BTreeSet::new(),
        allowed: [("a", 0), ("b", 0)].into_iter().collect(),
        allowances: [("a", Vec::new()), ("b", Vec::new())].into_iter().collect(),
        requests: Vec::new(),
        version: 0,
    };
    for episode in 0..EPISODES {
        w.h.say(format!("walk: episode {episode}"));
        for _ in 0..ACTIONS {
            match w.rng.below(11) {
                0..=2 => w.sync().await,
                3 => w.sync_everything().await,
                4 => w.stop().await,
                5 => w.turn_off().await,
                6 => w.turn_on().await,
                _ => w.tell().await,
            }
            w.check_served().await;
        }
        w.quiesce().await;
    }
    w.h.finish().await;
    running.lock().unwrap().remove(&seed);
}

fn seeds() -> Vec<u64> {
    let var = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    match (var("HARNESS_SEED"), var("HARNESS_SEEDS")) {
        (Some(seed), _) => vec![seed],
        (None, n) => (1..=n.unwrap_or(32)).collect(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn random_walks_keep_every_invariant() {
    let at_once = std::thread::available_parallelism().map_or(AT_ONCE, |n| n.get().min(AT_ONCE));
    let running = Running::default();
    let _watching = watchdog(running.clone());
    let mut set = tokio::task::JoinSet::new();
    for seed in seeds() {
        if set.len() == at_once {
            joined(set.join_next().await);
        }
        set.spawn(walk(seed, running.clone()));
    }
    while let Some(done) = set.join_next().await {
        joined(Some(done));
    }
}

fn joined(done: Option<Result<(), tokio::task::JoinError>>) {
    if let Some(Err(e)) = done {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// A thread of its own, so it fires even if the walks have wedged the
/// runtime. It writes to stderr directly, since libtest captures what a
/// test prints until the test ends, and a stuck one never does. Dropping
/// what it returns calls it off.
fn watchdog(running: Running) -> mpsc::Sender<()> {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if rx.recv_timeout(BUDGET) != Err(mpsc::RecvTimeoutError::Timeout) {
            return;
        }
        let running = running.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = format!(
            "the walks outlived their {BUDGET:?} budget; {} still running\n",
            running.len()
        );
        for (seed, progress) in running.iter() {
            let report = match progress {
                Some(p) => p.lock().unwrap_or_else(|e| e.into_inner()).report(),
                None => "setting up its harness".to_string(),
            };
            out += &format!("\n=== walk seed {seed} (replay: HARNESS_SEED={seed}) ===\n{report}\n");
        }
        let _ = std::io::stderr().write_all(out.as_bytes());
        std::process::exit(1);
    });
    tx
}
