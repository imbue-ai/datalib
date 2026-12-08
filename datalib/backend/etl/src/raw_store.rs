//! Shared helpers for doltlite-backed data sources, through which every
//! such source follows one rule for who opens, seals and closes its stores
//! under the [`crate::processor`] model.

use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::sqlite::SqlitePool;

use crate::processor::RunCtx;
use crate::store_handle::RawStoreHandle;
use datalib_sql::sql;

static SEALED_A_CHECKPOINT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Called each time a checkpoint commit lands. Only the HTTP playback
/// hold that waits for a seal reads it (`DATALIB_HTTP_PLAYBACK_HOLD_SEALED`).
pub fn record_seal() {
    SEALED_A_CHECKPOINT.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn has_sealed_a_checkpoint() -> bool {
    SEALED_A_CHECKPOINT.load(std::sync::atomic::Ordering::SeqCst)
}

/// A doltlite raw-store session owned by a single download processor. Seals
/// on the [`Checkpointer`](crate::checkpointer::Checkpointer)'s cadence and
/// commits at [`finish`](RawStoreSession::finish) — both source-side. A stop
/// (Ctrl-C) makes the next consistent point a seal and `finish` commits
/// there; nothing commits from the signal handler, and what a killed run
/// wrote after its last commit the next `open` discards.
pub struct RawStoreSession {
    state: Arc<SealState>,
}

/// What sealing needs, shared between the session and every [`Sealer`] it
/// hands out. One [`Checkpointer`](crate::checkpointer::Checkpointer) behind
/// one lock: a source that writes from several tasks still gets one cadence,
/// not one per task.
#[derive(datalib_etl_macros::RawStoreHandle)]
struct SealState {
    pool: SqlitePool,
    source_id: String,
    /// Sibling blob CAS, when this source has one. Held only so `finish`
    /// closes it: it is plain SQLite, and each `put_many` commits itself
    /// before the edge rows naming its blobs are written.
    cas_pool: Option<SqlitePool>,
    /// The edge tables whose keys each seal fills in `cas_pool`'s `refs`.
    edges: Vec<crate::blob_cas::Edge>,
    /// The store's head when the session opened: the run's last seal fills
    /// the keys of everything since, whoever committed it. A download that
    /// commits its store itself never calls a seal.
    opened_at: Option<String>,
    checkpointer: std::sync::Mutex<crate::checkpointer::Checkpointer>,
    /// Where a seal's commit is reported. `Progress` is the channel that
    /// already crosses from `etl` out to whatever is driving the step, so
    /// a checkpoint is reported on it rather than on a second one.
    progress: crate::progress::Progress,
    stop: crate::stop::StopFlag,
    /// The running download's problems, written ahead of each seal so a
    /// checkpoint carries them.
    problems: std::sync::Mutex<Option<crate::run_problems::RunProblems>>,
    /// Keys the download no longer needs, deleted from `cas_pool` by the
    /// next seal, once a reader can no longer see a row naming them.
    unneeded: std::sync::Mutex<Vec<crate::blob_cas::Unneeded>>,
}

/// A cheap, cloneable handle a fetch loop holds so it can seal at its own
/// batch boundary.
///
/// Separate from the session because the session is owned by the processor
/// and consumed by `finish`, while the loop that knows where the store is
/// consistent runs in between.
#[derive(Clone)]
pub struct Sealer {
    state: Arc<SealState>,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealer")
            .field("source", &self.state.source_id)
            .finish_non_exhaustive()
    }
}

impl Sealer {
    /// Tell the session work landed, and seal if it is time.
    ///
    /// **Call this only where the store is consistent.** It never fires on
    /// its own, because only the caller knows that: a commit landing
    /// mid-prune or mid-reconcile publishes a store missing data it will
    /// have again a moment later, and every consumer downstream would act
    /// on it.
    pub async fn wrote(&self, rows: u64) {
        self.state.wrote(rows).await
    }

    /// Whether the step has been asked to stop; the same flag as
    /// `DownloadControl::stop`, for a loop that holds only the sealer.
    pub fn stopping(&self) -> bool {
        self.state.stop.requested()
    }

    /// Whether the next [`wrote`](Self::wrote) would seal, for a writer
    /// that must commit its own SQL transaction first ([`Batch`]).
    pub fn due(&self) -> bool {
        self.stopping() || self.state.checkpointer.lock().unwrap().due()
    }

