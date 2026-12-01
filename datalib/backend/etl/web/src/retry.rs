//! The limits the shared HTTP chokepoint enforces on one source's
//! download: when it gives up, and how many requests it has out at once.
//! The step's ingest driver builds them from the source's download params
//! and installs them for the run with [`scope`].

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::{Semaphore, SemaphorePermit};

use crate::download_params::DownloadParams;

/// Per-source give-up state, accumulated at the shared HTTP chokepoint for
/// the duration of one source's download. Cheap to clone behind the `Arc`
/// [`RetryGuard::from_params`] returns.
pub struct RetryGuard {
    /// Give up once `last_progress.elapsed()` reaches this.
    max_time_without_progress: Duration,
    /// Give up once `sequential_failures` reaches this.
    max_sequential_failures: u64,
    /// First backoff after a retryable failure with no `Retry-After`.
    initial_backoff: Duration,
    /// Ceiling the exponential backoff doubles up to.
    max_backoff: Duration,
    /// Consecutive retryable failures since the last success. Reset to 0 by
    /// [`RetryGuard::on_progress`].
    sequential_failures: AtomicU64,
    /// Instant of the last success (or guard creation). The
    /// time-without-progress budget is measured from here.
    last_progress: Mutex<Instant>,
    /// Ends a backoff sleep early when the step is asked to stop.
    stop: datalib_etl::stop::StopFlag,
    /// Why the source gave up, once it has: the next request it makes
    /// stops it instead of leaving.
    gave_up: OnceLock<String>,
    /// One permit per request the source may have out at once. A download
    /// that fans out at several levels multiplies their limits; this is the
    /// one bound on the product.
    requests: Semaphore,
    requests_at_once: usize,
}

/// What the guard says to do after a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardVerdict {
    /// Keep going — neither give-up bound has been crossed.
    Continue,
    /// Stop; the string explains which bound tripped (for the error shown
    /// to the user).
    GiveUp(String),
}

/// How far into its give-up budget a source is, for the line that says
/// a request is being retried: each count beside its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub sequential_failures: u64,
    pub max_sequential_failures: u64,
    pub time_without_progress: Duration,
    pub max_time_without_progress: Duration,
}

impl RetryGuard {
    /// First backoff after a retryable failure that carried no `Retry-After`.
    pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(2);
    /// Ceiling the exponential backoff doubles up to.
    pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);

    pub fn new(
        max_time_without_progress: Duration,
        max_sequential_failures: u64,
        initial_backoff: Duration,
        max_backoff: Duration,
        stop: datalib_etl::stop::StopFlag,
    ) -> Arc<Self> {
        Self::new_with_requests_at_once(
            max_time_without_progress,
            max_sequential_failures,
            initial_backoff,
            max_backoff,
            DownloadParams::default().max_requests_at_once(),
            stop,
        )
    }

    pub fn new_with_requests_at_once(
        max_time_without_progress: Duration,
        max_sequential_failures: u64,
        initial_backoff: Duration,
        max_backoff: Duration,
        requests_at_once: usize,
        stop: datalib_etl::stop::StopFlag,
    ) -> Arc<Self> {
        Arc::new(Self {
            max_time_without_progress,
            max_sequential_failures,
            initial_backoff,
            max_backoff,
            sequential_failures: AtomicU64::new(0),
            last_progress: Mutex::new(Instant::now()),
            stop,
            gave_up: OnceLock::new(),
            requests: Semaphore::new(requests_at_once.max(1)),
            requests_at_once: requests_at_once.max(1),
        })
    }

    pub fn from_params(p: &DownloadParams, stop: datalib_etl::stop::StopFlag) -> Arc<Self> {
        Self::new_with_requests_at_once(
            p.max_time_without_progress(),
            p.max_sequential_failures(),
            Self::DEFAULT_INITIAL_BACKOFF,
            Self::DEFAULT_MAX_BACKOFF,
            p.max_requests_at_once(),
            stop,
        )
    }

    pub fn stop(&self) -> &datalib_etl::stop::StopFlag {
        &self.stop
    }

    pub fn initial_backoff(&self) -> Duration {
        self.initial_backoff
    }

    pub fn max_backoff(&self) -> Duration {
        self.max_backoff
    }

    /// The first wait for a request that starts now: where the source's
    /// streak of failures has the backoff, so a request handed back as
    /// failed does not reset it for the next one, and an outage still
    /// takes the guard's full time to give up on.
    pub fn backoff_now(&self) -> Duration {
        match self.sequential_failures.load(Ordering::Relaxed).min(32) as u32 {
            0 => self.initial_backoff,
            streak => self
                .initial_backoff
                .saturating_mul(2u32.saturating_pow(streak))
                .min(self.max_backoff),
        }
    }

    /// The most requests the source may have out at once, for a download
    /// that sizes its own fan-out to fit.
    pub fn requests_at_once(&self) -> usize {
        self.requests_at_once
    }

    /// Waits until the source has a request slot free. The request holds
    /// it until the permit drops.
    pub async fn request_slot(&self) -> SemaphorePermit<'_> {
        self.requests
            .acquire()
            .await
            .expect("the request semaphore is never closed")
    }

    /// The source sends no more requests this run. The request that found out
    /// still fails as itself, for its caller to report; the next one stops
    /// the source ([`RetryGuard::gave_up`]).
    pub fn give_up(&self, why: impl Into<String>) {
        let _ = self.gave_up.set(why.into());
    }

    pub fn gave_up(&self) -> Option<&str> {
        self.gave_up.get().map(String::as_str)
    }

    pub fn on_progress(&self) {
        self.sequential_failures.store(0, Ordering::Relaxed);
        *self.last_progress.lock().unwrap() = Instant::now();
    }

    pub fn budget(&self) -> Budget {
        Budget {
            sequential_failures: self.sequential_failures.load(Ordering::Relaxed),
            max_sequential_failures: self.max_sequential_failures,
            time_without_progress: self.last_progress.lock().unwrap().elapsed(),
            max_time_without_progress: self.max_time_without_progress,
        }
    }

    pub fn on_failure(&self) -> GuardVerdict {
        let failures = self.sequential_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= self.max_sequential_failures {
            return GuardVerdict::GiveUp(format!(
                "{failures} sequential failed requests (limit {})",
                self.max_sequential_failures
            ));
        }
        let elapsed = self.last_progress.lock().unwrap().elapsed();
        if elapsed >= self.max_time_without_progress {
            return GuardVerdict::GiveUp(format!(
                "no progress for {}s (limit {}s)",
                elapsed.as_secs(),
                self.max_time_without_progress.as_secs()
            ));
        }
        GuardVerdict::Continue
    }
}

