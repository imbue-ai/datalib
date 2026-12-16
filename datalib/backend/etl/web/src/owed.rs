//! What a download owes, and the one loop that fetches it.
//!
//! Upstream *lists* records, each at a version: an update time, a
//! newest-reply stamp, a hash of its listing entry, a date a day is
//! final from, or no version at all for a record that only has to
//! exist. What we *hold* is recorded beside the record, as the version
//! its content satisfies (`held_version` in the table's `_bookkeeping`
//! sidecar, with the stamp of the fetch that landed it). What is *owed*
//! is the difference, asked of the store each time and never stored:
//! docs/dev/data_architecture_ingestion.md, "What is left to fetch".
//!
//! The listing can come from anywhere: a delta's answer, an
//! enumeration's pages, a calendar, the rows of another table, or the
//! diff between two commits of a store. [`drain`] fetches what is owed,
//! a batch per request and as many requests at once as the provider
//! allows, writes what came back a flush at a time in one transaction
//! each (or into the caller's [`Batch`], [`drain_into`]), and records
//! what did not come. A provider is what it lists,
//! how it fetches a batch, and how it stores one ([`Fetcher`]); how a
//! stop, a failure, a skip or a give-up is handled is here, once.

use std::collections::HashMap;

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::stream::{FuturesUnordered, StreamExt};
use sqlx::{Sqlite, SqlitePool, Transaction};

use datalib_etl::raw_store::{Batch, Sealer};
use datalib_etl::run_problems::RunProblems;
use datalib_etl::stop::StopFlag;
use datalib_sql::{sql_id, Sql};

/// A record upstream lists, at the version it lists it at. `None` is a
/// listing with no version: the record only has to have been fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    pub version: Option<String>,
}

impl Listed {
    pub fn new(key: impl Into<String>, version: Option<impl Into<String>>) -> Self {
        Self {
            key: key.into(),
            version: version.map(Into::into),
        }
    }
}

/// The DDL of a listing a provider keeps, `listed_<things>`: a row per
/// record upstream named, with the columns of a [`Listed`], then any a
/// fetch needs to find the record (DAV's collection and href). Every
/// kept listing is made here; `tests/fixtures/check_store_shapes.py`
/// refuses one that is not this shape.
#[macro_export]
macro_rules! listing_ddl {
    ($table:literal) => {
        concat!(
            "CREATE TABLE IF NOT EXISTS ",
            $table,
            " (id TEXT PRIMARY KEY, version TEXT NULL)"
        )
    };
    ($table:literal, $columns:literal) => {
        concat!(
            "CREATE TABLE IF NOT EXISTS ",
            $table,
            " (id TEXT PRIMARY KEY, version TEXT NULL, ",
            $columns,
            ")"
        )
    };
}

/// What `table`'s sidecar says of a record: whether a fetch of it ever
/// landed, and the version the content satisfies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub fetched: bool,
    pub version: Option<String>,
}

impl Held {
    /// Whether this satisfies a listing at `version`. A record a fetch
    /// never landed for is not held, whatever its sidecar row says: a
    /// failed attempt leaves one too.
    pub fn satisfies(&self, version: &Option<String>) -> bool {
        self.fetched && self.version == *version
    }
}

/// Of `listed`, the records `table` does not hold at that version.
/// Order is the listing's.
pub async fn owed(pool: &SqlitePool, table: &str, listed: Vec<Listed>) -> Result<Vec<Listed>> {
    let mut conn = pool.acquire().await.context("reach the store")?;
    owed_in(&mut conn, table, listed).await
}

/// [`owed`] on a connection, an open transaction's included.
pub async fn owed_in(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    listed: Vec<Listed>,
) -> Result<Vec<Listed>> {
    let held = held_versions_in(conn, table, listed.iter().map(|l| l.key.as_str())).await?;
    Ok(listed
        .into_iter()
        .filter(|l| !held.get(&l.key).is_some_and(|h| h.satisfies(&l.version)))
        .collect())
}

/// `key → held` for the keys of `table` that have a sidecar row.
pub async fn held_versions<'k>(
    pool: &SqlitePool,
    table: &str,
    keys: impl IntoIterator<Item = &'k str>,
) -> Result<HashMap<String, Held>> {
    let mut conn = pool.acquire().await.context("reach the store")?;
    held_versions_in(&mut conn, table, keys).await
}

/// [`held_versions`] on a connection, an open transaction's included.
pub async fn held_versions_in<'k>(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    keys: impl IntoIterator<Item = &'k str>,
) -> Result<HashMap<String, Held>> {
    let keys = serde_json::to_string(&keys.into_iter().collect::<Vec<_>>())?;
    // Audited: `table` is a provider's `&'static str`; the keys are bound.
    let rows = Sql::dynamic(
        sql_id!("etl.web.owed.list_held_versions_of_keys"),
        format!(
            "SELECT id, fetched_at_utc IS NOT NULL, held_version \
             FROM {table}_bookkeeping WHERE id IN (SELECT value FROM json_each(?))"
        ),
    )
    .query_as::<(String, bool, Option<String>)>()
    .bind(keys)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("read what {table} holds"))?;
    Ok(rows
        .into_iter()
        .map(|(id, fetched, version)| (id, Held { fetched, version }))
        .collect())
}