    /// Delete `keys` from the blob store, with the bytes no other key
    /// holds, at the next seal. Hand over only keys whose edge rows are
    /// already gone in a committed transaction, and whose bytes the store
    /// can make again: nothing else deletes from the blob store.
    pub fn forget_once_sealed(&self, keys: Vec<crate::blob_cas::Unneeded>) {
        self.state.unneeded.lock().unwrap().extend(keys);
    }

    pub(crate) fn carry(&self, problems: Option<crate::run_problems::RunProblems>) {
        *self.state.problems.lock().unwrap() = problems;
    }
}

/// A download's writes between two seals, as one SQL transaction.
///
/// Every SQL `COMMIT` writes a new copy of each page of the tree it
/// touched, and the pages it replaced stay in the file until `dolt_gc()`,
/// which nothing runs on a raw store. A transaction per page of a
/// randomly keyed walk therefore grew a store to several times what it
/// keeps (docs/dev/doltlite.md § "What a write costs"). The rows between
/// two seals are no safer for having been committed in SQL: a writer's
/// open discards whatever no seal reached. So this holds one transaction
/// until a seal is due, commits it, and lets the [`Sealer`] seal.
///
/// **The store's pool has one connection, and the open transaction holds
/// it.** Every read the download makes while a `Batch` is open goes
/// through [`tx`](Self::tx); one made through the pool waits for good.
/// [`finish`](Self::finish) commits what is left, and must be awaited
/// before the pool is used again; dropping a `Batch` rolls it back.
///
/// An open transaction holds its writes in memory, at about twice their
/// size, and the seals grow further apart the longer a run goes. A
/// download that can write more between two seals than it should hold
/// sets a [`byte_limit`](Self::byte_limit) and says what each write
/// weighs ([`wrote_bytes`](Self::wrote_bytes)): past it, the transaction
/// commits without a seal.
pub struct Batch<'a> {
    pool: &'a SqlitePool,
    sealer: Option<&'a Sealer>,
    open: Option<sqlx::Transaction<'static, sqlx::Sqlite>>,
    unsealed: u64,
    /// Bytes written into the open transaction, as its writers weighed
    /// them.
    holding: usize,
    /// `0` for no limit.
    byte_limit: usize,
}

impl<'a> Batch<'a> {
    /// Without a sealer, everything is one transaction, committed by
    /// `finish`.
    pub fn new(pool: &'a SqlitePool, sealer: Option<&'a Sealer>) -> Self {
        Self {
            pool,
            sealer,
            open: None,
            unsealed: 0,
            holding: 0,
            byte_limit: 0,
        }
    }

    /// Commit, sealing only if a seal is due, once the writes in the
    /// open transaction weigh `bytes`.
    pub fn byte_limit(mut self, bytes: usize) -> Self {
        self.byte_limit = bytes;
        self
    }

    /// The open transaction, begun if there is none.
    pub async fn tx(&mut self) -> Result<&mut sqlx::Transaction<'static, sqlx::Sqlite>> {
        if self.open.is_none() {
            self.open = Some(self.pool.begin().await.context("begin a batch")?);
        }
        Ok(self.open.as_mut().expect("just begun"))
    }

    /// `rows` landed in the open transaction: if a seal is due, commit it
    /// and seal.
    pub async fn wrote(&mut self, rows: u64) -> Result<()> {
        self.wrote_bytes(rows, 0).await
    }

    /// [`wrote`](Self::wrote) for rows weighing `bytes`: past the
    /// [`byte_limit`](Self::byte_limit), the transaction commits even when
    /// no seal is due.
    pub async fn wrote_bytes(&mut self, rows: u64, bytes: usize) -> Result<()> {
        self.unsealed += rows;
        self.holding += bytes;
        match self.sealer {
            Some(sealer) if sealer.due() => self.hand_over(sealer).await,
            _ if self.byte_limit > 0 && self.holding >= self.byte_limit => self.commit().await,
            _ => Ok(()),
        }
    }

    /// Commit what is open. The sealer hears of the rows, and seals if it
    /// is time; otherwise the run's last commit takes them.
    pub async fn finish(mut self) -> Result<()> {
        match self.sealer {
            Some(sealer) => self.hand_over(sealer).await,
            None => self.commit().await,
        }
    }

    /// [`finish`](Self::finish) when the run's work came out well. When it
    /// did not, what is open is rolled back: the failure may have struck
    /// between two writes that belong together. Either way the store's
    /// one connection is free after.
    pub async fn finish_or_roll_back(self, result: Result<()>) -> Result<()> {
        match result {
            Ok(()) => self.finish().await,
            Err(e) => {
                drop(self);
                Err(e)
            }
        }
    }

    async fn hand_over(&mut self, sealer: &Sealer) -> Result<()> {
        self.commit().await?;
        sealer.wrote(std::mem::take(&mut self.unsealed)).await;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        if let Some(tx) = self.open.take() {
            tx.commit().await.context("commit a batch")?;
        }
        self.holding = 0;
        Ok(())
    }
}