tokio::task_local! {
    static GUARD: Arc<RetryGuard>;
}

/// Install `guard` as the retry guard for the duration of `fut`: every
/// request through `datalib_etl_web::http` made within `fut` on the same
/// task counts against it. A request outside any `scope` gets a fresh
/// guard of its own ([`current_or_default`]).
pub async fn scope<F>(guard: Arc<RetryGuard>, fut: F) -> F::Output
where
    F: Future,
{
    GUARD.scope(guard, fut).await
}

/// The guard installed for the current source, or — outside any
/// [`scope`] — a fresh guard seeded from the built-in defaults that bounds
/// a single chokepoint call. Either way the caller gets something that
/// caps retries, so the chokepoint loop never spins forever.
pub fn current_or_default() -> Arc<RetryGuard> {
    GUARD.try_with(|g| g.clone()).unwrap_or_else(|_| {
        RetryGuard::from_params(
            &DownloadParams::default(),
            datalib_etl::stop::StopFlag::default(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: Duration = Duration::from_millis(1);

    #[test]
    fn gives_up_after_sequential_failures() {
        // limit 3 → first two failures Continue, third gives up.
        let g = RetryGuard::new(
            Duration::from_secs(3600),
            3,
            FAST,
            FAST,
            datalib_etl::stop::StopFlag::default(),
        );
        assert_eq!(g.on_failure(), GuardVerdict::Continue);
        assert_eq!(g.on_failure(), GuardVerdict::Continue);
        assert!(matches!(g.on_failure(), GuardVerdict::GiveUp(_)));
    }

    #[test]
    fn progress_resets_failure_streak() {
        let g = RetryGuard::new(
            Duration::from_secs(3600),
            3,
            FAST,
            FAST,
            datalib_etl::stop::StopFlag::default(),
        );
        g.on_failure();
        g.on_failure();
        g.on_progress(); // streak back to 0
        assert_eq!(g.on_failure(), GuardVerdict::Continue);
        assert_eq!(g.on_failure(), GuardVerdict::Continue);
        assert!(matches!(g.on_failure(), GuardVerdict::GiveUp(_)));
    }

    #[test]
    fn gives_up_after_time_without_progress() {
        // Tiny time budget, generous failure count: the no-progress clock
        // is what trips.
        let g = RetryGuard::new(
            Duration::from_millis(10),
            1_000_000,
            FAST,
            FAST,
            datalib_etl::stop::StopFlag::default(),
        );
        assert_eq!(g.on_failure(), GuardVerdict::Continue);
        std::thread::sleep(Duration::from_millis(20));
        assert!(matches!(g.on_failure(), GuardVerdict::GiveUp(_)));
    }

    /// A request handed back as failed must not reset the backoff for the
    /// next one, or an outage would use up the failure count in minutes
    /// instead of taking the guard's full time.
    #[test]
    fn the_next_request_backs_off_from_the_sources_streak() {
        let g = RetryGuard::new(
            Duration::from_secs(3600),
            100,
            Duration::from_secs(2),
            Duration::from_secs(60),
            datalib_etl::stop::StopFlag::default(),
        );
        assert_eq!(g.backoff_now(), Duration::from_secs(2));
        g.on_failure();
        g.on_failure();
        g.on_failure();
        assert_eq!(g.backoff_now(), Duration::from_secs(16));
        g.on_failure();
        g.on_failure();
        assert_eq!(g.backoff_now(), Duration::from_secs(60), "capped");
        g.on_progress();
        assert_eq!(g.backoff_now(), Duration::from_secs(2));
    }

    #[tokio::test]
    async fn current_or_default_outside_scope_is_a_fresh_default_guard() {
        // No panic, and it carries the built-in default limits.
        let g = current_or_default();
        assert_eq!(
            g.max_sequential_failures,
            DownloadParams::DEFAULT_MAX_SEQUENTIAL_FAILURES
        );
    }

    #[tokio::test]
    async fn current_or_default_inside_scope_returns_the_installed_guard() {
        // limit 1 → the first failure on the installed guard gives up, and
        // `current_or_default` hands back that same shared guard.
        let g = RetryGuard::new(
            Duration::from_secs(3600),
            1,
            FAST,
            FAST,
            datalib_etl::stop::StopFlag::default(),
        );
        let probe = g.clone();
        scope(g, async {
            let ambient = current_or_default();
            assert!(matches!(ambient.on_failure(), GuardVerdict::GiveUp(_)));
        })
        .await;
        // The shared state advanced through the task-local Arc.
        assert!(matches!(probe.on_failure(), GuardVerdict::GiveUp(_)));
    }
}
