//! One run: owe what changed since the last, then build what is owed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::BlobCas;
use datalib_etl::doltlite_raw::{self, Reader as RawStore, StoreKind};
use datalib_etl_render::grid_index::WriteLock;
use datalib_etl_render::indexed_markdown::{IndexedMarkdownStore, ORGANIZE_PREFIX};
use datalib_etl_render::processor::Emitted;
use datalib_sql::sql;
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};

use crate::documents::{self, Kept};
use crate::reader::{Answers, LOST_BLOB};
use crate::store::{self, Watch};
use crate::table::Table;
use crate::{Organize, Source, Units};

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The most units built at once. A batch that reads more than `bytes`
    /// makes the next smaller, and one well under it makes it larger.
    pub units: usize,
    pub bytes: usize,
    /// Units between commits: what a run that is stopped does over.
    pub commit_every: usize,
    /// End, as a kill would, once this many are built.
    pub stop_after: Option<usize>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            units: 1_000,
            bytes: 64 << 20,
            commit_every: 50_000,
            stop_after: None,
        }
    }
}

/// What a run did, for a log line and for a test.
#[derive(Debug, Default, Clone)]
pub struct Report {
    /// Changed raw rows, both sides counted once.
    pub raw_changes: usize,
    /// Whether the store is now for a later raw commit than it was: not
    /// when nothing a function reads changed.
    pub moved: bool,
    pub built: Vec<(&'static str, usize)>,
    pub failed: usize,
    pub rows_written: usize,
    pub rows_deleted: usize,
    pub documents: usize,
    pub documents_removed: usize,
    pub statements: usize,
    pub bytes_read: usize,
    pub finished: bool,
    pub owing_ms: u128,
    pub building_ms: u128,
    pub writing_ms: u128,
}

impl Report {
    pub fn units(&self) -> usize {
        self.built.iter().map(|(_, n)| n).sum()
    }
}

/// What one batch did, for whoever runs the functions.
#[derive(Default)]
pub struct Batch {
    pub units: usize,
    pub documents: usize,
    pub nodes: usize,
    pub documents_removed: usize,
    /// What the units emitted, where no document store keeps it.
    pub emitted: Vec<Emitted>,
}

/// Follows a run, and decides when what it has done so far is committed.
#[async_trait]
pub trait Observer: Send {
    /// How many units are owed, as each function starts: those before it
    /// may have named some it now owes.
    fn owed(&mut self, _units: usize) {}
    /// Whether to commit now.
    fn batch(&mut self, batch: Batch) -> Result<bool>;
    /// Commit the store: its transaction has just ended.
    async fn seal(&mut self) -> Result<()>;
}

struct EveryUnits<'a> {
    kept: &'a Kept<'a>,
    every: usize,
    since: usize,
}

#[async_trait]
impl Observer for EveryUnits<'_> {
    fn batch(&mut self, batch: Batch) -> Result<bool> {
        self.since += batch.units;
        Ok(self.since >= self.every)
    }
    async fn seal(&mut self) -> Result<()> {
        self.since = 0;
        self.kept.commit("organize: part").await
    }
}

/// An organized store, open as its one writer.
pub struct Organized<'a> {
    kept: Kept<'a>,
}

impl<'a> Organized<'a> {
    /// One in a file of its own, which keeps no documents.
    pub async fn open(path: &Path, source: &Source) -> Result<Organized<'static>> {
        let pool = doltlite_raw::open_derived(path, &[], StoreKind::Organized).await?;
        Organized::alone(pool, source).await
    }

    /// One kept in `pool`, whose documents are handed to the observer.
    pub async fn alone(pool: SqlitePool, source: &Source) -> Result<Organized<'static>> {
        let kept = Kept::Alone {
            lock: Box::new(WriteLock::new(pool.clone())),
            pool,
            holders: Default::default(),
        };
        Organized::ready(kept, source).await
    }

    /// One nothing outlives, for what is only handed on.
    pub async fn in_memory(source: &Source) -> Result<Organized<'static>> {
        // The database is its one connection, so that must never be retired.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await?;
        Organized::alone(pool, source).await
    }

    /// One in the store its documents are in.
    pub async fn beside(store: &'a IndexedMarkdownStore, source: &Source) -> Result<Self> {
        Organized::ready(Kept::Beside(store), source).await
    }

    async fn ready(kept: Kept<'a>, source: &Source) -> Result<Self> {
        check(source)?;
        store::make_tables(kept.lock().acquire().await?.conn(), source).await?;
        Ok(Organized { kept })
    }

    pub async fn close(self) {
        if let Kept::Alone { pool, .. } = self.kept {
            pool.close().await;
        }
    }
}