impl RawStoreSession {
    /// `cas_pool` is the source's sibling blob CAS, when it keeps one,
    /// which the session closes with the entities, and whose keys each seal
    /// fills from the store's edge tables.
    pub(crate) async fn open(
        pool: SqlitePool,
        cas_pool: Option<SqlitePool>,
        ctx: &RunCtx<'_>,
    ) -> Result<Self> {
        let found = async {
            match &cas_pool {
                Some(_) => Ok((
                    crate::blob_cas::edges_of(&pool).await?,
                    crate::doltlite_raw::head_commit(&pool).await?,
                )),
                None => anyhow::Ok((Vec::new(), None)),
            }
        }
        .await;
        let (edges, opened_at) = match found {
            Ok(found) => found,
            Err(e) => {
                pool.close().await;
                if let Some(cas) = &cas_pool {
                    cas.close().await;
                }
                return Err(e);
            }
        };
        Ok(Self {
            state: Arc::new(SealState {
                pool,
                source_id: ctx.name.to_string(),
                cas_pool,
                edges,
                opened_at,
                checkpointer: std::sync::Mutex::new(crate::checkpointer::Checkpointer::new(
                    ctx.checkpoint_cadence(),
                )),
                progress: ctx.progress.clone(),
                stop: ctx.control.stop.clone(),
                problems: std::sync::Mutex::new(None),
                unneeded: std::sync::Mutex::new(Vec::new()),
            }),
        })
    }

    fn sealer(&self) -> Sealer {
        Sealer {
            state: self.state.clone(),
        }
    }

    /// Run a download's `body` against this session's store and end the
    /// session whichever way the body returns, so no path leaves a pool
    /// open. `Ok(summary)` is the run's last seal. `Err` commits nothing:
    /// the error may have struck between two writes that only make sense
    /// together (a row stamped current before its attachments, a file
    /// stamped read before its lookups), and a store sealed there would
    /// read as complete and never be finished. What the run wrote since
    /// its last seal, a point the download itself called consistent, the
    /// next writer's `open` discards. A download that can still keep what
    /// it fetched records a problem and returns `Ok`
    /// (docs/dev/data_architecture_ingestion.md §"Error handling").
    pub async fn run<Fut>(self, body: impl FnOnce(Sealer) -> Fut) -> Result<String>
    where
        Fut: std::future::Future<Output = Result<String>>,
    {
        if let Err(e) = crate::doltlite_raw::adopt_sourceless_problems(
            &self.state.pool,
            datalib_problems::step_source(),
        )
        .await
        {
            self.state.close_all().await;
            return Err(e.context("name the source on the store's older problems"));
        }
        let result = body(self.sealer()).await;
        // Counted before the stores close, and on the error path too: a
        // failed run's sealed checkpoints hold rows the Manage screen
        // should count.
        self.state.publish_problem_counts().await;
        match result {
            Ok(summary) => self.finish(summary).await,
            Err(e) => {
                self.state.close_all().await;
                Err(e)
            }
        }
    }

    /// The run's last seal, then `close()` every
    /// store so render can re-open them. The summary comes back with
    /// `commit=<hash>` appended when the entity store moved.
    ///
    /// A commit that fails fails the step: the rows are on disk, but the
    /// next writer's `open` discards whatever was never committed, so a
    /// run that logged its commit failure and returned `Ok` would have
    /// done its work for nothing and said it succeeded. The step is
    /// idempotent; the retry refetches.
    async fn finish(self, summary: String) -> Result<String> {
        let committed = self.state.commit_final(summary).await;
        self.state.close_all().await;
        committed
    }
}

