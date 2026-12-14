//! What a process holds in memory: the resident memory of it and every
//! process below it. The runner samples each subprocess step's with it,
//! and the server its applets'.

use std::collections::{HashMap, HashSet};
use std::sync::Once;

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Debug, Clone, Copy)]
struct Proc {
    parent: Option<u32>,
    rss: u64,
}

/// The resident bytes of `root` and of every process whose chain of
/// parents reaches it. A process whose parent exits is handed to init and
/// drops out of the sum, so it is a floor, not an exact total.
fn tree_rss(procs: &HashMap<u32, Proc>, root: u32) -> u64 {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, p) in procs {
        if let Some(parent) = p.parent {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut total = 0;
    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        // A snapshot taken while pids are reused can, in principle, link a
        // process to its own descendant.
        if !seen.insert(pid) {
            continue;
        }
        let Some(p) = procs.get(&pid) else { continue };
        total += p.rss;
        stack.extend(children.get(&pid).into_iter().flatten());
    }
    total
}

/// Reads the resident memory of process trees. Keep one and call
/// [`TreeMemory::measure`] on an interval; it holds what it learned of every
/// process between calls.
pub struct TreeMemory {
    sys: System,
}

impl Default for TreeMemory {
    fn default() -> Self {
        // On Linux sysinfo otherwise keeps a `/proc` file open for every
        // process it has read, up to half the descriptor limit, and the
        // process shares that limit with every store it opens.
        static NO_HELD_FILES: Once = Once::new();
        NO_HELD_FILES.call_once(|| {
            sysinfo::set_open_files_limit(0);
        });
        Self { sys: System::new() }
    }
}

impl TreeMemory {
    /// The resident bytes under each of `roots`, in order, from one read
    /// of every process on the machine: a few milliseconds of system
    /// calls, so not on an async worker.
    pub fn measure(&mut self, roots: &[u32]) -> Vec<u64> {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            // Without tasks, or Linux lists each thread as a process of its
            // own and the sum counts its memory once per thread.
            ProcessRefreshKind::nothing().with_memory().without_tasks(),
        );
        let procs = self
            .sys
            .processes()
            .iter()
            .filter(|(_, p)| p.thread_kind().is_none())
            .map(|(pid, p)| {
                let proc = Proc {
                    parent: p.parent().map(|parent| parent.as_u32()),
                    rss: p.memory(),
                };
                (pid.as_u32(), proc)
            })
            .collect();
        roots.iter().map(|&root| tree_rss(&procs, root)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn procs(rows: &[(u32, Option<u32>, u64)]) -> HashMap<u32, Proc> {
        rows.iter()
            .map(|&(pid, parent, rss)| (pid, Proc { parent, rss }))
            .collect()
    }

    /// The step's own memory is the small part when it is a wrapper: the
    /// `embed` step's node child holds the model. Counting only the pid
    /// would report a shell's megabyte.
    #[test]
    fn a_step_counts_its_children_and_theirs_and_nothing_beside_it() {
        let table = procs(&[
            (1, None, 1_000),
            (10, Some(1), 5),     // the runner
            (20, Some(10), 7),    // the step
            (21, Some(20), 100),  // its child
            (22, Some(21), 1000), // its grandchild
            (30, Some(10), 9999), // another step
        ]);
        assert_eq!(tree_rss(&table, 20), 1107);
    }

    #[test]
    fn a_step_that_has_exited_holds_nothing() {
        let table = procs(&[(1, None, 1_000), (21, Some(20), 100)]);
        assert_eq!(tree_rss(&table, 20), 0);
    }

    /// A parent loop must not hang the sampler.
    #[test]
    fn a_loop_of_parents_is_counted_once_and_ends() {
        let table = procs(&[(20, Some(21), 7), (21, Some(20), 100)]);
        assert_eq!(tree_rss(&table, 20), 107);
    }
}
