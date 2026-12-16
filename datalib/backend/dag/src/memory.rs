//! A subprocess step's memory, sampled on an interval through
//! [`TreeMemory`] and reported as two of the step's metrics. It measures;
//! nothing here limits a process.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use datalib_process_memory::TreeMemory;

use crate::events::{Event, EventSink};
use crate::step::StepId;

/// The resident bytes the step and everything it spawned hold now. Set to
/// zero when the step ends, so a finished step does not keep its last
/// reading as a current one.
pub const RSS_BYTES: &str = "rss_bytes";

/// The most [`RSS_BYTES`] has read during this attempt, raised at exit to
/// the step process's own lifetime peak where the kernel keeps one
/// ([`lifetime_peak_after_exit`]).
pub const RSS_PEAK_BYTES: &str = "rss_peak_bytes";

/// Shorter than the run store's five-second floor between samples, so the
/// peak, which the store does not coalesce away, catches a spike between
/// two stored samples.
const SAMPLE_EVERY: Duration = Duration::from_secs(2);

/// Reports a step's memory while it runs. Dropping it stops the sampling
/// and reports [`RSS_BYTES`] as zero, on every path out of the step;
/// [`MemoryWatch::finish`] does that too, after a last word on the peak.
pub(crate) struct MemoryWatch {
    task: tokio::task::JoinHandle<()>,
    peak: Arc<AtomicU64>,
    step: StepId,
    sink: Arc<dyn EventSink>,
}

impl MemoryWatch {
    pub(crate) fn start(pid: u32, step: &str, sink: &Arc<dyn EventSink>) -> Self {
        let peak = Arc::new(AtomicU64::new(0));
        let task = {
            let step = step.to_string();
            let sink = sink.clone();
            let peak = peak.clone();
            tokio::spawn(async move {
                let mut memory = TreeMemory::default();
                let mut tick = tokio::time::interval(SAMPLE_EVERY);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tick.tick().await;
                    let sampled = tokio::task::spawn_blocking(move || {
                        let rss = memory.measure(&[pid])[0];
                        (memory, rss)
                    })
                    .await;
                    let Ok((back, rss)) = sampled else { return };
                    memory = back;
                    emit(&sink, &step, RSS_BYTES, rss);
                    if rss > peak.fetch_max(rss, Ordering::Relaxed) {
                        emit(&sink, &step, RSS_PEAK_BYTES, rss);
                    }
                }
            })
        };
        Self {
            task,
            peak,
            step: step.to_string(),
            sink: sink.clone(),
        }
    }

    /// Ends the watch once the step has exited. A step that lived less
    /// than one interval was sampled only as it started, so its own
    /// lifetime peak, where there is one, is the better answer.
    pub(crate) fn finish(self, lifetime_peak: Option<u64>) {
        self.task.abort();
        if let Some(lifetime) = lifetime_peak {
            if lifetime > self.peak.load(Ordering::Relaxed) {
                emit(&self.sink, &self.step, RSS_PEAK_BYTES, lifetime);
            }
        }
    }
}

/// The most memory `pid`, a child of this process, ever held: its lifetime
/// peak physical footprint, which macOS keeps for an exited child until it
/// is reaped. Blocks until the child exits and leaves it unreaped, for the
/// `wait` that follows. `None` where the kernel keeps no peak past exit —
/// Linux hands it only to the reaper, and the reap belongs to `process-wrap`.
pub(crate) fn lifetime_peak_after_exit(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        use rustix::io::Errno;
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
        let child = Pid::from_raw(i32::try_from(pid).ok()?)?;
        // `NOWAIT` reaps nothing, so until the `wait` that follows, `pid`
        // is our zombie and cannot be reused.
        loop {
            match waitid(
                WaitId::Pid(child),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            ) {
                Ok(_) => break,
                Err(Errno::INTR) => continue,
                Err(_) => return None,
            }
        }
        // Safety: `usage` is a plain struct of integers, valid all zero, and
        // writable for the size `RUSAGE_INFO_V4` names; `pid` is the zombie
        // held above, so the read names this process and no other.
        unsafe {
            let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
            let read = libc::proc_pid_rusage(
                child.as_raw_nonzero().get(),
                libc::RUSAGE_INFO_V4,
                std::ptr::from_mut(&mut usage).cast(),
            );
            (read == 0).then_some(usage.ri_lifetime_max_phys_footprint)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

impl Drop for MemoryWatch {
    fn drop(&mut self) {
        // A sample still being read finishes on its blocking thread, but
        // the aborted task never emits it, so the zero below is the last word.
        self.task.abort();
        emit(&self.sink, &self.step, RSS_BYTES, 0);
    }
}

fn emit(sink: &Arc<dyn EventSink>, step: &str, name: &str, bytes: u64) {
    sink.emit(&Event::Metric {
        step: step.to_string(),
        name: name.to_string(),
        labels: Default::default(),
        value: i64::try_from(bytes).unwrap_or(i64::MAX),
    });
}