impl SealState {
    async fn commit_final(&self, summary: String) -> Result<String> {
        let msg = format!("download {}: {summary}", self.source_id);
        let hash = crate::doltlite_raw::commit_run(&self.pool, &msg)
            .await
            .with_context(|| format!("commit {}'s entity store", self.source_id))?;
        let head = crate::doltlite_raw::head_commit(&self.pool).await?;
        if let Some(to) = head.filter(|h| Some(h) != self.opened_at.as_ref()) {
            self.sync_refs(self.opened_at.as_deref(), &to).await?;
        }
        self.forget_unneeded().await?;
        Ok(match hash {
            Some(h) => format!("{summary} commit={h}"),
            None => summary,
        })
    }

    fn wrote(&self, rows: u64) -> impl std::future::Future<Output = ()> + '_ {
        // A stop makes every consistent point a seal: the caller is telling
        // us its store is consistent right now, and there may not be a next
        // time. The cadence trades latency, never correctness.
        let due = {
            let mut c = self.checkpointer.lock().unwrap();
            c.wrote(rows);
            c.should_seal()
        } || self.stop.requested();
        async move {
            if !due {
                return;
            }
            // **The run does not fail because a checkpoint did not.** The
            // rows are already on disk and `finish` will commit them; a
            // checkpoint only decides how early a consumer may see them.
            // Loud, though -- a checkpoint that never lands means streaming
            // silently stops happening, which is the shape of failure
            // AGENTS.md's "prefer failing loudly" section is about.
            if let Err(e) = self.seal().await {
                tracing::warn!(
                    source = %self.source_id,
                    error = %format!("{e:#}"),
                    "checkpoint commit failed; the rows stay pending until the run's final commit",
                );
            }
        }
    }

    async fn seal(&self) -> Result<()> {
        // Counted as done whatever happens below, so a store that cannot
        // commit is retried on the next cadence rather than on every row.
        let rows = {
            let mut c = self.checkpointer.lock().unwrap();
            let pending = c.pending();
            c.sealed();
            pending
        };
        let carried = self.problems.lock().unwrap().clone();
        if let Some(problems) = carried {
            problems
                .write_or_say(&self.pool, crate::run_problems::Ran::PartWay)
                .await;
        }
        let msg = format!("checkpoint {}: entities", self.source_id);
        let before = crate::doltlite_raw::content_commit(&self.pool).await?;
        let from = crate::doltlite_raw::head_commit(&self.pool).await?;
        let sealed = crate::doltlite_raw::commit_run(&self.pool, &msg).await?;
        // `None` means there was nothing dirty after all.
        let Some(to) = sealed else {
            return Ok(());
        };
        self.sync_refs(from.as_deref(), &to).await?;
        self.forget_unneeded().await?;
        self.publish_problem_counts().await;
        record_seal();
        // A seal of the sync's own bookkeeping moves no version, so no
        // consumer is woken for it.
        let version = crate::doltlite_raw::content_commit(&self.pool).await?;
        if let Some(version) = version.filter(|v| Some(v) != before.as_ref()) {
            self.progress.checkpoint_rows(&version, rows);
        }
        Ok(())
    }

    /// The keys of the edges a commit from `from` to `to` changed, so a
    /// document naming one finds its bytes as soon as a reader sees the
    /// edge. A store's first commit has nothing to diff from. A seal whose
    /// keys did not land is healed by the next `--prepare`, which reads
    /// every edge.
    async fn sync_refs(&self, from: Option<&str>, to: &str) -> Result<()> {
        let Some(cas) = &self.cas_pool else {
            return Ok(());
        };
        let since = match from {
            Some(from) => crate::blob_cas::Since::Between { from, to },
            None => crate::blob_cas::Since::Everything,
        };
        crate::blob_cas::sync_refs(&self.pool, cas, &self.edges, since)
            .await
            .with_context(|| format!("fill {}'s keys", self.source_id))?;
        Ok(())
    }

    /// What the download handed [`Sealer::forget_once_sealed`] before this
    /// seal, out of the blob store.
    async fn forget_unneeded(&self) -> Result<()> {
        let unneeded = std::mem::take(&mut *self.unneeded.lock().unwrap());
        let Some(cas) = self.cas_pool.as_ref().filter(|_| !unneeded.is_empty()) else {
            return Ok(());
        };
        let gone = crate::blob_cas::forget(cas, &unneeded)
            .await
            .with_context(|| format!("delete {}'s unneeded blobs", self.source_id))?;
        tracing::debug!(source = %self.source_id, keys = unneeded.len(), blobs = gone, "forgot unneeded blobs");
        Ok(())
    }

    /// The store's errors and warnings as the step's `problems` metric,
    /// zero included, so the Manage row counts what a checkpoint holds
    /// while the download is still running. Never a reason to fail.
    async fn publish_problem_counts(&self) {
        use datalib_problems::{metric_label, Severity, METRIC};
        let counted: Result<Vec<(String, i64)>, _> = sql!(
            "etl.raw_store.count_problems_by_severity",
            "SELECT severity, COUNT(*) FROM problems GROUP BY severity"
        )
        .query_as()
        .fetch_all(&self.pool)
        .await;
        match counted {
            Ok(rows) => {
                for severity in [Severity::Error, Severity::Warning] {
                    let n = rows
                        .iter()
                        .find(|(word, _)| word == severity.as_str())
                        .map_or(0, |(_, n)| *n);
                    self.progress.metric(METRIC, &[metric_label(severity)], n);
                }
            }
            Err(e) => tracing::warn!(
                source = %self.source_id,
                error = %e,
                "could not count the store's problems; the Manage row keeps its last count"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::test_sql;
    async fn store(path: &std::path::Path) -> SqlitePool {
        crate::doltlite_raw::open(
            path,
            &["CREATE TABLE IF NOT EXISTS rows_t (id TEXT PRIMARY KEY)"],
        )
        .await
        .unwrap()
    }

    async fn commits(pool: &SqlitePool) -> i64 {
        test_sql!("SELECT count(*) FROM dolt_log()")
            .query_scalar()
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn state(pool: SqlitePool, cas: Option<SqlitePool>, p: crate::progress::Progress) -> SealState {
        state_with_cadence(
            pool,
            cas,
            p,
            crate::checkpointer::Cadence {
                at_most_every: std::time::Duration::ZERO,
            },
        )
    }

    fn state_with_cadence(
        pool: SqlitePool,
        cas: Option<SqlitePool>,
        p: crate::progress::Progress,
        cadence: crate::checkpointer::Cadence,
    ) -> SealState {
        SealState {
            pool,
            source_id: "t".into(),
            cas_pool: cas,
            edges: Vec::new(),
            opened_at: None,
            checkpointer: std::sync::Mutex::new(crate::checkpointer::Checkpointer::new(cadence)),
            progress: p,
            stop: crate::stop::StopFlag::default(),
            problems: std::sync::Mutex::new(None),
            unneeded: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Ctrl-C wants one last seal, and the only place a seal is safe is
    /// where the provider says its store is consistent — its `wrote`. So a
    /// stop makes that call seal whatever the cadence says; it is the
    /// last chance, and the caller just vouched for the state.
    #[tokio::test]
    async fn a_stop_seals_at_the_next_consistent_point_whatever_the_cadence() {
        let dir = tempfile::tempdir().unwrap();
        let entities = store(&dir.path().join("entities.doltlite_db")).await;
        assert!(
            crate::doltlite_raw::has_dolt_extensions(&entities).await,
            "this build links doltlite"
        );
        let state = state_with_cadence(
            entities.clone(),
            None,
            crate::progress::Progress::noop(),
            crate::checkpointer::Cadence {
                at_most_every: std::time::Duration::from_secs(3600),
            },
        );
        let before = commits(&entities).await;
        test_sql!("INSERT INTO rows_t VALUES ('a')")
            .query()
            .execute(&entities)
            .await
            .unwrap();
        state.wrote(1).await;
        assert_eq!(
            commits(&entities).await,
            before,
            "an hour's cadence has not come round"
        );

        state.stop.request();
        state.wrote(1).await;
        assert_eq!(
            commits(&entities).await,
            before + 1,
            "the consistent point after a stop is the last seal"
        );
    }

    /// A batch holds its rows in one SQL transaction until a seal is due,
    /// so the rows between two seals are written to the file once rather
    /// than once per write. It commits for the seal, and `finish` commits
    /// what is left without sealing out of turn.
    #[tokio::test]
    async fn a_batch_commits_when_a_seal_is_due_and_at_its_finish() {
        let dir = tempfile::tempdir().unwrap();
        let entities = store(&dir.path().join("entities.doltlite_db")).await;
        assert!(
            crate::doltlite_raw::has_dolt_extensions(&entities).await,
            "this build links doltlite"
        );
        let rows = |pool: &SqlitePool| {
            let pool = pool.clone();
            async move {
                test_sql!("SELECT count(*) FROM rows_t")
                    .query_scalar::<i64>()
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let hour = crate::checkpointer::Cadence {
            at_most_every: std::time::Duration::from_secs(3600),
        };
        let sealer = Sealer {
            state: Arc::new(state_with_cadence(
                entities.clone(),
                None,
                crate::progress::Progress::noop(),
                hour,
            )),
        };
        let before = commits(&entities).await;
        let mut writes = Batch::new(&entities, Some(&sealer));
        for id in ["a", "b"] {
            test_sql!("INSERT INTO rows_t VALUES (?)")
                .query()
                .bind(id)
                .execute(&mut **writes.tx().await.unwrap())
                .await
                .unwrap();
            writes.wrote(1).await.unwrap();
        }
        writes.finish().await.unwrap();
        assert_eq!(rows(&entities).await, 2, "finish commits the batch");
        assert_eq!(
            commits(&entities).await,
            before,
            "and an hour's cadence has not come round"
        );

        let every_write = Sealer {
            state: Arc::new(state(
                entities.clone(),
                None,
                crate::progress::Progress::noop(),
            )),
        };
        let mut writes = Batch::new(&entities, Some(&every_write));
        test_sql!("INSERT INTO rows_t VALUES ('c')")
            .query()
            .execute(&mut **writes.tx().await.unwrap())
            .await
            .unwrap();
        writes.wrote(1).await.unwrap();
        assert_eq!(
            commits(&entities).await,
            before + 1,
            "a due seal commits the batch and seals it"
        );
        writes.finish().await.unwrap();
    }

    /// The seals of a long run come hours apart, and an open transaction
    /// holds what it wrote in memory, so a batch with a byte limit
    /// commits once its writes weigh that much, and seals no sooner.
    #[tokio::test]
    async fn a_batch_past_its_byte_limit_commits_without_sealing() {
        let dir = tempfile::tempdir().unwrap();
        let entities = store(&dir.path().join("entities.doltlite_db")).await;
        assert!(
            crate::doltlite_raw::has_dolt_extensions(&entities).await,
            "this build links doltlite"
        );
        let sealer = Sealer {
            state: Arc::new(state_with_cadence(
                entities.clone(),
                None,
                crate::progress::Progress::noop(),
                crate::checkpointer::Cadence {
                    at_most_every: std::time::Duration::from_secs(3600),
                },
            )),
        };
        let before = commits(&entities).await;
        let mut writes = Batch::new(&entities, Some(&sealer)).byte_limit(10);
        let mut committed = Vec::new();
        for id in ["a", "b", "c"] {
            test_sql!("INSERT INTO rows_t VALUES (?)")
                .query()
                .bind(id)
                .execute(&mut **writes.tx().await.unwrap())
                .await
                .unwrap();
            writes.wrote_bytes(1, 6).await.unwrap();
            committed.push(writes.open.is_none());
        }
        assert_eq!(
            committed,
            [false, true, false],
            "the second write takes the batch past 10 bytes"
        );
        writes.finish().await.unwrap();
        assert_eq!(
            commits(&entities).await,
            before,
            "an hour's cadence has not come round, whatever the batch weighed"
        );
    }

    /// The version reported has to be the commit the seal just made —
    /// that string is what a consumer pins to.
    #[tokio::test]
    async fn a_seal_reports_the_commit_it_made() {
        let dir = tempfile::tempdir().unwrap();
        let entities = store(&dir.path().join("entities.doltlite_db")).await;
        assert!(
            crate::doltlite_raw::has_dolt_extensions(&entities).await,
            "this build links doltlite"
        );
        test_sql!("INSERT INTO rows_t VALUES ('e')")
            .query()
            .execute(&entities)
            .await
            .unwrap();

        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        struct S(Arc<std::sync::Mutex<Vec<String>>>);
        impl crate::progress::ProgressSink for S {
            fn checkpoint(&self, v: &str) {
                self.0.lock().unwrap().push(v.to_string());
            }
        }
        let progress = crate::progress::Progress::new(Arc::new(S(seen.clone())));

        state(entities.clone(), None, progress)
            .seal()
            .await
            .unwrap();

        let announced = seen.lock().unwrap().clone();
        let head = crate::pin::head(&entities).await.unwrap().unwrap();
        assert_eq!(
            announced,
            vec![head.commit().to_string()],
            "the announced version must be the new HEAD"
        );
    }

    /// A document names a key before its bytes land; the seal that
    /// publishes the edge holding them is what makes the key answer.
    #[tokio::test]
    async fn a_seal_fills_the_keys_of_what_it_publishes() {
        let dir = tempfile::tempdir().unwrap();
        let entities = crate::doltlite_raw::open(
            &dir.path().join("entities.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS file_edges \
               (id TEXT PRIMARY KEY, owner TEXT NOT NULL, file_id TEXT NOT NULL, blake3 TEXT NULL, \
               CHECK (blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX IF NOT EXISTS file_edges_by_file_id ON file_edges(file_id, blake3)",
            ],
        )
        .await
        .unwrap();
        let cas_path = dir.path().join(datalib_blob_store::BLOBS_DB);
        let cas = crate::blob_cas::BlobCas::open(&cas_path).await.unwrap();
        let tea = cas.put(b"tea", Some("text/plain")).await.unwrap();
        test_sql!("INSERT INTO file_edges VALUES ('m1#F1', 'm1', 'F1', ?)")
            .query()
            .bind(&tea)
            .execute(&entities)
            .await
            .unwrap();
        let read = || datalib_blob_store::read_ref(&cas_path, "file_edges", "F1", None);
        assert_eq!(read().await.unwrap(), None, "not before the seal");

        let mut sealing = state(
            entities.clone(),
            Some(cas.pool().clone()),
            crate::progress::Progress::noop(),
        );
        sealing.edges = crate::blob_cas::edges_of(&entities).await.unwrap();
        sealing.seal().await.unwrap();
        assert_eq!(
            read().await.unwrap().map(|s| s.bytes),
            Some(b"tea".to_vec())
        );
    }

    /// A download that commits its store itself, and never seals (Signal),
    /// still has its keys filled: the run's last commit fills everything
    /// since the session opened, whoever committed it.
    #[tokio::test]
    async fn the_last_commit_fills_the_keys_of_what_the_download_committed_itself() {
        let dir = tempfile::tempdir().unwrap();
        let entities = crate::doltlite_raw::open(
            &dir.path().join("entities.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS file_edges \
               (id TEXT PRIMARY KEY, owner TEXT NOT NULL, file_id TEXT NOT NULL, blake3 TEXT NULL, \
               CHECK (blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX IF NOT EXISTS file_edges_by_file_id ON file_edges(file_id, blake3)",
            ],
        )
        .await
        .unwrap();
        let cas_path = dir.path().join(datalib_blob_store::BLOBS_DB);
        let cas = crate::blob_cas::BlobCas::open(&cas_path).await.unwrap();
        let mut session = state(
            entities.clone(),
            Some(cas.pool().clone()),
            crate::progress::Progress::noop(),
        );
        session.edges = crate::blob_cas::edges_of(&entities).await.unwrap();
        session.opened_at = crate::doltlite_raw::head_commit(&entities).await.unwrap();

        let tea = cas.put(b"tea", Some("text/plain")).await.unwrap();
        test_sql!("INSERT INTO file_edges VALUES ('m1#F1', 'm1', 'F1', ?)")
            .query()
            .bind(&tea)
            .execute(&entities)
            .await
            .unwrap();
        crate::doltlite_raw::commit_run(&entities, "the download's own commit")
            .await
            .unwrap();
        session.commit_final("done".into()).await.unwrap();

        let held = datalib_blob_store::read_ref(&cas_path, "file_edges", "F1", None)
            .await
            .unwrap();
        assert_eq!(held.map(|s| s.bytes), Some(b"tea".to_vec()));
    }

    /// A consumer reading a checkpoint has to see what the download could
    /// not do for the rows that checkpoint publishes, not learn of it when
    /// the run ends.
    #[tokio::test]
    async fn a_seal_carries_the_problems_found_so_far() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entities.doltlite_db");
        let entities = store(&path).await;
        assert!(
            crate::doltlite_raw::has_dolt_extensions(&entities).await,
            "this build links doltlite"
        );
        let counts = Arc::new(std::sync::Mutex::new(Vec::<(String, i64)>::new()));
        struct Counts(Arc<std::sync::Mutex<Vec<(String, i64)>>>);
        impl crate::progress::ProgressSink for Counts {
            fn metric(&self, name: &str, labels: &[(&str, &str)], value: i64) {
                self.0
                    .lock()
                    .unwrap()
                    .push((format!("{name}{{{}={}}}", labels[0].0, labels[0].1), value));
            }
        }
        let sealer = Sealer {
            state: Arc::new(state(
                entities.clone(),
                None,
                crate::progress::Progress::new(Arc::new(Counts(counts.clone()))),
            )),
        };
        let at_the_seal = crate::run_problems::collecting_sealed(
            &entities,
            &crate::stop::StopFlag::new(),
            Some(&sealer),
            &datalib_time::IsoOffsetTimestamp::now_local(),
            |problems| async {
                let problems = problems;
                problems.listing("workouts", "HTTP 500");
                sealer.wrote(1).await;
                let head = crate::pin::head(&entities).await?.unwrap();
                let reader = crate::doltlite_raw::open_reader(&path, Some(head.commit()))
                    .await?
                    .unwrap();
                let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems")
                    .query_scalar()
                    .fetch_all(reader.pool())
                    .await?;
                reader.pool().close().await;
                Ok(keys)
            },
        )
        .await
        .unwrap();
        assert_eq!(at_the_seal, ["listing:workouts"]);
        assert_eq!(
            *counts.lock().unwrap(),
            [
                ("problems{severity=error}".to_string(), 1),
                ("problems{severity=warning}".to_string(), 0)
            ],
            "the count the Manage row draws moves with the seal"
        );
    }

    /// Five test helpers once committed after a failed fetch, and so
    /// showed work as kept that the processor throws away. An error
    /// commits nothing since the last seal, and still closes the store.
    #[tokio::test]
    async fn a_failed_run_commits_nothing_and_closes_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entities.doltlite_db");
        let entities = store(&path).await;
        let progress = crate::progress::Progress::noop();
        let control = crate::control::DownloadControl::default();
        let ctx = RunCtx::new(
            "t",
            dir.path(),
            "2369-04-14T00:00:00+00:00",
            &progress,
            &control,
            crate::download_metrics::DownloadMetrics::new(),
        );
        let failed = ctx
            .run_store(entities.clone(), None, |_| async {
                test_sql!("INSERT INTO rows_t VALUES ('picard')")
                    .query()
                    .execute(&entities)
                    .await?;
                anyhow::bail!("HTTP 401")
            })
            .await;
        assert!(failed.is_err(), "the step fails either way");
        // What the next writer finds once its open has discarded
        // whatever was never committed.
        let reopened = store(&path).await;
        let kept: i64 = test_sql!("SELECT count(*) FROM rows_t")
            .query_scalar()
            .fetch_one(&reopened)
            .await
            .unwrap();
        reopened.close().await;
        assert_eq!(kept, 0, "nothing the failed run wrote is kept");
        assert!(entities.is_closed());
    }

    /// `finish` has to release every store the session was handed, not just
    /// the entities one. The CAS stayed open because `finish` named the
    /// entity pool directly.
    #[tokio::test]
    async fn finish_closes_every_store_it_was_given() {
        let dir = tempfile::tempdir().unwrap();
        let entities = store(&dir.path().join("entities.doltlite_db")).await;
        let cas = crate::blob_cas::BlobCas::open(&dir.path().join("blobs.sqlite"))
            .await
            .unwrap()
            .pool()
            .clone();

        state(
            entities.clone(),
            Some(cas.clone()),
            crate::progress::Progress::noop(),
        )
        .close_all()
        .await;

        assert!(entities.is_closed(), "the entity pool must be closed");
        assert!(
            cas.is_closed(),
            "the blob store must be closed too — a pool nothing closes is a \
             connection the next opener contends with"
        );
    }

    /// A store that cannot commit must not be retried on every single row.
    #[tokio::test]
    async fn a_failed_seal_waits_for_the_next_cadence_rather_than_every_row() {
        let dir = tempfile::tempdir().unwrap();
        let entities = store(&dir.path().join("entities.doltlite_db")).await;
        assert!(
            crate::doltlite_raw::has_dolt_extensions(&entities).await,
            "this build links doltlite"
        );
        let st = state(entities.clone(), None, crate::progress::Progress::noop());
        // A seal that finds nothing dirty still counts as done.
        st.seal().await.unwrap();
        assert!(
            !st.checkpointer.lock().unwrap().should_seal(),
            "seal() must mark the checkpointer sealed even when it commits nothing"
        );
    }
}