/// Record that `table`'s content for `key` now satisfies `version`: in
/// the transaction that wrote the content. Clears the record's error
/// and its fetch problem.
pub async fn hold(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    key: &str,
    version: Option<&str>,
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    datalib_etl::doltlite_raw::record_object_attempt(tx, table, key, None, now).await?;
    set_held_version(tx, table, key, version).await
}

/// [`hold`] for a record whose sidecar its writer has already stamped,
/// first-seen: only the version moves, so an unchanged record changes
/// nothing.
pub async fn set_held_version(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    key: &str,
    version: Option<&str>,
) -> Result<()> {
    // Audited: `table` is a provider's `&'static str`; values bound.
    let sql = Sql::dynamic(
        sql_id!("etl.web.owed.update_held_version"),
        format!("UPDATE {table}_bookkeeping SET held_version = ? WHERE id = ?"),
    );
    sql.query()
        .bind(version)
        .bind(key)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("hold {table}={key}"))?;
    Ok(())
}

/// Upstream no longer has `key`: delete its sidecar row and its fetch
/// problem, in the transaction that removes its content.
pub async fn delete_gone(tx: &mut Transaction<'_, Sqlite>, table: &str, key: &str) -> Result<()> {
    // Audited: `table` is a provider's `&'static str`; the key is bound.
    let sql = Sql::dynamic(
        sql_id!("etl.web.owed.delete_bookkeeping_of_key"),
        format!("DELETE FROM {table}_bookkeeping WHERE id = ?"),
    );
    sql.query()
        .bind(key)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("delete {table}={key}"))?;
    datalib_etl::download_problems::delete_record_problems(tx, table, &[key]).await?;
    Ok(())
}

/// What one fetch of one owed record came to.
#[derive(Debug)]
pub enum Outcome<T> {
    /// Fetched: `store` writes it, and the record is held at the
    /// version it was listed at.
    Got(T),
    /// Fetched, and some or all of it cannot be used: `store` writes
    /// what there is, the record is held at its version, and each loss
    /// is a warning on it. The outcome says what the mirror has: the
    /// record less a part (`nulled`: a body cut short, an image left
    /// out) or nothing of it (`dropped`: a file that will not decode).
    /// It is not asked for again until the listing moves.
    Unusable(T, datalib_problems::Outcome, Vec<datalib_problems::Problem>),
    /// Upstream no longer has it: `store` removes it, and nothing holds
    /// it any more.
    Gone,
    /// It did not come. The record stays owed, with one more attempt and
    /// this as its problem.
    Failed(String),
    /// Not asked for, by a rule of ours (over the size limit): the record
    /// stays owed, and the rule is a warning on it, not a failure.
    Skipped(datalib_problems::Reason, String),
}

/// One owed record and what its fetch came to.
#[derive(Debug)]
pub struct Fetched<T> {
    pub listed: Listed,
    pub outcome: Outcome<T>,
}

/// Why a whole batch did not come back.
#[derive(Debug)]
pub enum BatchError {
    /// This batch failed; every record in it stays owed with one more
    /// attempt, and the loop goes on.
    Batch(anyhow::Error),
    /// Nothing after this will fare better (a refused credential, the
    /// retry loop giving up): the loop ends, as a `phase:` row, and the
    /// run goes on with what it has.
    Terminal(anyhow::Error),
    /// The run can do nothing useful: what was answered is written, and
    /// `drain` returns this as its error.
    Abort(anyhow::Error),
}

/// How a provider fetches and stores one kind of record. Both methods
/// take `&self`, because fetches may run at once: a count the provider
/// keeps is an atomic or a mutex.
#[async_trait]
pub trait Fetcher<T: Send>: Sync {
    /// Ask upstream for `batch` and say what each record came to. A
    /// record left out of the answer is read as failed.
    async fn fetch(&self, batch: Vec<Listed>) -> std::result::Result<Vec<Fetched<T>>, BatchError>;

    /// Write a flush's content in `tx`, which then also records what is
    /// held, gone, failed and skipped, and commits. Bytes for a blob CAS
    /// go in here first, one `put_many` for the flush: the CAS is its own
    /// file and commits itself, so the bytes are there before the rows
    /// that name them, and a kill between leaves only unnamed bytes. A
    /// record too big to hold until its flush puts its bytes as `fetch`
    /// gets them instead, from a task of its own (`google_drive`'s
    /// `Captures::stash`).
    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<T>],
    ) -> Result<()>;

    /// Bytes a fetched record holds until its flush, for
    /// [`Loop::flush_bytes`]. Zero for a record too small to matter.
    fn weight(&self, _content: &T) -> usize {
        0
    }
}