/// The rules between functions that a type cannot hold.
fn check(source: &Source) -> Result<()> {
    let mut writers: HashMap<&str, usize> = HashMap::new();
    for (i, f) in source.functions.iter().enumerate() {
        if source.functions[..i].iter().any(|g| g.name() == f.name()) {
            bail!("two functions are named {}", f.name());
        }
        for t in f.helpers() {
            if !t.name.starts_with(ORGANIZE_PREFIX) {
                bail!("{} is not named {ORGANIZE_PREFIX}…", t.name);
            }
            if writers.insert(t.name, i).is_some() {
                bail!("two functions write {}", t.name);
            }
        }
    }
    for (i, f) in source.functions.iter().enumerate() {
        for u in f.units() {
            if let Units::Rows(t) | Units::Values(t, _) = u {
                if writers.get(t.name).is_some_and(|w| *w >= i) {
                    bail!(
                        "{} takes its units from {}, which is not finished before it",
                        f.name(),
                        t.name
                    );
                }
            }
            if let Units::Values(t, c) = u {
                if t.key != c && t.position(c).is_none() {
                    bail!("{} declares no column {c}", t.name);
                }
            }
        }
    }
    Ok(())
}

/// All that decides what a function gives besides the rows. Which rows
/// name its units is part of it: one that takes them from elsewhere owes
/// every unit, whatever its version says.
fn stamp(source: &Source, function: &dyn Organize) -> String {
    let units = function.units().into_iter().map(|u| match u {
        Units::Rows(t) => [t.name, t.key],
        Units::Values(t, column) => [t.name, column],
        Units::One(unit) => ["", unit],
    });
    serde_json::json!({
        "version": function.version(),
        "units": units.collect::<Vec<_>>(),
        "params": source.params,
    })
    .to_string()
}

/// What a run is to look at.
enum Owing<'a> {
    /// All that changed since the raw commit the store is for.
    SinceLast,
    /// Only what a row that changed since this raw commit names.
    ChangedSince(&'a str),
}

/// Bring `organized` to what every function gives at `raw`'s commit, and
/// commit it.
pub async fn run(
    source: &Source,
    raw: &RawStore,
    organized: &Organized<'_>,
    limits: Limits,
) -> Result<Report> {
    let mut commits = EveryUnits {
        kept: &organized.kept,
        every: limits.commit_every,
        since: 0,
    };
    let report = bring_up_to_date(source, raw, None, organized, limits, &mut commits).await?;
    if report.finished {
        organized.kept.commit("organize").await?;
    }
    Ok(report)
}

/// [`run`], but for its last commit, which is the caller's to make.
pub async fn bring_up_to_date(
    source: &Source,
    raw: &RawStore,
    blobs: Option<&BlobCas>,
    organized: &Organized<'_>,
    limits: Limits,
    observer: &mut dyn Observer,
) -> Result<Report> {
    let owing = Owing::SinceLast;
    in_batches(source, raw, blobs, organized, limits, observer, owing).await
}

/// Build in an empty store only the units a row of `raw` that is not as it
/// was at the commit `since` names, and those there is always one of.
pub async fn run_changed(
    source: &Source,
    raw: &RawStore,
    blobs: Option<&BlobCas>,
    organized: &Organized<'_>,
    since: &str,
    observer: &mut dyn Observer,
) -> Result<Report> {
    let (limits, owing) = (Limits::default(), Owing::ChangedSince(since));
    in_batches(source, raw, blobs, organized, limits, observer, owing).await
}

async fn in_batches(
    source: &Source,
    raw: &RawStore,
    blobs: Option<&BlobCas>,
    organized: &Organized<'_>,
    limits: Limits,
    observer: &mut dyn Observer,
    owing: Owing<'_>,
) -> Result<Report> {
    let kept = &organized.kept;
    // One transaction from each commit to the next: what a run that stops
    // had done since the last is undone whole, cursor and all.
    kept.lock().begin_transaction().await?;
    let done = batches(source, raw, blobs, kept, limits, observer, owing).await;
    match &done {
        Ok(report) if report.finished => kept.lock().commit_transaction().await?,
        _ => kept.lock().rollback_transaction().await?,
    }
    done
}

