//! The download processor and its run context: the one shape every
//! source's download step takes. The render side's counterpart is
//! `datalib_etl_render::processor`.

use std::collections::HashSet;

use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::Kept;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use async_trait::async_trait;

use crate::control::DownloadControl;
use crate::download_metrics::DownloadMetrics;
use crate::progress::Progress;

/// One config-driven, monitorable unit of work the step's ingest driver
/// (`datalib_step/lib/src/ingest.rs`) runs. Single method.
#[async_trait]
pub trait DataProcessor: Send + Sync {
    fn id(&self) -> &str;

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String>;

    /// May a consumer read this processor's output *while it is being
    /// written* — P2 in
    /// `datalib/backend/dag/README.md` § "What a sink owes its consumers".
    ///
    /// Default `false`, and it should stay that way until someone has
    /// looked. The question is not "is the store doltlite" — every raw
    /// store is — but **what the download does to it between
    /// checkpoints**. A download that empties a table before refilling it
    /// publishes, at every moment in between, a store that reads as a
    /// source which lost its data. Answering `true` there is how a
    /// consumer comes to delete rendered documents for rows that are
    /// about to come back.
    fn streams_output(&self) -> bool {
        false
    }
}

/// What a provider's `plan()` needs that is not part of its config: the
/// source's id. Everything else — the resolved paths, blob cap,
/// event-tape flag, download give-up bound — it reads from
/// `config.common` (a resolved [`datalib_source_common::SourceCommon`]).
/// `datalib-step`'s `dispatch::plan` builds it once per step.
#[derive(Debug, Clone)]
pub struct PlanContext {
    /// The source's group id, taken from the step's id (used for processor
    /// IDs and labels). Deliberately NOT part of any provider's config
    /// schema.
    pub name: String,
}

/// The context the step's ingest driver hands to every
/// [`DataProcessor::run`]. Carries only storage-agnostic concerns;
/// anything about *how* a source persists stays inside the source.
pub struct RunCtx<'a> {
    /// The source's group id.
    pub name: &'a str,
    /// Workspace root — the parent of the `render_markdown/` tree render
    /// processors write into.
    pub root: &'a Path,
    /// Run timestamp, threaded through for deterministic stamping.
    pub now: &'a str,
    /// Per-source progress hook.
    pub progress: &'a Progress,
    /// Cross-provider download knobs (the checkpoint cadence, the stop flag).
    pub control: &'a DownloadControl,
    /// Per-source "what changed" counters, which the ingest driver also
    /// installs as the ambient scope (`download_metrics::scope`).
    metrics: Arc<DownloadMetrics>,
    /// What a person let load or fetch ([`RunCtx::with_allows`]).
    allows: Arc<Vec<RemoteMediaAllowRow>>,
    /// What the server's retired proxy kept ([`RunCtx::with_kept`]).
    kept: Arc<Kept>,
}

impl<'a> RunCtx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: &'a str,
        root: &'a Path,
        now: &'a str,
        progress: &'a Progress,
        control: &'a DownloadControl,
        metrics: Arc<DownloadMetrics>,
    ) -> Self {
        Self {
            name,
            root,
            now,
            progress,
            control,
            metrics,
            allows: Arc::default(),
            kept: Arc::default(),
        }
    }

    /// [`Self::now`] as a timestamp: what every stamp this run writes says.
    pub fn run_now(&self) -> Result<datalib_time::IsoOffsetTimestamp> {
        datalib_time::parse_strict(self.now)
            .with_context(|| format!("read the run's now {:?}", self.now))
    }

    /// The rows `datalib-http` keeps of what a person let load or fetch
    /// (`datalib_core::asked_for`), which
    /// `app_schema::remote_media::covering` judges.
    pub fn with_allows(mut self, rows: Arc<Vec<RemoteMediaAllowRow>>) -> Self {
        self.allows = rows;
        self
    }

    pub fn allows(&self) -> Arc<Vec<RemoteMediaAllowRow>> {
        self.allows.clone()
    }

    /// What the server's retired proxy kept (`datalib_core::asked_for::kept`),
    /// which a download takes before asking a host again.
    pub fn with_kept(mut self, kept: Arc<Kept>) -> Self {
        self.kept = kept;
        self
    }

    pub fn kept(&self) -> Arc<Kept> {
        self.kept.clone()
    }

    /// The ids of the files a person asked this source to fetch despite
    /// its size limit, as its download names each file.
    pub fn files_asked_for(&self) -> Arc<HashSet<String>> {
        Arc::new(app_schema::remote_media::files_asked_for(
            &self.allows,
            self.name,
        ))
    }

    /// How often this run seals partial output.
    pub fn checkpoint_cadence(&self) -> crate::checkpointer::Cadence {
        self.control.checkpoint_cadence.unwrap_or_default()
    }

    /// Run a download against its doltlite store: `body` gets the
    /// [`Sealer`](crate::raw_store::Sealer) for its own batch boundaries
    /// and returns the run's summary. The store, and the blob CAS when the
    /// source keeps a blob CAS, are committed and closed on `Ok` and
    /// closed uncommitted on `Err`; see
    /// [`RawStoreSession::run`](crate::raw_store::RawStoreSession::run).
    pub async fn run_store<Fut>(
        &self,
        pool: sqlx::sqlite::SqlitePool,
        cas_pool: Option<sqlx::sqlite::SqlitePool>,
        body: impl FnOnce(crate::raw_store::Sealer) -> Fut,
    ) -> Result<String>
    where
        Fut: std::future::Future<Output = Result<String>>,
    {
        crate::raw_store::RawStoreSession::open(pool, cas_pool, self)
            .await?
            .run(body)
            .await
    }

    pub fn metrics(&self) -> Arc<DownloadMetrics> {
        self.metrics.clone()
    }
}