/// What the loop is working for.
pub struct Loop<'a> {
    pub pool: &'a SqlitePool,
    /// The table whose sidecar holds the versions, and whose key the
    /// records are listed by.
    pub table: &'static str,
    /// Names the `phase:` row when the loop gives up.
    pub phase: &'a str,
    pub stop: &'a StopFlag,
    pub found: &'a RunProblems,
    pub sealer: Option<&'a Sealer>,
    /// Records per request.
    pub batch: usize,
    /// Fetches in flight at once.
    pub concurrency: usize,
    /// Records per write: a transaction each, or into the caller's
    /// batch ([`drain_into`]). A stop or a give-up writes what was
    /// answered so far whatever the count.
    pub flush: usize,
    /// Bytes of fetched content per transaction, by [`Fetcher::weight`],
    /// so a run of large records flushes before it fills memory; `0`
    /// for no bound.
    pub flush_bytes: usize,
    /// Requests in a row that came to nothing before the loop gives up
    /// on this run; `0` for never.
    pub failures_in_a_row: usize,
}

/// How a [`drain`] ended.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drained {
    pub got: usize,
    pub gone: usize,
    pub failed: usize,
    pub skipped: usize,
    /// Owed records the loop did not reach: it was stopped, gave up, or
    /// met a terminal error.
    pub left: usize,
    /// The terminal error the loop ended on, for a provider that has to
    /// decide what it means for the run.
    pub terminal: Option<String>,
}

/// Fetch `owed` through `f`. The loop ends early on a stop, after
/// `Loop::failures_in_a_row` fruitless requests, or on a terminal error;
/// the last two are a `phase:` row and a give-up. However it ends,
/// what was answered is written. An abort is returned after that.
pub async fn drain<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    owed: Vec<Listed>,
    f: &F,
) -> Result<Drained> {
    drain_to(l, &mut Sink::Own, owed, f).await
}

/// [`drain`], each flush written into `writes`, which commits when a
/// seal is due rather than once a flush. The loop's own pool and sealer
/// go unused, and `fetch` must not touch the store: the batch holds its
/// one connection.
pub async fn drain_into<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    writes: &mut Batch<'_>,
    owed: Vec<Listed>,
    f: &F,
) -> Result<Drained> {
    drain_to(l, &mut Sink::Batch(writes), owed, f).await
}

async fn drain_to<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    sink: &mut Sink<'_, '_>,
    owed: Vec<Listed>,
    f: &F,
) -> Result<Drained> {
    let mut done = Drained::default();
    let total = owed.len();
    let batch = l.batch.max(1);
    let flush = l.flush.max(1);
    let mut fruitless = 0usize;
    let mut pending: Vec<Fetched<T>> = Vec::new();
    let mut pending_bytes = 0usize;
    let mut batches = owed.into_iter().peekable();
    let mut in_flight = FuturesUnordered::new();
    let mut ended: Option<End> = None;

    while ended.is_none() && (batches.peek().is_some() || !in_flight.is_empty()) {
        while in_flight.len() < l.concurrency.max(1) && batches.peek().is_some() {
            if l.stop.requested() {
                break;
            }
            let this: Vec<Listed> = batches.by_ref().take(batch).collect();
            in_flight.push(async move { (this.clone(), f.fetch(this).await) });
        }
        if in_flight.is_empty() {
            ended = Some(End::Stopped);
            break;
        }
        let Some((asked, answer)) = in_flight.next().await else {
            break;
        };
        match read(l, asked, answer) {
            Ok(answered) => {
                if answered.iter().any(|a| a.outcome.is_fruit()) {
                    fruitless = 0;
                } else {
                    fruitless += 1;
                }
                pending_bytes += weigh(f, &answered);
                pending.extend(answered);
            }
            Err(end) => ended = Some(end),
        }
        if ended.is_none() && l.failures_in_a_row > 0 && fruitless >= l.failures_in_a_row {
            let said = pending
                .iter()
                .rev()
                .find_map(|p| match &p.outcome {
                    Outcome::Failed(said) => Some(said.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            ended = Some(End::GaveUp(said));
        }
        let heavy = l.flush_bytes > 0 && pending_bytes >= l.flush_bytes;
        if pending.len() >= flush || heavy || ended.is_some() {
            write(l, sink, f, &mut pending, &mut done).await?;
            pending_bytes = 0;
        }
    }
    // Requests still in flight at a stop or an end are dropped
    // unanswered; their records stay owed.
    drop(in_flight);
    write(l, sink, f, &mut pending, &mut done).await?;
    done.left = total - done.got - done.gone - done.failed - done.skipped;
    match ended {
        None | Some(End::Stopped) => {}
        Some(End::GaveUp(said)) => give_up(
            l,
            &done,
            &format!("{} failed in a row", l.failures_in_a_row),
            &said,
        ),
        Some(End::Terminal(said)) => {
            give_up(l, &done, "a failure nothing after it would escape", &said);
            done.terminal = Some(said);
        }
        Some(End::Abort(e)) => return Err(e),
    }
    Ok(done)
}

/// One answer to `asked`, written as [`drain`] writes a flush, for a
/// provider whose own loop picks what to ask for next from what came
/// back. Of `l`, only the store, the stop, the problems and the sealer
/// are read; how many to ask for and when to give up are the caller's.
pub async fn write_answer<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    f: &F,
    asked: Vec<Listed>,
    answer: std::result::Result<Vec<Fetched<T>>, BatchError>,
) -> Result<Drained> {
    write_answer_to(l, &mut Sink::Own, f, asked, answer).await
}

/// [`write_answer`] into `writes`, as [`drain_into`] writes a flush.
pub async fn write_answer_into<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    writes: &mut Batch<'_>,
    f: &F,
    asked: Vec<Listed>,
    answer: std::result::Result<Vec<Fetched<T>>, BatchError>,
) -> Result<Drained> {
    write_answer_to(l, &mut Sink::Batch(writes), f, asked, answer).await
}

async fn write_answer_to<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    sink: &mut Sink<'_, '_>,
    f: &F,
    asked: Vec<Listed>,
    answer: std::result::Result<Vec<Fetched<T>>, BatchError>,
) -> Result<Drained> {
    let total = asked.len();
    let mut done = Drained::default();
    match read(l, asked, answer) {
        Ok(mut answered) => write(l, sink, f, &mut answered, &mut done).await?,
        Err(End::Stopped | End::GaveUp(_)) => done.left = total,
        Err(End::Terminal(said)) => {
            done.left = total;
            give_up(l, &done, "a failure nothing after it would escape", &said);
            done.terminal = Some(said);
        }
        Err(End::Abort(e)) => return Err(e),
    }
    Ok(done)
}

