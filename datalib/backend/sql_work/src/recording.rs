//! Every statement run on the files under one folder, each with its work,
//! while a [`Recording`] of that folder lives: what a test compares when
//! it asks whether a statement's work grows with what else a store holds.
//! A folder, not a thread, because sqlx steps each connection on a thread
//! of its own, and tests in one binary each keep their stores in a folder
//! of their own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::Work;

/// One run of one statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// The statement as written, its parameters unexpanded.
    pub sql: String,
    pub file: String,
    pub work: Work,
}

/// How much more a statement may do beside a larger store. An index lookup's
/// steps hardly grow with the table; a statement that reads what else the
/// store holds does as many times more as the store is larger.
const FACTOR: u64 = 2;
/// Steps any run may add whatever it took in the smaller store.
const SLACK: u64 = 50;

/// The statements that did more in `large` than the same piece of work did in
/// `small`, a store holding less besides: the costliest run of each, and how
/// often it ran. Files are told apart by their names alone.
pub fn grew(small: &[Ran], large: &[Ran]) -> Vec<String> {
    let [small, large] = [small, large].map(|ran| {
        let mut of: BTreeMap<(&str, &str), (u64, u64)> = BTreeMap::new();
        for r in ran {
            if crate::judge::reads_or_writes_rows(&r.sql) {
                let file = r.file.rsplit('/').next().unwrap_or_default();
                let (runs, steps) = of.entry((file, &r.sql)).or_default();
                *runs += 1;
                *steps = r.work.vm_steps.max(*steps);
            }
        }
        of
    });
    assert!(!small.is_empty(), "no statement was recorded");
    let mut grew = Vec::new();
    for ((file, sql), (runs, steps)) in large {
        let (was_runs, was_steps) = small.get(&(file, sql)).copied().unwrap_or_default();
        if runs > FACTOR * was_runs || steps > FACTOR * was_steps + SLACK {
            let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            grew.push(format!(
                "{file}: {was_runs} runs, {was_steps} steps at most; \
                 now {runs} runs, {steps} steps at most: {sql}"
            ));
        }
    }
    grew
}

type Sink = Arc<Mutex<Vec<Ran>>>;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static RECORDINGS: Mutex<Vec<(Vec<PathBuf>, Sink)>> = Mutex::new(Vec::new());

/// Records until dropped. [`Recording::take`] hands over what it holds.
pub struct Recording {
    sink: Sink,
}

/// Start recording every statement run on a file under `dir`, on any
/// connection opened from now on.
pub fn record_under(dir: &Path) -> Recording {
    crate::install();
    let mut dirs = vec![dir.to_path_buf()];
    // A temporary folder on a mac is reached through a link
    // (`/var` → `/private/var`), and SQLite may name a file either way.
    if let Ok(real) = dir.canonicalize() {
        if real != dir {
            dirs.push(real);
        }
    }
    let sink = Sink::default();
    lock(&RECORDINGS).push((dirs, sink.clone()));
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    Recording { sink }
}

impl Recording {
    /// What was recorded since the start or the last take.
    pub fn take(&self) -> Vec<Ran> {
        std::mem::take(&mut *lock(&self.sink))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        lock(&RECORDINGS).retain(|(_, sink)| !Arc::ptr_eq(sink, &self.sink));
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn any() -> bool {
    ACTIVE.load(Ordering::Relaxed) > 0
}

pub(crate) fn note(sql: &str, file: &str, work: Work) {
    let file_path = Path::new(file);
    for (dirs, sink) in lock(&RECORDINGS).iter() {
        if dirs.iter().any(|d| file_path.starts_with(d)) {
            lock(sink).push(Ran {
                sql: sql.to_string(),
                file: file.to_string(),
                work,
            });
        }
    }
}

/// A recording a panicking test left poisoned still records.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
