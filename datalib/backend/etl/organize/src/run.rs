//! One run: owe what changed since the last, then build what is owed.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::BlobCas;
use datalib_etl::doltlite_raw::Reader as RawStore;
use datalib_etl_render::indexed_markdown::{IndexedMarkdownStore, ORGANIZE_PREFIX};
use datalib_etl_render::node_parts::Checked;
use datalib_sql::sql;

use crate::cursor::{self, Cursor, Shapes};
use crate::emitted::{self, NODE};
use crate::reader::{Answers, Taken, SUM};
use crate::store::{self, Watch};
use crate::table::Lacks;
use crate::{Function, Source, Table, Units};

/// The most units in the first batch of a function.
const UNITS_AT_FIRST: usize = 64;

/// Nodes removed at once.
const SWEPT_AT_ONCE: usize = 5_000;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The most units built at once. The first batch of a function is small,
    /// since its units may each take long; one that reads well under `bytes`
    /// makes the next larger, and one that reads more makes it smaller. The
    /// files a batch is handed are never more than that at once.
    pub units: usize,
    pub bytes: usize,
    /// End, as a kill would, once this many are built.
    pub stop_after: Option<usize>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            units: 5_000,
            bytes: 64 << 20,
            stop_after: None,
        }
    }
}

/// What a run did, for a log line and for a test.
#[derive(Debug, Default, Clone)]
pub struct Report {
    /// Why every unit was owed, where every unit was.
    pub everything_because: Option<String>,
    /// Changed raw rows, both sides counted once.
    pub raw_changes: usize,
    /// Whether the store is now for a later raw commit than it was: not
    /// when nothing a function reads changed.
    pub moved: bool,
    pub built: Vec<(&'static str, usize)>,
    pub failed: usize,
    pub rows_written: usize,
    pub rows_deleted: usize,
    pub nodes: usize,
    /// Of `nodes`, those that are documents.
    pub documents: usize,
    pub nodes_removed: usize,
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
    /// Of `nodes`, those that are documents.
    pub documents: usize,
    /// What the units emitted, as it was stored.
    pub nodes: Vec<Checked>,
    /// The nodes they no longer do.
    pub gone: Vec<String>,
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

/// The rules between functions that a type cannot hold.
fn check(functions: &[Function]) -> Result<()> {
    for (i, f) in functions.iter().enumerate() {
        let (before, name) = (&functions[..i], f.name);
        if before.iter().any(|g| g.name == name) {
            bail!("two functions are named {name}");
        }
        if let Some(t) = f.writes {
            if !t.name.starts_with(ORGANIZE_PREFIX) {
                bail!("{} is not named {ORGANIZE_PREFIX}…", t.name);
            }
            if before.iter().any(|g| g.writes_to(t.name)) {
                bail!("two functions write {}", t.name);
            }
        }
        for u in f.units() {
            let (Units::Rows(t) | Units::Values(t, _)) = u else {
                continue;
            };
            if functions[i..].iter().any(|g| g.writes_to(t.name)) {
                bail!(
                    "{name} takes its units from {}, which is not finished before it",
                    t.name
                );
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

/// What a run is to look at.
enum Owing<'a> {
    /// All that changed since the raw commit the store is for.
    SinceLast,
    /// Only what a row that changed since this raw commit names.
    ChangedSince(&'a str),
}

/// A source, its raw rows at one commit, and the store its nodes go in.
#[derive(Clone, Copy)]
pub struct Run<'a> {
    pub source: &'a dyn Source,
    /// All that decides what the functions give besides the source's own
    /// version and the rows.
    pub params: &'a str,
    pub raw: &'a RawStore,
    /// The file `raw` is read from, which the store names beside the commit.
    pub raw_db: &'a Path,
    pub blobs: Option<&'a BlobCas>,
    pub store: &'a IndexedMarkdownStore,
    pub limits: Limits,
}

impl Run<'_> {
    /// Bring the store to what every function gives. The last commit is the
    /// caller's to make, if the run finished.
    pub async fn bring_up_to_date(&self, observer: &mut dyn Observer) -> Result<Report> {
        self.in_batches(observer, Owing::SinceLast).await
    }

    /// Build in an empty store only the units a row that is not as it was
    /// at the commit `since` names, and those there is always one of.
    pub async fn changed_since(&self, since: &str, observer: &mut dyn Observer) -> Result<Report> {
        self.in_batches(observer, Owing::ChangedSince(since)).await
    }

    async fn in_batches(&self, observer: &mut dyn Observer, owing: Owing<'_>) -> Result<Report> {
        let lock = self.store.write_lock();
        check(self.source.functions())?;
        store::make_tables(lock.acquire().await?.conn(), self.source).await?;
        // One transaction from each commit to the next: what a run that
        // stops had done since the last is undone whole, cursor and all.
        lock.begin_transaction().await?;
        let done = self.batches(observer, owing).await;
        match &done {
            Ok(report) if report.finished => lock.commit_transaction().await?,
            _ => lock.rollback_transaction().await?,
        }
        done
    }

    async fn batches(&self, observer: &mut dyn Observer, owing: Owing<'_>) -> Result<Report> {
        let mut report = Report::default();
        let started = Instant::now();
        let (shapes, lacks) =
            cursor::raw_shapes(self.raw, &self.source.raw(), &self.source.optional()).await?;
        let raw = self.source.raw().into_iter();
        let held: Vec<_> = raw.filter(|t| shapes.contains_key(t.name)).collect();
        match owing {
            Owing::SinceLast => self.owe(&shapes, &held, &lacks, &mut report).await,
            Owing::ChangedSince(since) => self.owe_named(since, &held, &lacks, &mut report).await,
        }
        .context("work out what is owed")?;
        report.owing_ms = started.elapsed().as_millis();

        let mut answers = Answers {
            source_id: self.source.id().into(),
            raw: self.raw.pool(),
            blobs: self.blobs,
            files_at_once: self.limits.bytes,
            organized: self.store,
            written: store::written(self.source).iter().map(|t| t.name).collect(),
            raw_tables: held.iter().map(|t| t.name).collect(),
            lacks,
            indexes: HashMap::new(),
            bytes: 0,
            statements: 0,
        };
        let functions = self.source.functions().iter();
        report.built = functions.map(|f| (f.name, 0)).collect();
        // What a sweep takes away can owe a document whose sum held it.
        let mut finished = true;
        while finished {
            finished = self.build_owed(&mut answers, observer, &mut report).await?;
            if finished && !self.sweep(&mut report).await? {
                break;
            }
        }
        report.statements = answers.statements;
        report.bytes_read = answers.bytes;
        report.finished = finished;
        Ok(report)
    }

    /// Build all that is owed, function by function; false where the limits
    /// stopped it first.
    async fn build_owed(
        &self,
        answers: &mut Answers<'_>,
        observer: &mut dyn Observer,
        report: &mut Report,
    ) -> Result<bool> {
        let (lock, limits) = (self.store.write_lock(), self.limits);
        let mut earlier: Vec<&'static str> = Vec::new();
        for (position, f) in self.source.functions().iter().enumerate() {
            let may_read = Arc::new(earlier.clone());
            let owed: i64 = sql!(
                "etl.organize.count_owed",
                "SELECT count(*) FROM organize_owed"
            )
            .query_scalar()
            .fetch_one(&mut **lock.acquire().await?.conn())
            .await?;
            observer.owed(owed as usize);
            let mut at_once = limits.units.min(UNITS_AT_FIRST);
            let mut next = self.take(answers, f, 0, at_once, report).await?;
            while let Some((nth, units)) = next {
                report.built[position].1 += units.units.len();
                let mut batch = Batch {
                    units: units.units.len(),
                    ..Batch::default()
                };
                let before = answers.bytes;
                let building = Instant::now();
                let mut built = answers.build(self.source, f, &may_read, units).await?;
                report.building_ms += building.elapsed().as_millis();
                let read = answers.bytes - before;
                if read > limits.bytes {
                    at_once = (at_once / 2).max(1);
                } else if read < limits.bytes / 4 {
                    at_once = (at_once * 2).min(limits.units);
                }
                let ahead = self.take(answers, f, nth.1, at_once, report).await?;
                let writing = Instant::now();
                self.write(position, &mut built, nth, &mut batch, report)
                    .await
                    .with_context(|| format!("write what {} built", f.name))?;
                if observer.batch(batch)? {
                    lock.commit_transaction().await?;
                    let sealed = observer.seal().await;
                    lock.begin_transaction().await?;
                    sealed?;
                }
                report.writing_ms += writing.elapsed().as_millis();
                next = match ahead {
                    Some(ahead) => Some(ahead),
                    // What was written may have owed more of this one.
                    None => self.take(answers, f, 0, at_once, report).await?,
                };
            }
            if limits.stop_after.is_some_and(|n| report.units() >= n) {
                return Ok(false);
            }
            earlier.extend(f.writes.map(|t| t.name));
        }
        Ok(true)
    }

    /// The next units owed of `f` after the `after`th, at most `at_once` or
    /// what the limits leave, with where in the queue they are.
    async fn take(
        &self,
        answers: &mut Answers<'_>,
        f: &Function,
        after: i64,
        at_once: usize,
        report: &Report,
    ) -> Result<Option<((i64, i64), Taken)>> {
        let left = self.limits.stop_after;
        let left = left.map_or(at_once, |n| n.saturating_sub(report.units()));
        let owed: Vec<(i64, String)> = sql!(
            "etl.organize.list_next_owed",
            "SELECT nth, unit FROM organize_owed INDEXED BY organize_owed_in_turn \
              WHERE function = ? AND nth > ? ORDER BY nth LIMIT ?"
        )
        .query_as()
        .bind(f.name)
        .bind(after)
        .bind(at_once.min(left) as i64)
        .fetch_all(&mut **self.store.write_lock().acquire().await?.conn())
        .await?;
        let (Some(first), Some(last)) = (owed.first(), owed.last()) else {
            return Ok(None);
        };
        let nth = (first.0, last.0);
        let units = owed.into_iter().map(|(_, unit)| unit).collect();
        Ok(Some((nth, answers.take(f, units).await?)))
    }

    async fn write(
        &self,
        position: usize,
        built: &mut [crate::reader::Built],
        nth: (i64, i64),
        batch: &mut Batch,
        report: &mut Report,
    ) -> Result<()> {
        let (source, store) = (self.source, self.store);
        let settled = emitted::settle(store, source, position, built).await?;
        let functions = source.functions();
        let function = &functions[position];
        let mut guard = store.write_lock().acquire().await?;
        let conn = guard.conn();
        // One that asked for a node may have it now; those of this batch have
        // had their answer.
        store::owe_askers(conn, NODE, &settled.let_go).await?;
        let wrote = store::write(conn, source, function, built, nth).await?;
        for (function, unit) in &settled.outranked {
            store::owe(conn, function, std::slice::from_ref(unit)).await?;
        }
        let changed: Vec<String> = settled.changed.iter().cloned().collect();
        for asker in store::functions_asking(conn, SUM, &changed).await? {
            let asks_at = functions.iter().position(|f| f.name == asker);
            if asks_at.is_none_or(|at| at <= position) {
                bail!(
                    "{asker} asks what a document adds up to, which {} is still to change",
                    function.name
                );
            }
        }
        store::owe_askers(conn, SUM, &changed).await?;

        // A problem is filed by what the store holds: again when that moves.
        let moved = settled.nodes.iter().map(|n| n.uuid());
        let moved: Vec<&str> = moved
            .chain(settled.gone.iter().map(String::as_str))
            .collect();
        let mut scopes = wrote.problems_in;
        scopes.extend(store::with_problems(conn, &moved).await?);
        let problems = store::problems_in(conn, Some(&scopes)).await?;
        drop(guard);
        if !scopes.is_empty() {
            let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
            store.put_problems_in(&scopes, &problems)?;
        }

        batch.documents = settled.nodes.iter().filter(|n| n.row.is_document).count();
        batch.nodes = settled.nodes;
        batch.gone = settled.gone;
        report.rows_written += wrote.rows_written;
        report.rows_deleted += wrote.rows_deleted;
        report.failed += wrote.failed;
        report.nodes += batch.nodes.len();
        report.documents += batch.documents;
        report.nodes_removed += batch.gone.len();
        report.documents_removed += settled.documents_gone;
        Ok(())
    }

    /// Once all is built, where any other set of functions may have written
    /// here, take away what none of these emits. Whether that owes anything.
    async fn sweep(&self, report: &mut Report) -> Result<bool> {
        let store = self.store;
        let mut guard = store.write_lock().acquire().await?;
        let marked = sql!(
            "etl.organize.clear_owed_sweep",
            "DELETE FROM organize_owed INDEXED BY organize_owed_in_turn WHERE function = ?"
        )
        .query()
        .bind(store::SWEEP)
        .execute(&mut **guard.conn())
        .await?;
        if marked.rows_affected() == 0 {
            return Ok(false);
        }
        let gone: Vec<String> = sql!(
            "etl.organize.list_nodes_no_one_holds",
            "SELECT uuid FROM datalib_nodes \
          WHERE uuid NOT IN (SELECT uuid FROM organize_nodes) \
            AND uuid NOT IN (SELECT uuid FROM problem_nodes)"
        )
        .query_scalar()
        .fetch_all(&mut **guard.conn())
        .await?;
        report.nodes_removed += gone.len();
        report.documents_removed += emitted::count_documents(guard.conn(), &gone).await?;
        let found = store::problems_in(guard.conn(), None).await?;
        drop(guard);
        let mut changed: BTreeSet<String> = BTreeSet::new();
        for gone in gone.chunks(SWEPT_AT_ONCE) {
            changed.extend(store.put_parts(self.source.version(), &[], gone)?);
        }
        let scopes: BTreeSet<String> = found.into_iter().map(|p| p.scope_key).collect();
        store.keep_problems_in_only(&scopes)?;
        let changed: Vec<String> = changed.into_iter().collect();
        let conn = &mut store.write_lock().acquire().await?;
        store::owe_askers(conn.conn(), SUM, &changed).await?;
        Ok(!changed.is_empty())
    }

    /// Move the cursor to `raw`'s commit and owe, in the same transaction,
    /// every unit that move could change. Where it could change none the
    /// cursor stays, so that a sync that fetched nothing writes nothing.
    async fn owe(
        &self,
        shapes: &Shapes,
        held: &[&'static Table],
        lacks: &Lacks,
        report: &mut Report,
    ) -> Result<()> {
        let (source, raw) = (self.source, self.raw);
        let mut guard = self.store.write_lock().acquire().await?;
        let conn = &mut **guard.conn();
        let same_functions = !store::write_functions(conn, source).await?;
        let now = Cursor::at(raw, self.raw_db, source.version(), self.params, shapes)?;
        let from = match now.goes_on_from(conn, raw).await? {
            Ok(_) if !same_functions => Err("the source's functions changed".to_string()),
            from => from,
        };
        match from {
            Err(why) => {
                report.moved = true;
                report.everything_because = Some(why);
                store::forget_all_but(conn, source.functions()).await?;
                for f in source.functions() {
                    store::owe_everything(raw.pool(), conn, source, held, lacks, f).await?;
                }
                store::owe(conn, store::SWEEP, &[String::new()]).await?;
            }
            Ok(from) if from != now.commit => {
                let mut watch = Watch::new(conn, source, held.to_vec()).await?;
                for table in held {
                    let range = (from.as_str(), now.commit.as_str());
                    report.raw_changes +=
                        store::diff(raw.pool(), conn, &mut watch, table, lacks, range).await?;
                }
            }
            Ok(_) => {}
        }
        if report.raw_changes == 0 && !report.moved {
            return Ok(());
        }
        report.moved = true;
        now.write(conn, raw).await
    }

    /// Owe the units named by a row that differs between the commit `since`
    /// and the raw store's.
    async fn owe_named(
        &self,
        since: &str,
        held: &[&'static Table],
        lacks: &Lacks,
        report: &mut Report,
    ) -> Result<()> {
        let (source, raw) = (self.source, self.raw);
        let to = raw.pin().commit().to_string();
        let mut guard = self.store.write_lock().acquire().await?;
        let conn = &mut **guard.conn();
        for f in source.functions() {
            for units in f.units() {
                if let Units::One(unit) = units {
                    store::owe(conn, f.name, &[unit.to_string()]).await?;
                }
            }
        }
        let mut watch = Watch::new(conn, source, held.to_vec()).await?;
        for table in held {
            let range = (since, to.as_str());
            report.raw_changes +=
                store::diff(raw.pool(), conn, &mut watch, table, lacks, range).await?;
        }
        Ok(())
    }
}