/// What one answer comes to: a record each, the ones `fetch` said
/// nothing about and the whole of a failed batch as failed; or how the
/// loop ends.
fn read<T>(
    l: &Loop<'_>,
    asked: Vec<Listed>,
    answer: std::result::Result<Vec<Fetched<T>>, BatchError>,
) -> std::result::Result<Vec<Fetched<T>>, End> {
    match answer {
        Ok(answered) => Ok(with_the_unanswered(asked, answered)),
        Err(_) if l.stop.requested() => Err(End::Stopped),
        Err(BatchError::Batch(e)) => {
            let said = format!("{e:#}");
            Ok(asked
                .into_iter()
                .map(|listed| Fetched {
                    listed,
                    outcome: Outcome::Failed(said.clone()),
                })
                .collect())
        }
        Err(BatchError::Terminal(e)) => Err(End::Terminal(format!("{e:#}"))),
        Err(BatchError::Abort(e)) => Err(End::Abort(e)),
    }
}

enum End {
    Stopped,
    GaveUp(String),
    Terminal(String),
    Abort(anyhow::Error),
}

impl<T> Outcome<T> {
    fn is_fruit(&self) -> bool {
        matches!(
            self,
            Outcome::Got(_) | Outcome::Unusable(..) | Outcome::Gone
        )
    }
}

fn weigh<T: Send, F: Fetcher<T>>(f: &F, answered: &[Fetched<T>]) -> usize {
    answered
        .iter()
        .map(|a| match &a.outcome {
            Outcome::Got(content) | Outcome::Unusable(content, ..) => f.weight(content),
            _ => 0,
        })
        .sum()
}

/// Where a flush is written.
enum Sink<'w, 'b> {
    /// A transaction of its own, then the loop's sealer.
    Own,
    /// The caller's batch, which commits when a seal is due.
    Batch(&'w mut Batch<'b>),
}

/// Everything answered so far: the provider's content, then what each
/// record is held at or failed with, in one transaction.
async fn write<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    sink: &mut Sink<'_, '_>,
    f: &F,
    pending: &mut Vec<Fetched<T>>,
    done: &mut Drained,
) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let answered = std::mem::take(pending);
    let rows = answered.len() as u64;
    match sink {
        Sink::Own => {
            let mut tx = l.pool.begin().await.context("begin a flush")?;
            write_in(l, &mut tx, f, &answered, done).await?;
            tx.commit().await.context("commit a flush")?;
            if let Some(sealer) = l.sealer {
                sealer.wrote(rows).await;
            }
        }
        Sink::Batch(writes) => {
            write_in(l, writes.tx().await?, f, &answered, done).await?;
            writes.wrote_bytes(rows, weigh(f, &answered)).await?;
        }
    }
    Ok(())
}

