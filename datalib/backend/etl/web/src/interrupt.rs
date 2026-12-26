//! Cutting a replayed download off at a chosen request, for the
//! interruption tests in `etl/test_support`.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use datalib_etl::stop::StopFlag;

/// How a run is cut off at its chosen request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// The process dies: the request never answers and nothing after it
    /// runs. Whatever SQL transactions had committed are in the store.
    Kill,
    /// The step is asked to stop: the request fails as interrupted, the
    /// flag is up, and the download ends by its own stop handling.
    Stop,
}

struct Cut {
    at: Option<u64>,
    how: How,
    stop: StopFlag,
    served: AtomicU64,
    killed: tokio::sync::Notify,
}

tokio::task_local! {
    /// The cut in force for the download [`run`] drives. Task-local, like
    /// the playback tape, so interruption tests share a binary with every
    /// other playback test. A request spawned onto another task is neither
    /// counted nor cut, but it has no tape either, so it fails rather than
    /// passing quietly.
    static CUT: Arc<Cut>;
}

/// What a replayed request should do in place of answering.
pub(crate) enum Strike {
    Interrupted,
}

/// Called where a replayed request is about to be served. Counts it, and
/// at the chosen request cuts the run off. A no-op outside [`run`].
pub(crate) async fn before_request() -> Option<Strike> {
    let cut = CUT.try_with(Arc::clone).ok()?;
    let n = cut.served.fetch_add(1, Ordering::SeqCst) + 1;
    if cut.at != Some(n) {
        return None;
    }
    match cut.how {
        How::Stop => {
            cut.stop.request();
            Some(Strike::Interrupted)
        }
        How::Kill => {
            cut.killed.notify_one();
            std::future::pending().await
        }
    }
}

/// One run of `download`, cut off at its `at`-th replayed request.
pub struct Ran<T> {
    /// `None` when the run was killed.
    pub finished: Option<T>,
    /// Replayed requests the run made, the one it was cut at included.
    pub requests: u64,
}

/// Run `download`, counting its replayed requests, and cut it off at the
/// `at`-th. `stop` must be the flag the download itself reads. A killed
/// download is dropped.
pub async fn run<T>(
    at: Option<u64>,
    how: How,
    stop: StopFlag,
    download: impl Future<Output = T>,
) -> Ran<T> {
    let cut = Arc::new(Cut {
        at,
        how,
        stop,
        served: AtomicU64::new(0),
        killed: tokio::sync::Notify::new(),
    });
    let finished = tokio::select! {
        biased;
        _ = cut.killed.notified() => None,
        out = CUT.scope(cut.clone(), download) => Some(out),
    };
    Ran {
        finished,
        requests: cut.served.load(Ordering::SeqCst),
    }
}