async fn batches(
    source: &Source,
    raw: &RawStore,
    blobs: Option<&BlobCas>,
    kept: &Kept<'_>,
    limits: Limits,
    observer: &mut dyn Observer,
    owing: Owing<'_>,
) -> Result<Report> {
    let mut report = Report::default();
    let started = Instant::now();
    match owing {
        Owing::SinceLast => owe(source, raw, blobs, kept, &mut report).await,
        Owing::ChangedSince(since) => owe_named(source, raw, kept, since, &mut report).await,
    }
    .context("work out what is owed")?;
    report.owing_ms = started.elapsed().as_millis();

    let lock = kept.lock();
    let mut answers = Answers {
        source_id: source.source_id.as_str().into(),
        raw: raw.pool(),
        blobs,
        organized: lock,
        written: store::written(source).iter().map(|t| t.name).collect(),
        raw_tables: source.raw.iter().map(|t| t.name).collect(),
        indexes: HashMap::new(),
        bytes: 0,
        statements: 0,
    };
    let mut earlier: Vec<&'static str> = Vec::new();
    for (position, f) in source.functions.iter().enumerate() {
        let may_read = Arc::new(earlier.clone());
        let owed: i64 = sql!(
            "etl.organize.count_owed",
            "SELECT count(*) FROM organize_owed"
        )
        .query_scalar()
        .fetch_one(&mut **lock.acquire().await?.conn())
        .await?;
        observer.owed(owed as usize);
        let mut at_once = f.at_once().min(limits.units);
        let mut count = 0;
        loop {
            let left = limits
                .stop_after
                .map(|n| n.saturating_sub(report.units() + count));
            if left == Some(0) {
                report.built.push((f.name(), count));
                return Ok(report);
            }
            let take = left.map_or(at_once, |left| at_once.min(left));
            let units: Vec<String> = sql!(
                "etl.organize.list_next_owed",
                "SELECT unit FROM organize_owed WHERE fn = ? ORDER BY unit LIMIT ?"
            )
            .query_scalar()
            .bind(f.name())
            .bind(take as i64)
            .fetch_all(&mut **lock.acquire().await?.conn())
            .await?;
            if units.is_empty() {
                break;
            }
            count += units.len();
            let mut batch = Batch {
                units: units.len(),
                ..Batch::default()
            };
            let before = answers.bytes;
            let building = Instant::now();
            let mut built = answers.build(f.as_ref(), &may_read, units).await?;
            report.building_ms += building.elapsed().as_millis();
            let read = answers.bytes - before;
            if read > limits.bytes {
                at_once = (at_once / 2).max(1);
            } else if read < limits.bytes / 4 {
                at_once = (at_once * 2).min(limits.units);
            }
            let writing = Instant::now();
            write(source, kept, position, &mut built, &mut batch, &mut report)
                .await
                .with_context(|| format!("write what {} built", f.name()))?;
            if observer.batch(batch)? {
                lock.commit_transaction().await?;
                let sealed = observer.seal().await;
                lock.begin_transaction().await?;
                sealed?;
            }
            report.writing_ms += writing.elapsed().as_millis();
        }
        report.built.push((f.name(), count));
        earlier.extend(f.helpers().iter().map(|t| t.name));
    }
    sweep(source, kept, &mut report).await?;
    report.statements = answers.statements;
    report.bytes_read = answers.bytes;
    report.finished = true;
    Ok(report)
}

async fn write(
    source: &Source,
    kept: &Kept<'_>,
    position: usize,
    built: &mut [crate::reader::Built],
    batch: &mut Batch,
    report: &mut Report,
) -> Result<()> {
    let lock = kept.lock();
    let settled = documents::settle(kept, source, position, built)?;
    let function = source.functions[position].as_ref();
    let mut guard = lock.acquire().await?;
    let conn = guard.conn();
    let wrote = store::write(conn, source, function, built).await?;
    for (position, unit) in settled.outranked {
        store::owe(conn, source.functions[position].name(), &[unit]).await?;
    }
    let lost = store::asked_about(conn, documents::NODE).await?;
    let problems = store::problems_in(conn, Some(&wrote.problems_in)).await?;
    drop(guard);

    if !lost.is_empty() {
        let held = kept.holders(&lost.iter().map(String::as_str).collect::<Vec<_>>())?;
        let free: Vec<String> = lost.into_iter().filter(|u| !held.contains_key(u)).collect();
        store::owe_askers(lock.acquire().await?.conn(), documents::NODE, &free).await?;
    }
    if let (Kept::Beside(store), false) = (kept, wrote.problems_in.is_empty()) {
        let scopes: Vec<&str> = wrote.problems_in.iter().map(String::as_str).collect();
        store.put_problems_in(&scopes, &problems)?;
    }
    report.rows_written += wrote.rows_written;
    report.rows_deleted += wrote.rows_deleted;
    report.failed += wrote.failed;
    report.documents += settled.documents;
    report.documents_removed += settled.removed;
    batch.documents = settled.documents;
    batch.nodes = settled.nodes;
    batch.documents_removed = settled.removed;
    batch.emitted = settled.emitted;
    Ok(())
}