async fn write_in<T: Send, F: Fetcher<T>>(
    l: &Loop<'_>,
    tx: &mut Transaction<'static, Sqlite>,
    f: &F,
    answered: &[Fetched<T>],
    done: &mut Drained,
) -> Result<()> {
    f.store(tx, answered).await?;
    let now = l.found.now();
    for a in answered {
        let key = a.listed.key.as_str();
        let version = a.listed.version.as_deref();
        match &a.outcome {
            Outcome::Got(_) => {
                hold(tx, l.table, key, version, now).await?;
                done.got += 1;
            }
            Outcome::Unusable(_, outcome, lost) => {
                hold(tx, l.table, key, version, now).await?;
                datalib_etl::doltlite_raw::record_object_unusable(
                    tx, l.table, key, *outcome, lost, now,
                )
                .await?;
                done.got += 1;
            }
            Outcome::Gone => {
                delete_gone(tx, l.table, key).await?;
                done.gone += 1;
            }
            Outcome::Failed(said) => {
                datalib_etl::doltlite_raw::record_object_error(tx, l.table, key, said, now).await?;
                done.failed += 1;
            }
            Outcome::Skipped(reason, said) => {
                datalib_etl::doltlite_raw::record_object_skipped(
                    tx, l.table, key, *reason, said, now,
                )
                .await?;
                done.skipped += 1;
            }
        }
    }
    Ok(())
}

fn give_up(l: &Loop<'_>, done: &Drained, why: &str, said: &str) {
    // The problem's sample shows eighty characters: the cause first.
    let detail = format!(
        "{said}; stopped after {why}: {} fetched, {} left for the next run",
        done.got, done.left
    );
    l.found.phase(l.phase, detail.clone());
    l.found.gave_up(format!("{}: {detail}", l.phase));
}

