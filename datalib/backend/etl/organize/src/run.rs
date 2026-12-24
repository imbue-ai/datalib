//! One run: owe what changed since the last, then build what is owed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::BlobCas;
use datalib_etl::doltlite_raw::{self, Reader as RawStore};
use datalib_etl_render::indexed_markdown::{IndexedMarkdownStore, ORGANIZE_PREFIX};
use datalib_etl_render::node_parts::Checked;
use datalib_sql::sql;

use crate::emitted::{self, NODE};
use crate::reader::{Answers, LOST_BLOB, SUM};
use crate::store::{self, Watch};
use crate::{Function, Source, Units};

/// Nodes removed at once.
const SWEPT_AT_ONCE: usize = 5_000;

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

struct EveryUnits<'a> {
    store: &'a IndexedMarkdownStore,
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
        self.store.commit("organize: part").map(drop)
    }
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
    pub blobs: Option<&'a BlobCas>,
    pub store: &'a IndexedMarkdownStore,
    pub limits: Limits,
}

impl Run<'_> {
    /// Bring the store to what every function gives, and commit it.
    pub async fn commit(&self) -> Result<Report> {
        let mut commits = EveryUnits {
            store: self.store,
            every: self.limits.commit_every,
            since: 0,
        };
        let report = self.bring_up_to_date(&mut commits).await?;
        if report.finished {
            self.store.commit("organize")?;
        }
        Ok(report)
    }

    /// [`Run::commit`], but for its last commit, which is the caller's to
    /// make.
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
        match owing {
            Owing::SinceLast => self.owe(&mut report).await,
            Owing::ChangedSince(since) => self.owe_named(since, &mut report).await,
        }
        .context("work out what is owed")?;
        report.owing_ms = started.elapsed().as_millis();

        let mut answers = Answers {
            source_id: self.source.id().into(),
            raw: self.raw.pool(),
            blobs: self.blobs,
            organized: self.store,
            written: store::written(self.source).iter().map(|t| t.name).collect(),
            raw_tables: self.source.raw().iter().map(|t| t.name).collect(),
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
            let mut at_once = limits.units;
            loop {
                let left = limits.stop_after.map(|n| n.saturating_sub(report.units()));
                if left == Some(0) {
                    return Ok(false);
                }
                let take = left.map_or(at_once, |left| at_once.min(left));
                let units: Vec<String> = sql!(
                    "etl.organize.list_next_owed",
                    "SELECT unit FROM organize_owed WHERE fn = ? ORDER BY unit LIMIT ?"
                )
                .query_scalar()
                .bind(f.name)
                .bind(take as i64)
                .fetch_all(&mut **lock.acquire().await?.conn())
                .await?;
                if units.is_empty() {
                    break;
                }
                report.built[position].1 += units.len();
                let mut batch = Batch {
                    units: units.len(),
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
                let writing = Instant::now();
                self.write(position, &mut built, &mut batch, report)
                    .await
                    .with_context(|| format!("write what {} built", f.name))?;
                if observer.batch(batch)? {
                    lock.commit_transaction().await?;
                    let sealed = observer.seal().await;
                    lock.begin_transaction().await?;
                    sealed?;
                }
                report.writing_ms += writing.elapsed().as_millis();
            }
            earlier.extend(f.writes.map(|t| t.name));
        }
        Ok(true)
    }

    async fn write(
        &self,
        position: usize,
        built: &mut [crate::reader::Built],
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
        let wrote = store::write(conn, source, function, built).await?;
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
            "DELETE FROM organize_owed WHERE fn = ?"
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
        store.keep_inputs_of_only(&[])?;
        let scopes: BTreeSet<String> = found.into_iter().map(|p| p.scope_key).collect();
        store.drop_problems_in_no(&scopes)?;
        let changed: Vec<String> = changed.into_iter().collect();
        let conn = &mut store.write_lock().acquire().await?;
        store::owe_askers(conn.conn(), SUM, &changed).await?;
        Ok(!changed.is_empty())
    }

    /// Move the cursor to `raw`'s commit and owe, in the same transaction,
    /// every unit that move could change. Where it could change none the
    /// cursor stays, so that a sync that fetched nothing writes nothing.
    async fn owe(&self, report: &mut Report) -> Result<()> {
        let (source, raw) = (self.source, self.raw);
        let to = raw.pin().commit().to_string();
        let stamp = self.stamp().await?;
        let mut guard = self.store.write_lock().acquire().await?;
        let conn = &mut **guard.conn();
        let cursor: Option<(String, String)> = sql!(
            "etl.organize.read_cursor",
            "SELECT raw_commit, raw_tree FROM organize_raw_cursor WHERE stamp = ?"
        )
        .query_as()
        .bind(&stamp)
        .fetch_optional(&mut *conn)
        .await?;
        let from = match &cursor {
            Some((commit, tree)) => {
                doltlite_raw::resolve_commit(raw.pool(), commit, Some(tree)).await?
            }
            None => None,
        };
        match from {
            None => {
                report.moved = true;
                store::forget_all_but(conn, source.functions()).await?;
                for f in source.functions() {
                    store::owe_everything(raw.pool(), conn, source, f).await?;
                }
                store::owe(conn, store::SWEEP, &[String::new()]).await?;
            }
            Some(from) if from != to => {
                let mut watch = Watch::new(conn, source, source.raw()).await?;
                for table in source.raw() {
                    report.raw_changes +=
                        store::diff(raw.pool(), conn, &mut watch, table, &from, &to).await?;
                }
            }
            Some(_) => {}
        }
        report.moved |= owe_found_blobs(conn, self.blobs).await?;
        if report.raw_changes == 0 && !report.moved {
            return Ok(());
        }
        report.moved = true;
        sql!(
            "etl.organize.write_cursor",
            "INSERT OR REPLACE INTO organize_raw_cursor (id, raw_commit, raw_tree, stamp) \
         VALUES (1, ?, ?, ?)"
        )
        .query()
        .bind(&to)
        .bind(doltlite_raw::tree_of(raw.pool(), &to).await?)
        .bind(stamp)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// All that decides what the store holds besides the raw rows: what each
    /// function is, the settings, and the raw tables' shapes, since a row diff
    /// across a change to one is not to be relied on.
    async fn stamp(&self) -> Result<String> {
        let source = self.source;
        let raw: Vec<&str> = source.raw().iter().map(|t| t.name).collect();
        let shapes: BTreeMap<String, String> = sql!(
            "etl.organize.read_table_shapes",
            "SELECT name, sql FROM sqlite_master \
          WHERE type = 'table' AND name IN (SELECT value FROM json_each(?))"
        )
        .query_as::<(String, String)>()
        .bind(serde_json::to_string(&raw)?)
        .fetch_all(self.raw.pool())
        .await?
        .into_iter()
        .collect();
        if let Some(table) = raw.iter().find(|t| !shapes.contains_key(**t)) {
            bail!("the raw store has no table {table}");
        }
        let functions = source.functions().iter().map(|f| {
            let units = f.units().map(|u| match u {
                Units::Rows(t) => [t.name, t.key],
                Units::Values(t, column) => [t.name, column],
                Units::One(unit) => ["", unit],
            });
            (f.name, f.writes.map(|t| t.name), units.collect::<Vec<_>>())
        });
        Ok(serde_json::json!({
            "version": source.version(),
            "functions": functions.collect::<Vec<_>>(),
            "params": self.params,
            "raw": shapes,
        })
        .to_string())
    }

    /// Owe the units named by a row that differs between the commit `since`
    /// and the raw store's.
    async fn owe_named(&self, since: &str, report: &mut Report) -> Result<()> {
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
        let mut watch = Watch::new(conn, source, source.raw()).await?;
        for table in source.raw() {
            report.raw_changes +=
                store::diff(raw.pool(), conn, &mut watch, table, since, &to).await?;
        }
        Ok(())
    }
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