/// Once all is built, take away what no function of this source emits: a
/// function it no longer has, or the store's last writer before this one.
async fn sweep(source: &Source, kept: &Kept<'_>, report: &mut Report) -> Result<()> {
    let marked = sql!(
        "etl.organize.clear_retired_functions",
        "DELETE FROM organize_functions WHERE position = ?"
    )
    .query()
    .bind(store::RETIRED)
    .execute(&mut **kept.lock().acquire().await?.conn())
    .await?;
    if marked.rows_affected() == 0 {
        return Ok(());
    }
    let gone: Vec<String> = kept
        .everything()?
        .into_iter()
        .filter(|(_, key)| documents::of_key(source, key).is_none())
        .map(|(document, _)| document)
        .collect();
    kept.remove(&gone)?;
    report.documents_removed += gone.len();
    let Kept::Beside(store) = kept else {
        return Ok(());
    };
    store.keep_inputs_of_only(&[])?;
    let found = store::problems_in(store.write_lock().acquire().await?.conn(), None).await?;
    let scopes: BTreeSet<String> = found.into_iter().map(|p| p.scope_key).collect();
    store.drop_problems_in_no(&scopes)
}

/// Move the cursor to `raw`'s commit and owe, in the same transaction,
/// every unit that move could change. Where it could change none the
/// cursor stays, so that a sync that fetched nothing writes nothing.
async fn owe(
    source: &Source,
    raw: &RawStore,
    blobs: Option<&BlobCas>,
    kept: &Kept<'_>,
    report: &mut Report,
) -> Result<()> {
    let to = raw.pin().commit().to_string();
    let mut guard = kept.lock().acquire().await?;
    let conn = &mut **guard.conn();

    let known: HashMap<String, String> = sql!(
        "etl.organize.list_functions",
        "SELECT name, stamp FROM organize_functions WHERE position != ?"
    )
    .query_as::<(String, String)>()
    .bind(store::RETIRED)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    for name in known.keys() {
        if !source.functions.iter().any(|f| f.name() == name) {
            store::forget(conn, source, name).await?;
            report.moved = true;
        }
    }

    let cursor: Option<(String, String)> = sql!(
        "etl.organize.read_cursor",
        "SELECT raw_commit, raw_tree FROM organize_raw_cursor"
    )
    .query_as()
    .fetch_optional(&mut *conn)
    .await?;
    let from = match &cursor {
        Some((commit, tree)) => {
            doltlite_raw::resolve_commit(raw.pool(), commit, Some(tree)).await?
        }
        None => None,
    };
    if from.is_none() {
        store::retire(conn, "").await?;
    }
    let reshaped = reshaped(conn, raw, &source.raw).await?;
    let mut again: Vec<(usize, String)> = Vec::new();
    for (position, f) in source.functions.iter().enumerate() {
        let stamp = stamp(source, f.as_ref());
        if from.is_none()
            || known.get(f.name()) != Some(&stamp)
            || reads_any(conn, f.as_ref(), &reshaped).await?
        {
            again.push((position, stamp));
        }
    }
    if !again.is_empty() {
        report.moved = true;
        drop(guard);
        let mut emitting: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for (_, key) in kept.everything()? {
            if let Some((position, unit)) = documents::of_key(source, &key) {
                emitting.entry(position).or_default().push(unit.to_string());
            }
        }
        guard = kept.lock().acquire().await?;
        for (position, stamp) in again {
            let conn = &mut **guard.conn();
            let f = source.functions[position].as_ref();
            let units = emitting.remove(&position).unwrap_or_default();
            store::owe_everything(raw.pool(), conn, source, f, &units).await?;
            sql!(
                "etl.organize.upsert_function",
                "INSERT OR REPLACE INTO organize_functions (name, position, stamp) \
                 VALUES (?, ?, ?)"
            )
            .query()
            .bind(f.name())
            .bind(position as i64)
            .bind(stamp)
            .execute(conn)
            .await?;
        }
    }
    let conn = &mut **guard.conn();
    if let Some(from) = from.filter(|from| *from != to) {
        let mut watch = Watch::new(conn, source, source.raw.clone()).await?;
        for table in &source.raw {
            if !reshaped.contains(&table.name) {
                report.raw_changes +=
                    store::diff(raw.pool(), conn, &mut watch, table, &from, &to).await?;
            }
        }
    }
    report.moved |= owe_found_blobs(conn, blobs).await?;
    if report.raw_changes == 0 && !report.moved {
        return Ok(());
    }
    report.moved = true;
    sql!(
        "etl.organize.write_cursor",
        "INSERT OR REPLACE INTO organize_raw_cursor (id, raw_commit, raw_tree) VALUES (1, ?, ?)"
    )
    .query()
    .bind(&to)
    .bind(doltlite_raw::tree_of(raw.pool(), &to).await?)
    .execute(conn)
    .await?;
    Ok(())
}