/// Every record of `asked` with its outcome, the ones `fetch` said
/// nothing about as failed.
fn with_the_unanswered<T>(asked: Vec<Listed>, answered: Vec<Fetched<T>>) -> Vec<Fetched<T>> {
    let mut out = answered;
    for listed in asked {
        if !out.iter().any(|f| f.listed.key == listed.key) {
            out.push(Fetched {
                listed,
                outcome: Outcome::Failed("the fetch said nothing about it".to_string()),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::run_problems::{noting_run_end, RunEnd};
    use datalib_problems::Reason;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use datalib_sql::test_sql;
    use datalib_time::IsoOffsetTimestamp;
    const T: &str = "things";

    async fn store_at(dir: &tempfile::TempDir) -> SqlitePool {
        let ddl = [
            "CREATE TABLE IF NOT EXISTS things (id TEXT PRIMARY KEY, body TEXT NULL)",
            &datalib_etl::doltlite_raw::bookkeeping_ddl_for(T),
        ];
        let ddl: Vec<&str> = ddl.iter().map(|s| &**s).collect();
        datalib_etl::doltlite_raw::open(&dir.path().join("o.doltlite_db"), &ddl)
            .await
            .unwrap()
    }

    fn listed(key: &str, version: Option<&str>) -> Listed {
        Listed::new(key, version)
    }

    async fn bodies(pool: &SqlitePool) -> Vec<(String, Option<String>)> {
        test_sql!("SELECT id, body FROM things ORDER BY id")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn problems(pool: &SqlitePool) -> Vec<(String, String)> {
        test_sql!("SELECT scope_key, severity FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(pool)
            .await
            .unwrap()
    }

    fn a_loop<'a>(
        pool: &'a SqlitePool,
        stop: &'a StopFlag,
        found: &'a RunProblems,
        batch: usize,
        budget: usize,
    ) -> Loop<'a> {
        Loop {
            pool,
            table: T,
            phase: "things",
            stop,
            found,
            sealer: None,
            batch,
            concurrency: 1,
            flush: batch,
            flush_bytes: 0,
            failures_in_a_row: budget,
        }
    }

    /// A fetcher scripted per key: what each record comes to, and how
    /// many requests it has made.
    struct Scripted {
        answers: Mutex<HashMap<String, Answer>>,
        requests: AtomicUsize,
        stop: Option<StopFlag>,
        batch_error: Option<fn() -> BatchError>,
    }

    #[derive(Clone)]
    enum Answer {
        Unusable(String, String),
        Gone,
        Failed(String),
        Skipped(String),
        Silent,
    }

    impl Scripted {
        fn all_got() -> Self {
            Self {
                answers: Mutex::new(HashMap::new()),
                requests: AtomicUsize::new(0),
                stop: None,
                batch_error: None,
            }
        }
        fn with(mut self, key: &str, answer: Answer) -> Self {
            self.answers
                .get_mut()
                .unwrap()
                .insert(key.to_string(), answer);
            self
        }
    }

    #[async_trait]
    impl Fetcher<String> for Scripted {
        async fn fetch(
            &self,
            batch: Vec<Listed>,
        ) -> std::result::Result<Vec<Fetched<String>>, BatchError> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            if let Some(stop) = &self.stop {
                stop.request();
            }
            if let Some(err) = self.batch_error {
                return Err(err());
            }
            let answers = self.answers.lock().unwrap();
            Ok(batch
                .into_iter()
                .filter_map(|listed| {
                    let outcome = match answers.get(&listed.key).cloned() {
                        None => Outcome::Got(format!("log of {}", listed.key)),
                        Some(Answer::Unusable(body, why)) => Outcome::Unusable(
                            body,
                            datalib_problems::Outcome::Nulled,
                            vec![datalib_problems::Problem::explained(
                                Reason::DeliberateLoss,
                                None,
                                &why,
                            )],
                        ),
                        Some(Answer::Gone) => Outcome::Gone,
                        Some(Answer::Failed(why)) => Outcome::Failed(why),
                        Some(Answer::Skipped(why)) => Outcome::Skipped(Reason::OverSizeLimit, why),
                        Some(Answer::Silent) => return None,
                    };
                    Some(Fetched { listed, outcome })
                })
                .collect())
        }

        async fn store(
            &self,
            tx: &mut Transaction<'static, Sqlite>,
            batch: &[Fetched<String>],
        ) -> Result<()> {
            for f in batch {
                match &f.outcome {
                    Outcome::Got(body) | Outcome::Unusable(body, ..) => {
                        test_sql!("INSERT INTO things (id, body) VALUES (?, ?) ON CONFLICT(id) DO UPDATE SET body = excluded.body").query()
                            .bind(&f.listed.key)
                            .bind(body)
                            .execute(&mut **tx)
                            .await?;
                    }
                    Outcome::Gone => {
                        test_sql!("DELETE FROM things WHERE id = ?")
                            .query()
                            .bind(&f.listed.key)
                            .execute(&mut **tx)
                            .await?;
                    }
                    Outcome::Failed(_) | Outcome::Skipped(..) => {}
                }
            }
            Ok(())
        }
    }

    /// The whole rule in one place: a record is owed until its content
    /// is held at the version it is listed at, and again once the
    /// listing moves on.
    #[tokio::test]
    async fn a_record_is_owed_until_held_at_its_listed_version() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 10, 0);
        let listing = || {
            vec![
                listed("picard", Some("v1")),
                listed("riker", Some("v1")),
                listed("data", None),
            ]
        };
        let first = owed(&pool, T, listing()).await.unwrap();
        assert_eq!(first.len(), 3);
        let drained = drain(&l, first, &Scripted::all_got()).await.unwrap();
        assert_eq!(drained.got, 3);
        assert!(owed(&pool, T, listing()).await.unwrap().is_empty());

        let later = vec![
            listed("picard", Some("v2")),
            listed("riker", Some("v1")),
            listed("data", None),
        ];
        assert_eq!(
            owed(&pool, T, later).await.unwrap(),
            [listed("picard", Some("v2"))]
        );
        pool.close().await;
    }

    /// A record with no version only has to have been fetched. A failed
    /// attempt leaves a sidecar row too, and that row must not read as
    /// held: the record is owed again until a fetch lands. (Slack's
    /// files found this.)
    #[tokio::test]
    async fn a_record_that_failed_is_owed_again_whatever_its_version() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 10, 0);
        let listing = || vec![listed("picture", None), listed("log", Some("v1"))];
        drain(
            &l,
            listing(),
            &Scripted::all_got()
                .with("picture", Answer::Failed("HTTP 500".into()))
                .with("log", Answer::Failed("HTTP 500".into())),
        )
        .await
        .unwrap();
        assert_eq!(owed(&pool, T, listing()).await.unwrap(), listing());

        drain(&l, listing(), &Scripted::all_got()).await.unwrap();
        assert!(owed(&pool, T, listing()).await.unwrap().is_empty());
        assert!(problems(&pool).await.is_empty());
        pool.close().await;
    }

    /// Each record of a batch has its own outcome, all landing in the
    /// flush's one transaction: fetched, fetched but unusable (held, with
    /// a warning), gone (content and sidecar go), failed (owed, with an
    /// error), skipped by a rule (owed, with a warning), and silently
    /// unanswered (a failure).
    #[tokio::test]
    async fn each_record_of_a_batch_has_its_own_outcome() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 10, 0);
        let listing: Vec<Listed> = ["picard", "riker", "worf", "data", "troi", "crusher"]
            .iter()
            .map(|k| listed(k, Some("v1")))
            .collect();
        let drained = drain(
            &l,
            listing.clone(),
            &Scripted::all_got()
                .with("riker", Answer::Failed("HTTP 500".into()))
                .with("worf", Answer::Gone)
                .with("data", Answer::Silent)
                .with(
                    "troi",
                    Answer::Unusable("half a log".into(), "cut short".into()),
                )
                .with("crusher", Answer::Skipped("over the size limit".into())),
        )
        .await
        .unwrap();
        assert_eq!(
            drained,
            Drained {
                got: 2,
                gone: 1,
                failed: 2,
                skipped: 1,
                left: 0,
                terminal: None
            }
        );
        assert_eq!(
            bodies(&pool).await,
            [
                ("crusher".to_string(), None),
                ("data".to_string(), None),
                ("picard".to_string(), Some("log of picard".to_string())),
                ("riker".to_string(), None),
                ("troi".to_string(), Some("half a log".to_string())),
            ],
            "a failed or skipped record keeps the id-only stub every fetch problem has"
        );
        assert_eq!(
            owed(&pool, T, listing.clone())
                .await
                .unwrap()
                .iter()
                .map(|l| l.key.as_str())
                .collect::<Vec<_>>(),
            ["riker", "worf", "data", "crusher"]
        );
        assert_eq!(
            problems(&pool).await,
            [
                ("things:crusher".to_string(), "warning".to_string()),
                ("things:data".to_string(), "error".to_string()),
                ("things:riker".to_string(), "error".to_string()),
                ("things:troi".to_string(), "warning".to_string()),
            ]
        );
        pool.close().await;
    }

    /// Fetching and writing have their own sizes: one request per record
    /// and many records per transaction. A stop lands between requests,
    /// and what was answered before it is written, not thrown away with
    /// the flush under way.
    #[tokio::test]
    async fn a_stop_keeps_what_was_answered_before_it() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let mut l = a_loop(&pool, &stop, &found, 1, 0);
        l.flush = 100;
        let listing: Vec<Listed> = ["a", "b", "c", "d"]
            .iter()
            .map(|k| listed(k, Some("v1")))
            .collect();
        let mut f = Scripted::all_got();
        f.stop = Some(stop.clone());
        let (drained, RunEnd { gave_up, .. }) =
            noting_run_end(drain(&l, listing.clone(), &f)).await;
        let drained = drained.unwrap();
        assert_eq!(gave_up, None, "a stop is not a give-up");
        assert_eq!(
            drained.got, 1,
            "the request that saw the stop still answered"
        );
        assert_eq!(drained.left, 3);
        assert_eq!(f.requests.load(Ordering::SeqCst), 1);
        assert_eq!(bodies(&pool).await.len(), 1);
        assert_eq!(owed(&pool, T, listing).await.unwrap().len(), 3);
        assert!(found.run_problems().is_empty());
        pool.close().await;
    }

    /// Fruitless requests in a row end the run's loop with one `phase:`
    /// row, leave the rest owed and say so to the step, which then ends
    /// `incomplete` rather than `succeeded` (#1157); a terminal error does the same at
    /// once and is handed back; an abort writes what came and returns
    /// the error.
    #[tokio::test]
    async fn the_loop_gives_up_as_a_phase_row_and_leaves_the_rest_owed() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let listing: Vec<Listed> = ["a", "b", "c", "d"]
            .iter()
            .map(|k| listed(k, Some("v1")))
            .collect();

        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 1, 2);
        let mut f = Scripted::all_got();
        f.batch_error = Some(|| BatchError::Batch(anyhow::anyhow!("HTTP 503")));
        let (drained, RunEnd { gave_up, .. }) =
            noting_run_end(drain(&l, listing.clone(), &f)).await;
        let drained = drained.unwrap();
        assert_eq!((drained.failed, drained.left), (2, 2));
        let gave_up = gave_up.expect("a give-up is said to the step, which ends incomplete");
        assert!(gave_up.contains("things: HTTP 503"), "{gave_up}");
        assert!(gave_up.contains("2 left"), "{gave_up}");
        let phases = found.run_problems();
        assert_eq!(phases.len(), 1);
        assert_eq!(phases[0].key().as_str(), "phase:things");
        assert!(phases[0].detail.contains("2 left"), "{}", phases[0].detail);
        assert_eq!(problems(&pool).await.len(), 2);

        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 1, 0);
        let mut f = Scripted::all_got();
        f.batch_error = Some(|| BatchError::Terminal(anyhow::anyhow!("HTTP 401")));
        let drained = drain(&l, listing.clone(), &f).await.unwrap();
        assert_eq!(drained.left, 4);
        assert!(drained.terminal.unwrap().contains("HTTP 401"));
        assert_eq!(found.run_problems().len(), 1);

        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 1, 0);
        let mut f = Scripted::all_got();
        f.batch_error = Some(|| BatchError::Abort(anyhow::anyhow!("the store is read-only")));
        let err = drain(&l, listing, &f).await.unwrap_err();
        assert!(format!("{err:#}").contains("read-only"));
        pool.close().await;
    }

    /// Several requests at once, written as they come; the result is the
    /// same as one at a time.
    #[tokio::test]
    async fn requests_may_run_at_once() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let mut l = a_loop(&pool, &stop, &found, 1, 0);
        l.concurrency = 4;
        l.flush = 3;
        let listing: Vec<Listed> = (0..10)
            .map(|i| listed(&format!("k{i:02}"), Some("v1")))
            .collect();
        let f = Scripted::all_got().with("k05", Answer::Failed("HTTP 500".into()));
        let drained = drain(&l, listing.clone(), &f).await.unwrap();
        assert_eq!((drained.got, drained.failed), (9, 1));
        assert_eq!(f.requests.load(Ordering::SeqCst), 10);
        assert_eq!(
            owed(&pool, T, listing).await.unwrap(),
            [listed("k05", Some("v1"))]
        );
        pool.close().await;
    }

    /// An answer written on its own is held, failed and left as `drain`
    /// would leave it: a failed batch owes every record again, and an
    /// answer that came after a stop writes nothing.
    #[tokio::test]
    async fn one_answer_is_written_as_drain_writes_it() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 1, 0);
        let f = Scripted::all_got().with("k2", Answer::Silent);
        let asked = vec![listed("k1", Some("v1")), listed("k2", Some("v1"))];
        let answer = f.fetch(asked.clone()).await;
        let done = write_answer(&l, &f, asked.clone(), answer).await.unwrap();
        assert_eq!((done.got, done.failed, done.left), (1, 1, 0));

        let refused = Err(BatchError::Batch(anyhow::anyhow!("HTTP 500")));
        let done = write_answer::<String, _>(&l, &f, vec![listed("k3", None)], refused)
            .await
            .unwrap();
        assert_eq!((done.got, done.failed), (0, 1));

        stop.request();
        let late = Err(BatchError::Batch(anyhow::anyhow!("interrupted")));
        let done = write_answer::<String, _>(&l, &f, vec![listed("k4", None)], late)
            .await
            .unwrap();
        assert_eq!((done.failed, done.left), (0, 1));

        let mut listing = asked;
        listing.extend([listed("k3", None), listed("k4", None)]);
        assert_eq!(
            owed(&pool, T, listing).await.unwrap(),
            [
                listed("k2", Some("v1")),
                listed("k3", None),
                listed("k4", None)
            ]
        );
        pool.close().await;
    }

    /// Into a batch, a drain's flushes are one transaction with
    /// whatever else the batch holds, committed by the batch and not
    /// once a flush: a batch dropped keeps none of them, and one
    /// finished keeps them all.
    #[tokio::test]
    async fn a_drain_into_a_batch_commits_nothing_of_its_own() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let l = a_loop(&pool, &stop, &found, 1, 0);
        let listing: Vec<Listed> = ["a", "b", "c"]
            .iter()
            .map(|k| listed(k, Some("v1")))
            .collect();

        let mut writes = Batch::new(&pool, None);
        let drained = drain_into(&l, &mut writes, listing.clone(), &Scripted::all_got())
            .await
            .unwrap();
        assert_eq!(drained.got, 3);
        drop(writes);
        assert!(
            bodies(&pool).await.is_empty(),
            "three flushes, all rolled back"
        );

        let mut writes = Batch::new(&pool, None);
        drain_into(&l, &mut writes, listing.clone(), &Scripted::all_got())
            .await
            .unwrap();
        let f = Scripted::all_got();
        let answer = f.fetch(vec![listed("d", None)]).await;
        write_answer_into(&l, &mut writes, &f, vec![listed("d", None)], answer)
            .await
            .unwrap();
        writes.finish().await.unwrap();
        assert_eq!(bodies(&pool).await.len(), 4);
        assert!(owed(&pool, T, listing).await.unwrap().is_empty());
        pool.close().await;
    }

    /// A fetcher that says each record weighs its key's length, and
    /// counts the flushes it was asked to store.
    struct Heavy {
        flushes: AtomicUsize,
        sizes: Mutex<Vec<usize>>,
    }

    #[async_trait]
    impl Fetcher<String> for Heavy {
        async fn fetch(
            &self,
            batch: Vec<Listed>,
        ) -> std::result::Result<Vec<Fetched<String>>, BatchError> {
            Ok(batch
                .into_iter()
                .map(|listed| Fetched {
                    outcome: Outcome::Got(listed.key.clone()),
                    listed,
                })
                .collect())
        }
        async fn store(
            &self,
            _tx: &mut Transaction<'static, Sqlite>,
            batch: &[Fetched<String>],
        ) -> Result<()> {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            self.sizes.lock().unwrap().push(batch.len());
            Ok(())
        }
        fn weight(&self, content: &String) -> usize {
            content.len()
        }
    }

    /// Large records flush by bytes before the record count is reached,
    /// so a run of big bodies never waits for `flush` of them.
    #[tokio::test]
    async fn heavy_records_flush_by_bytes() {
        let d = tempfile::tempdir().unwrap();
        let pool = store_at(&d).await;
        let stop = StopFlag::new();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        let mut l = a_loop(&pool, &stop, &found, 1, 0);
        l.flush = 100;
        l.flush_bytes = 10;
        // Each key is 4 bytes: a flush fills at the third record.
        let listing: Vec<Listed> = (0..7)
            .map(|i| listed(&format!("k{i:03}"), Some("v1")))
            .collect();
        let f = Heavy {
            flushes: AtomicUsize::new(0),
            sizes: Mutex::new(Vec::new()),
        };
        let drained = drain(&l, listing.clone(), &f).await.unwrap();
        assert_eq!(drained.got, 7);
        assert_eq!(*f.sizes.lock().unwrap(), [3, 3, 1]);
        assert_eq!(f.flushes.load(Ordering::SeqCst), 3);
        assert!(owed(&pool, T, listing).await.unwrap().is_empty());
        pool.close().await;
    }
}
