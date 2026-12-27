//! [`AppRepo`] — the trait the server reads and writes the stores it
//! owns through: disk usage and remote media.

use std::sync::Arc;

use async_trait::async_trait;

use app_schema::disk_free::DiskFreeRow;
use app_schema::disk_usage::DiskUsageRow;
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::AllowScope;

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("backend does not support write operations")]
    ReadOnly,
    #[error("internal: {0}")]
    Internal(String),
    /// The store is not in the shape this build reads; it says what to run.
    #[error(transparent)]
    OtherShape(Box<datalib_store_meta::OtherShape>),
}

/// A statement or a column read that failed: a bug or a store in another
/// shape, never an answer.
impl From<sqlx::Error> for RepoError {
    fn from(e: sqlx::Error) -> Self {
        RepoError::Internal(e.to_string())
    }
}

impl RepoError {
    /// `e` as the refusal it carries, or as an internal error.
    pub fn from_anyhow(e: anyhow::Error) -> Self {
        match datalib_store_meta::other_shape(&e) {
            Some(refused) => RepoError::OtherShape(Box::new(refused.clone())),
            None => RepoError::Internal(format!("{e:#}")),
        }
    }

    /// `self` as an `anyhow::Error` in which `datalib_store_meta::other_shape`
    /// still finds the refusal it carries.
    pub fn into_anyhow(self) -> anyhow::Error {
        match self {
            RepoError::OtherShape(refused) => anyhow::Error::new(*refused),
            e => anyhow::Error::new(e),
        }
    }
}

/// Writes and reads of the application stores.
#[async_trait]
pub trait AppRepo: Send + Sync {
    /// Let the write in progress finish, then close the stores. A process
    /// that ends mid-write leaves a journal beside the file, and until
    /// something opens it to write, nothing can read it.
    async fn close(&self) {}

    // --- The disk-usage timeseries ------------------------------------

    /// Append disk-usage samples. The caller has already applied the
    /// compaction rules (drop an unchanged value; never two samples for
    /// one series within five seconds) — this only writes.
    async fn record_disk_usage(&self, _rows: &[DiskUsageRow]) -> Result<(), RepoError> {
        Err(RepoError::ReadOnly)
    }

    /// Drop the samples of both series measured before `before_utc`, a UTC
    /// stamp in the store's form, except each series' newest one at or
    /// before it; how many went.
    async fn delete_disk_stats_before(&self, _before_utc: &str) -> Result<u64, RepoError> {
        Err(RepoError::ReadOnly)
    }

    async fn recent_disk_usage(&self, _limit: usize) -> Result<Vec<DiskUsageRow>, RepoError> {
        Err(RepoError::ReadOnly)
    }

    /// One tree's samples from `since_utc` to `until_utc`, oldest first,
    /// led by the newest one before `since_utc`: the series is compacted,
    /// so that one is what the tree weighed when the range opened.
    async fn disk_usage_between(
        &self,
        _path: &str,
        _since_utc: &str,
        _until_utc: &str,
    ) -> Result<Vec<DiskUsageRow>, RepoError> {
        Err(RepoError::ReadOnly)
    }

    /// Append one free-space sample. The caller has compacted the series.
    async fn record_disk_free(&self, _row: &DiskFreeRow) -> Result<(), RepoError> {
        Err(RepoError::ReadOnly)
    }

    /// The newest `limit` free-space samples, newest first.
    async fn recent_disk_free(&self, _limit: usize) -> Result<Vec<DiskFreeRow>, RepoError> {
        Err(RepoError::ReadOnly)
    }

    // --- Remote media: the allow-list ----

    async fn list_remote_allows(&self) -> Result<Vec<RemoteMediaAllowRow>, RepoError> {
        Err(RepoError::ReadOnly)
    }

    /// Record a decision to load; the row already there for the same
    /// `(scope, key)` comes back rather than a second one.
    async fn allow_remote(
        &self,
        _scope: AllowScope,
        _key: &str,
    ) -> Result<RemoteMediaAllowRow, RepoError> {
        Err(RepoError::ReadOnly)
    }

    /// Whether a row was there to delete.
    async fn delete_remote_allow(&self, _allow_uuid: &str) -> Result<bool, RepoError> {
        Err(RepoError::ReadOnly)
    }
}

/// Convenience alias for the dyn-dispatched app-store handle used by
/// HTTP handlers via `axum::State`.
pub type DynAppRepo = Arc<dyn AppRepo>;