/// Owe every unit that asked for bytes the blob store had lost and holds
/// now, and say whether there was one.
async fn owe_found_blobs(
    conn: &mut sqlx::SqliteConnection,
    blobs: Option<&BlobCas>,
) -> Result<bool> {
    let Some(blobs) = blobs else { return Ok(false) };
    let lost = store::asked_about(conn, LOST_BLOB).await?;
    let lost: Vec<&str> = lost.iter().map(String::as_str).collect();
    let found: Vec<String> = blobs.describe_many(&lost).await?.into_keys().collect();
    store::owe_askers(conn, LOST_BLOB, &found).await?;
    Ok(!found.is_empty())
}

/// Owe the units named by a row that differs between the commit `since`
/// and `raw`'s.
async fn owe_named(
    source: &Source,
    raw: &RawStore,
    kept: &Kept<'_>,
    since: &str,
    report: &mut Report,
) -> Result<()> {
    let to = raw.pin().commit().to_string();
    let mut guard = kept.lock().acquire().await?;
    let conn = &mut **guard.conn();
    for f in &source.functions {
        for units in f.units() {
            if let Units::One(unit) = units {
                store::owe(conn, f.name(), &[unit.to_string()]).await?;
            }
        }
    }
    let mut watch = Watch::new(conn, source, source.raw.clone()).await?;
    for table in &source.raw {
        report.raw_changes += store::diff(raw.pool(), conn, &mut watch, table, since, &to).await?;
    }
    Ok(())
}

/// The raw tables whose shape is not the one they had at the last run,
/// which is written over it: a row diff across such a change is not to be
/// relied on.
async fn reshaped(
    conn: &mut sqlx::SqliteConnection,
    raw: &RawStore,
    raw_tables: &[&'static Table],
) -> Result<Vec<&'static str>> {
    let mut out = Vec::new();
    for table in raw_tables {
        let now: String = sql!(
            "etl.organize.read_table_shape",
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?"
        )
        .query_scalar()
        .bind(table.name)
        .fetch_optional(raw.pool())
        .await?
        .with_context(|| format!("the raw store has no table {}", table.name))?;
        let moved = sql!(
            "etl.organize.write_table_shape",
            "INSERT INTO organize_raw_shapes (tbl, shape) VALUES (?1, ?2) \
             ON CONFLICT (tbl) DO UPDATE SET shape = ?2 WHERE shape != ?2"
        )
        .query()
        .bind(table.name)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        if moved.rows_affected() > 0 {
            out.push(table.name);
        }
    }
    Ok(out)
}

async fn reads_any(
    conn: &mut sqlx::SqliteConnection,
    function: &dyn Organize,
    tables: &[&'static str],
) -> Result<bool> {
    let named = function.units().iter().any(|u| match u {
        Units::Rows(t) | Units::Values(t, _) => tables.contains(&t.name),
        Units::One(_) => false,
    });
    if named || tables.is_empty() {
        return Ok(named);
    }
    Ok(sql!(
        "etl.organize.check_function_read_any",
        "SELECT EXISTS (SELECT 1 FROM organize_reads \
          WHERE fn = ? AND tbl IN (SELECT value FROM json_each(?)))"
    )
    .query_scalar()
    .bind(function.name())
    .bind(serde_json::to_string(tables)?)
    .fetch_one(conn)
    .await?)
}
