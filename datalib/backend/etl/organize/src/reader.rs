//! What a function reads through. A question is queued, and [`Batch`]
//! answers every unit's questions of one shape with one statement, so
//! code written for one unit runs as a bulk query. Every question but
//! one for the rows that name the unit is recorded, answered or not.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use anyhow::{bail, Context, Result};
use datalib_etl::blob_cas::{blake3_hex, BlobCas, Described};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl::run_problems::catching_panics;
use datalib_etl_render::grid_index::WriteLockGuard;
use datalib_etl_render::indexed_markdown::{DocumentSum, IndexedMarkdownStore};
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_sql::{sql, sql_id, Sql};
use futures::channel::oneshot;
use futures::stream::BoxStream;
use futures::TryStreamExt as _;
use rayon::prelude::*;
use serde_json::Value;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row as _, SqliteConnection, SqlitePool};

use crate::store::key_of;
use crate::table::{Holds, Lacks, Row, Table};
use crate::{Function, Output, Source, Units};

/// The column a read of a whole table is recorded under.
pub(crate) const WHOLE: &str = "*";

/// One question a unit asked: the rows of `table` whose `column` is
/// `value`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Read {
    pub table: &'static str,
    pub column: &'static str,
    pub value: String,
}

/// What a unit is recorded to have read that asked what a document's nodes
/// add up to: the nodes in it, of this store.
pub(crate) const SUM: (&str, &str) = ("datalib_nodes", "document_uuid");

type Rows = Arc<Vec<Row>>;

struct Question {
    table: &'static Table,
    column: &'static str,
    value: String,
    answer: oneshot::Sender<Rows>,
}

type BlobAnswer = oneshot::Sender<Option<Described>>;
/// A file's bytes, none where nothing holds them, or why it did not read.
type FileRead = std::result::Result<Option<Arc<Vec<u8>>>, String>;
type FileAnswer = oneshot::Sender<FileRead>;

/// Where the bytes with a hash are asked for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Bytes {
    InStore(String),
    OnDisk(PathBuf, String),
}

/// What a unit has asked and is still to be answered.
#[derive(Default)]
struct Asked {
    rows: Vec<Question>,
    blobs: Vec<(String, BlobAnswer)>,
    files: Vec<(Bytes, FileAnswer)>,
    sums: Vec<(String, oneshot::Sender<DocumentSum>)>,
}

/// What was made of a row, and what was found wrong with it on the way.
type Making = Arc<OnceLock<(Arc<dyn Any + Send + Sync>, Vec<ProblemRow>)>>;
/// What the units of a batch have made of a row, by what it is made into
/// and the row's table and key.
type Made = Arc<Mutex<HashMap<(TypeId, &'static str, String), Making>>>;

/// By table, the rows that units are, by key.
type OwnRows = HashMap<&'static str, HashMap<String, Rows>>;

/// Answers for one unit, and records what it asked and what it found
/// wrong.
pub struct Reader {
    source_id: Arc<str>,
    asked: Mutex<Asked>,
    made: Made,
    problems: Mutex<Vec<ProblemRow>>,
    /// What the unit is named by, which is never recorded.
    own: &'static Function,
    unit: String,
    /// The rows it is, by table.
    own_rows: Vec<(&'static str, Rows)>,
    /// The helper tables this function may read.
    earlier: Arc<Vec<&'static str>>,
    written: Arc<Vec<&'static str>>,
    reads: Mutex<BTreeSet<Read>>,
}

impl Reader {
    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked.lock().expect("asked")
    }

    /// The row `key` names, or none; a row that comes to be is noticed.
    pub async fn get(&self, table: &'static Table, key: &str) -> Result<Option<Row>> {
        Ok(self.list(table, table.key, key).await?.into_iter().next())
    }

    /// Every row whose `column` is `value`, by key, then by what it holds.
    /// The table must have an
    /// index that starts with the column.
    pub async fn list(
        &self,
        table: &'static Table,
        column: &'static str,
        value: &str,
    ) -> Result<Vec<Row>> {
        let answer = self.question(table, column, value)?;
        let rows = answer.await.context("the batch ended before it answered")?;
        Ok(rows.to_vec())
    }

    /// [`Reader::list`] for each of `values`, asked at once.
    pub async fn lists(
        &self,
        table: &'static Table,
        column: &'static str,
        values: impl IntoIterator<Item = &str>,
    ) -> Result<Vec<Vec<Row>>> {
        let asked = values
            .into_iter()
            .map(|value| self.question(table, column, value));
        let mut all = Vec::new();
        for answer in asked.collect::<Result<Vec<_>>>()? {
            let rows = answer.await.context("the batch ended before it answered")?;
            all.push(rows.to_vec());
        }
        Ok(all)
    }

    /// Every row, by key: for a table that stays small.
    pub async fn whole(&self, table: &'static Table) -> Result<Vec<Row>> {
        self.list(table, WHOLE, "").await
    }

    /// What the nodes of `document` add up to, but for its own: all a chat's
    /// row takes from its messages. The functions that emit them come
    /// before this one.
    pub async fn adds_up(&self, document: &str) -> Result<DocumentSum> {
        self.reads.lock().expect("reads").insert(Read {
            table: SUM.0,
            column: SUM.1,
            value: document.to_string(),
        });
        let (answer, answered) = oneshot::channel();
        let asked = (document.to_string(), answer);
        self.asked().sums.push(asked);
        answered.await.context("the batch ended before it answered")
    }

    /// The bytes the blob store holds under `blake3`, a hash a row it read
    /// names. A batch is handed no more of them at once than its limit, so
    /// ask last: a unit that waits for something else still holds its own.
    pub async fn bytes(&self, blake3: &str) -> Result<Option<Arc<Vec<u8>>>> {
        self.file(Bytes::InStore(blake3.to_string())).await
    }

    /// The bytes of the file at `path`, which a row it read says are those
    /// `blake3` is the hash of; none where the file holds others now, and an
    /// error where it cannot be read. For a source whose files stay where
    /// their owner keeps them. Handed out as [`Reader::bytes`] are.
    pub async fn bytes_on_disk(&self, path: &Path, blake3: &str) -> Result<Option<Arc<Vec<u8>>>> {
        let file = Bytes::OnDisk(path.to_path_buf(), blake3.to_string());
        self.file(file).await
    }

    async fn file(&self, file: Bytes) -> Result<Option<Arc<Vec<u8>>>> {
        let (answer, answered) = oneshot::channel();
        self.asked().files.push((file, answer));
        let read = answered.await;
        let read = read.context("the batch ended before it answered")?;
        read.map_err(anyhow::Error::msg)
    }

    fn ask_blob(&self, blake3: &str) -> oneshot::Receiver<Option<Described>> {
        let (answer, answered) = oneshot::channel();
        let asked = (blake3.to_string(), answer);
        self.asked().blobs.push(asked);
        answered
    }

    /// What `work` comes to once every row it looks up is there. It is run,
    /// the rows it did not have are read, and it is run again, until it has
    /// them all: so code that is no `async` reads like any other, and what
    /// it looks up is recorded.
    pub async fn settle<T>(&self, work: impl Fn(&Known) -> Result<T>) -> Result<T> {
        let mut known = Known::default();
        loop {
            // What it says before it has all it looks up is no answer.
            let done = catching_panics(|| work(&known));
            let wanted = std::mem::take(&mut *known.wanted.lock().expect("wanted"));
            let blobs = std::mem::take(&mut *known.wanted_blobs.lock().expect("blobs"));
            if wanted.is_empty() && blobs.is_empty() {
                let unparsed = known.unparsed.into_inner().expect("unparsed");
                for (table, key, text) in unparsed {
                    self.report_unread(table, &key, &text);
                }
                return done;
            }
            drop(done);
            let mut asked = Vec::with_capacity(wanted.len());
            for ((name, key), table) in wanted {
                let answer = self.question(table, table.key, &key)?;
                asked.push(((name, key), answer));
            }
            let blobs: Vec<_> = blobs.into_iter().map(|b| (self.ask_blob(&b), b)).collect();
            for (which, answer) in asked {
                let rows = answer.await.context("the batch ended")?;
                known.rows.insert(which, rows.first().cloned());
            }
            for (answer, blake3) in blobs {
                let blob = answer.await.context("the batch ended")?;
                known.blobs.insert(blake3, blob);
            }
        }
    }

    /// `row`'s `column` read as JSON; one that will not parse is reported,
    /// and is none.
    pub fn json(&self, row: &Row, column: &str) -> Option<Value> {
        let text = row.get(column)?;
        match serde_json::from_str(text) {
            Ok(value) => Some(value),
            Err(_) => {
                self.report_unread(row.table, row.key(), text);
                None
            }
        }
    }

    /// What `make` makes of `row`, made once for all the units of a batch
    /// that ask: for a row that many units each take a part of. Whatever
    /// else it is made from, each of them reads for itself, so that it is
    /// recorded; what `make` reports is reported by them all.
    pub fn once<T: Send + Sync + 'static>(&self, row: &Row, make: impl FnOnce() -> T) -> Arc<T> {
        let which = (TypeId::of::<T>(), row.table.name, row.key().to_string());
        let making = self
            .made
            .lock()
            .expect("made")
            .entry(which)
            .or_default()
            .clone();
        let (made, wrong) = making.get_or_init(|| {
            let others = std::mem::take(&mut *self.problems());
            let made = Arc::new(make());
            (made, std::mem::replace(&mut *self.problems(), others))
        });
        wrong.iter().for_each(|p| self.report_once(p));
        made.clone().downcast().expect("it is held by its type")
    }

    /// Something this unit could not do with a raw row. Two units may find
    /// the same: it stands until neither does.
    pub fn report(&self, problem: ProblemRow) {
        self.problems().push(problem);
    }

    /// A unit that comes upon it twice has found one thing wrong.
    fn report_once(&self, problem: &ProblemRow) {
        let mut found = self.problems();
        if !found.contains(problem) {
            found.push(problem.clone());
        }
    }

    fn problems(&self) -> MutexGuard<'_, Vec<ProblemRow>> {
        self.problems.lock().expect("problems")
    }

    /// [`Reader::report`], of the row of `table` that `key` names.
    pub fn report_row(&self, table: &Table, key: &str, severity: Severity, what: Problem) {
        self.report(self.about_row(table, key, severity, what));
    }

    fn about_row(&self, table: &Table, key: &str, severity: Severity, what: Problem) -> ProblemRow {
        let row = Scope::Entity(&format!("{}:{key}", table.name));
        ProblemRow::new(&self.source_id, Stage::Parse, row, None, severity, what)
    }

    /// The row of `table` that `key` names does not read as what it should
    /// be; `sample` is what it says, or why.
    pub fn report_unread(&self, table: &Table, key: &str, sample: &str) {
        let what = Problem::record(Reason::Undeserializable, sample);
        self.report_once(&self.about_row(table, key, Severity::Error, what));
    }

    fn question(
        &self,
        table: &'static Table,
        column: &'static str,
        value: &str,
    ) -> Result<oneshot::Receiver<Rows>> {
        if self.written.contains(&table.name) && !self.earlier.contains(&table.name) {
            bail!(
                "{} is written by this function or a later one, so it is not finished yet",
                table.name
            );
        }
        if column != WHOLE && column != table.key && table.position(column).is_none() {
            bail!(
                "{} declares no column {column}, so a change to it would go unseen",
                table.name
            );
        }
        let (answer, answered) = oneshot::channel();
        let own = self.is_own(table, column, value);
        if own && column == table.key {
            if let Some((_, rows)) = self.own_rows.iter().find(|(t, _)| *t == table.name) {
                let _ = answer.send(rows.clone());
                return Ok(answered);
            }
        }
        if !own {
            self.reads.lock().expect("reads").insert(Read {
                table: table.name,
                column,
                value: value.to_string(),
            });
        }
        self.asked().rows.push(Question {
            table,
            column,
            value: value.to_string(),
            answer,
        });
        Ok(answered)
    }

    fn is_own(&self, table: &Table, column: &str, value: &str) -> bool {
        value == self.unit && self.own.is_named_by(table.name, column)
    }
}

/// A table and the key of one of its rows.
type Which = (&'static str, String);

/// The rows [`Reader::settle`] has read so far for a function that waits
/// for none.
#[derive(Default)]
pub struct Known {
    rows: HashMap<Which, Option<Row>>,
    wanted: Mutex<BTreeMap<Which, &'static Table>>,
    blobs: HashMap<String, Option<Described>>,
    wanted_blobs: Mutex<BTreeSet<String>>,
    parsed: Mutex<HashMap<Which, Option<Arc<Value>>>>,
    unparsed: Mutex<Vec<(&'static Table, String, String)>>,
}

impl Known {
    /// These rows and no others: for a test of what is made of them.
    pub fn holding(rows: impl IntoIterator<Item = Row>) -> Self {
        let of = |row: Row| ((row.table.name, row.key().to_string()), Some(row));
        Known {
            rows: rows.into_iter().map(of).collect(),
            ..Known::default()
        }
    }

    /// Those of `self` and these besides.
    pub fn and(mut self, rows: impl IntoIterator<Item = Row>) -> Self {
        self.rows.extend(Known::holding(rows).rows);
        self
    }

    /// What the blob store holds under `blake3`, a hash a row it read
    /// names; none also while it is still to be asked for. It is not
    /// recorded: the store keeps every file a row names.
    pub fn blob(&self, blake3: &str) -> Option<Described> {
        match self.blobs.get(blake3) {
            Some(blob) => blob.clone(),
            None => {
                let mut wanted = self.wanted_blobs.lock().expect("blobs");
                wanted.insert(blake3.to_string());
                None
            }
        }
    }

    /// The row `key` names. None is also the answer while it is still to
    /// be read, when what is made of it is thrown away.
    pub fn get(&self, table: &'static Table, key: &str) -> Option<&Row> {
        let which = (table.name, key.to_string());
        match self.rows.get(&which) {
            Some(row) => row.as_ref(),
            None => {
                self.wanted.lock().expect("wanted").insert(which, table);
                None
            }
        }
    }

    /// [`Known::get`]'s `column` as JSON, parsed once however often it is
    /// asked for; one that will not parse is reported, and is none.
    pub fn json(&self, table: &'static Table, key: &str, column: &str) -> Option<Arc<Value>> {
        let row = self.get(table, key)?;
        let mut parsed = self.parsed.lock().expect("parsed");
        let parse = || {
            let text = row.get(column)?;
            match serde_json::from_str(text) {
                Ok(value) => Some(Arc::new(value)),
                Err(_) => {
                    let unparsed = (table, key.to_string(), text.to_string());
                    self.unparsed.lock().expect("unparsed").push(unparsed);
                    None
                }
            }
        };
        parsed
            .entry((table.name, key.to_string()))
            .or_insert_with(parse)
            .clone()
    }
}

/// A file a unit waits for.
struct Wanted {
    file: Bytes,
    size: usize,
    answer: FileAnswer,
}

/// What a unit came to: what it owns, or why that is unknown, and what it
/// read and found wrong either way.
pub(crate) struct Built {
    pub unit: String,
    pub outcome: Result<Output>,
    pub reads: BTreeSet<Read>,
    pub problems: Vec<ProblemRow>,
}

/// Answers questions from the raw store at one commit, from its blob
/// store, and from the helper tables in the store being written.
pub(crate) struct Answers<'a> {
    pub source_id: Arc<str>,
    pub raw: &'a SqlitePool,
    pub blobs: Option<&'a BlobCas>,
    /// The most bytes of files handed out at once.
    pub files_at_once: usize,
    pub organized: &'a IndexedMarkdownStore,
    /// Every table some function of the source writes.
    pub written: Vec<&'static str>,
    /// Every raw table whose changes are followed.
    pub raw_tables: Vec<&'static str>,
    pub lacks: Lacks,
    /// The index each (table, column) is read through.
    pub indexes: HashMap<(&'static str, &'static str), String>,
    pub bytes: usize,
    pub statements: usize,
}

/// Units to be built at once, and the rows of raw tables they are, which
/// are being read.
pub(crate) struct Taken {
    pub units: Vec<String>,
    rows: tokio::task::JoinHandle<Result<OwnRows>>,
}

/// Where a table is read.
enum Conn<'a> {
    Raw(sqlx::pool::PoolConnection<sqlx::Sqlite>),
    Organized(WriteLockGuard<'a>),
}

impl Conn<'_> {
    fn get(&mut self) -> &mut SqliteConnection {
        match self {
            Conn::Raw(conn) => conn,
            Conn::Organized(guard) => guard.conn(),
        }
    }
}

impl<'a> Answers<'a> {
    async fn conn(&self, table: &str) -> Result<Conn<'a>> {
        Ok(match self.written.contains(&table) {
            true => Conn::Organized(self.organized.write_lock().acquire().await?),
            false => Conn::Raw(self.raw.acquire().await?),
        })
    }

    /// Start to read the raw rows `units` of `function` are. Nothing a run
    /// writes changes those, so it can go on writing meanwhile.
    pub async fn take(&mut self, function: &Function, units: Vec<String>) -> Result<Taken> {
        let mut reads = Vec::new();
        for table in function.units().filter_map(Units::row) {
            if self.written.contains(&table.name) || self.lacks.any(table.name, table.key) {
                continue;
            }
            let conn = &mut *self.raw.acquire().await?;
            let through = self.index(conn, table, table.key).await?;
            let order = order_of_units(conn, table).await?;
            reads.push((table, row_columns(table, "", &self.lacks), through, order));
        }
        self.statements += reads.len();
        let (raw, asked) = (self.raw.clone(), units.clone());
        let rows = tokio::spawn(async move {
            let mut own = OwnRows::new();
            for (table, read, through, order) in reads {
                let conn = &mut *raw.acquire().await?;
                let found = match order {
                    Some(order) => run_of(conn, table, &order, &read, &through, &asked).await?,
                    None => HashMap::new(),
                };
                let rest: Vec<&String> = asked.iter().filter(|u| !found.contains_key(*u)).collect();
                let rest = serde_json::to_string(&rest)?;
                let mut all = rows(conn, table, table.key, &read, &through, &rest).await?;
                all.extend(found);
                own.insert(table.name, all);
            }
            Ok(own)
        });
        Ok(Taken { units, rows })
    }

    /// Build what was `taken`: every unit runs until it waits, their
    /// questions are answered together, and they run on. One its function's
    /// sources no longer name has come to nothing and read nothing: `build`
    /// is not asked, and what it wrote and read before goes.
    pub async fn build(
        &mut self,
        source: &dyn Source,
        function: &'static Function,
        earlier: &Arc<Vec<&'static str>>,
        taken: Taken,
    ) -> Result<Vec<Built>> {
        let Taken { units, rows } = taken;
        let mut own = rows.await.context("read the rows of a batch")??;
        let named = self.named(function, &units, &mut own).await?;
        let found = own.values().flat_map(HashMap::values);
        self.bytes += found
            .flat_map(|rows| rows.iter())
            .map(Row::size)
            .sum::<usize>();
        let (units, gone): (Vec<String>, Vec<String>) =
            units.into_iter().partition(|u| named.contains(u));
        let (mut files_wanted, made) = (Vec::new(), Made::default());
        let written = Arc::new(self.written.clone());
        let readers: Vec<Reader> = units
            .into_iter()
            .map(|unit| Reader {
                source_id: self.source_id.clone(),
                asked: Mutex::default(),
                own_rows: own
                    .iter_mut()
                    .map(|(table, rows)| (*table, rows.remove(&unit).unwrap_or_default()))
                    .collect(),
                made: made.clone(),
                problems: Mutex::default(),
                own: function,
                unit,
                earlier: earlier.clone(),
                written: written.clone(),
                reads: Mutex::default(),
            })
            .collect();
        let mut running: Vec<_> = readers
            .iter()
            .map(|r| Some(source.build(function.name, &r.unit, r)))
            .collect();
        let mut outcomes: Vec<Option<Result<Output>>> = readers.iter().map(|_| None).collect();
        let waker = futures::task::noop_waker();
        loop {
            // Side by side: no unit sees another, and each keeps its own
            // questions, so they are asked in the order of the units.
            let slots = running.par_iter_mut().zip(&mut outcomes);
            slots.for_each(|(slot, outcome)| {
                let Some(build) = slot else { return };
                let mut cx = std::task::Context::from_waker(&waker);
                // A panic is that unit's failure and no other's.
                let polled = catching_panics(|| Ok(build.as_mut().poll(&mut cx)));
                let done = match polled {
                    Ok(std::task::Poll::Pending) => return,
                    Ok(std::task::Poll::Ready(done)) => done,
                    Err(panicked) => Err(panicked),
                };
                *outcome = Some(done);
                *slot = None;
            });
            let waiting = running.iter().flatten().count();
            if waiting == 0 {
                break;
            }
            let mut asked = Asked::default();
            for reader in &readers {
                let mut one = std::mem::take(&mut *reader.asked());
                asked.rows.append(&mut one.rows);
                asked.blobs.append(&mut one.blobs);
                asked.files.append(&mut one.files);
                asked.sums.append(&mut one.sums);
            }
            let Asked {
                rows,
                blobs,
                files,
                sums,
            } = asked;
            let lookups = rows.len() + blobs.len() + sums.len();
            if lookups + files.len() + files_wanted.len() == 0 {
                bail!(
                    "{waiting} units of {} wait on something that is not the reader",
                    function.name
                );
            }
            self.answer(rows).await?;
            self.answer_blobs(blobs).await?;
            self.answer_sums(sums).await?;
            files_wanted.extend(self.sizes_of(files).await?);
            files_wanted = self.answer_files(files_wanted).await?;
        }
        drop(running);
        let gone = gone.into_iter().map(|unit| Built {
            unit,
            outcome: Ok(Output::default()),
            reads: BTreeSet::new(),
            problems: Vec::new(),
        });
        let built = readers.into_iter().zip(outcomes).map(|(r, outcome)| Built {
            unit: r.unit,
            outcome: outcome.expect("every unit ended"),
            reads: r.reads.into_inner().expect("reads"),
            problems: r.problems.into_inner().expect("problems"),
        });
        Ok(built.chain(gone).collect())
    }

    /// Those of `units` that `function`'s sources name now, `own` being the
    /// raw rows they are, to which those of helper tables are added.
    async fn named(
        &mut self,
        function: &Function,
        units: &[String],
        own: &mut OwnRows,
    ) -> Result<HashSet<String>> {
        let mut named = HashSet::new();
        for source in function.units() {
            let (table, column) = match source {
                Units::One(unit) => {
                    named.insert(unit.to_string());
                    continue;
                }
                Units::Rows(t) => {
                    if self.written.contains(&t.name) {
                        let mut conn = self.conn(t.name).await?;
                        self.statements += 1;
                        let read = row_columns(t, "", &self.lacks);
                        let asked = serde_json::to_string(units)?;
                        let found = rows(conn.get(), t, t.key, &read, "", &asked).await?;
                        own.insert(t.name, found);
                    }
                    named.extend(own.get(t.name).into_iter().flat_map(HashMap::keys).cloned());
                    continue;
                }
                Units::Values(t, c) => (t, c),
            };
            if self.lacks.any(table.name, column) {
                continue;
            }
            let mut conn = self.conn(table.name).await?;
            let through = self.index(conn.get(), table, column).await?;
            self.statements += 1;
            // Audited: as in `rows`.
            let found: Vec<String> = Sql::dynamic_on(
                sql_id!("etl.organize.list_units_still_named"),
                table.name,
                format!(
                    "SELECT v.value FROM json_each(?) v \
                      WHERE EXISTS (SELECT 1 FROM {} {through} WHERE {} = v.value)",
                    quote_ident(table.name),
                    table.sql(column, "")
                ),
            )
            .query_scalar()
            .bind(serde_json::to_string(units)?)
            .fetch_all(conn.get())
            .await?;
            named.extend(found);
        }
        Ok(named)
    }

    async fn answer(&mut self, asked: Vec<Question>) -> Result<()> {
        type Group = (&'static Table, Vec<Question>);
        let mut groups: BTreeMap<(&str, &str), Group> = BTreeMap::new();
        for q in asked {
            groups
                .entry((q.table.name, q.column))
                .or_insert((q.table, Vec::new()))
                .1
                .push(q);
        }
        for (table, questions) in groups.into_values() {
            let (name, column) = (table.name, questions[0].column);
            if self.lacks.any(name, column) {
                for q in questions {
                    let _ = q.answer.send(Rows::default());
                }
                continue;
            }
            let organized = self.written.contains(&name);
            if !organized && !self.raw_tables.contains(&name) {
                bail!("{name} is read, and the source does not list it, so its changes would go unseen");
            }
            let mut conn = self.conn(name).await?;
            let conn = conn.get();
            let through = self.index(conn, table, column).await?;
            self.statements += 1;
            let read = row_columns(table, "", &self.lacks);
            let asked = each_once(&questions)?;
            let found = rows(conn, table, column, &read, &through, &asked).await?;
            let sizes = found.values().flat_map(|rows| rows.iter());
            self.bytes += sizes.map(Row::size).sum::<usize>();
            for q in questions {
                // A unit that failed on another answer has stopped waiting.
                let _ = q
                    .answer
                    .send(found.get(&q.value).cloned().unwrap_or_default());
            }
        }
        Ok(())
    }

    async fn answer_blobs(&mut self, asked: Vec<(String, BlobAnswer)>) -> Result<()> {
        let hashes: BTreeSet<&str> = asked.iter().map(|(hash, _)| hash.as_str()).collect();
        let hashes: Vec<&str> = hashes.into_iter().collect();
        let held = match self.blobs {
            Some(blobs) if !hashes.is_empty() => {
                self.statements += 1;
                blobs.describe_many(&hashes).await?
            }
            _ => HashMap::new(),
        };
        for (hash, answer) in asked {
            let _ = answer.send(held.get(&hash).cloned());
        }
        Ok(())
    }

    /// How long each file is; whoever asked for one that is not held, or
    /// that is not to be read, is told so.
    async fn sizes_of(&mut self, asked: Vec<(Bytes, FileAnswer)>) -> Result<Vec<Wanted>> {
        let in_store = asked.iter().filter_map(|(file, _)| match file {
            Bytes::InStore(hash) => Some(hash.as_str()),
            Bytes::OnDisk(..) => None,
        });
        let hashes: BTreeSet<&str> = in_store.collect();
        let held = match self.blobs {
            Some(blobs) if !hashes.is_empty() => {
                self.statements += 1;
                blobs.describe_many(&Vec::from_iter(hashes)).await?
            }
            _ => HashMap::new(),
        };
        let mut wanted = Vec::new();
        for (file, answer) in asked {
            let size = match &file {
                Bytes::InStore(hash) => Ok(held.get(hash).map(|blob| blob.byte_len as usize)),
                Bytes::OnDisk(path, _) => match std::fs::metadata(path) {
                    Ok(of) => Ok(Some(of.len() as usize)),
                    Err(e) => Err(format!("read {}: {e}", path.display())),
                },
            };
            match size {
                Ok(Some(size)) => wanted.push(Wanted { file, size, answer }),
                Ok(None) => drop(answer.send(Ok(None))),
                Err(why) => drop(answer.send(Err(why))),
            }
        }
        Ok(wanted)
    }

    /// Hand out as many of `wanted` as may be held at once, and give back
    /// the rest.
    async fn answer_files(&mut self, mut wanted: Vec<Wanted>) -> Result<Vec<Wanted>> {
        if wanted.is_empty() {
            return Ok(wanted);
        }
        let (mut now, mut size): (BTreeSet<&Bytes>, usize) = (BTreeSet::new(), 0);
        for w in &wanted {
            if now.contains(&w.file) {
                continue;
            }
            if !now.is_empty() && size + w.size > self.files_at_once {
                break;
            }
            size += w.size;
            now.insert(&w.file);
        }
        self.bytes += size;
        let mut files: HashMap<Bytes, FileRead> = HashMap::new();
        let mut in_store: Vec<&str> = Vec::new();
        let mut on_disk: Vec<(&PathBuf, &str)> = Vec::new();
        for file in now {
            match file {
                Bytes::InStore(hash) => in_store.push(hash),
                Bytes::OnDisk(path, hash) => on_disk.push((path, hash)),
            }
        }
        if let Some(blobs) = self.blobs.filter(|_| !in_store.is_empty()) {
            self.statements += 1;
            let held = blobs.bytes_of(&in_store).await?;
            let held = held.into_iter();
            files.extend(held.map(|(h, b)| (Bytes::InStore(h), Ok(Some(Arc::new(b))))));
        }
        files.par_extend(on_disk.into_par_iter().map(|(path, hash)| {
            let file = Bytes::OnDisk(path.clone(), hash.to_string());
            (file, read_if_it_is(path, hash))
        }));
        let later = wanted.extract_if(.., |w| !files.contains_key(&w.file));
        let later = later.collect();
        for w in wanted {
            let _ = w.answer.send(files[&w.file].clone());
        }
        Ok(later)
    }

    async fn answer_sums(
        &mut self,
        asked: Vec<(String, oneshot::Sender<DocumentSum>)>,
    ) -> Result<()> {
        if asked.is_empty() {
            return Ok(());
        }
        let documents: BTreeSet<&str> = asked.iter().map(|(d, _)| d.as_str()).collect();
        let documents: Vec<&str> = documents.into_iter().collect();
        self.statements += 1;
        let sums = self.organized.sums_of(&documents).await?;
        for (document, answer) in asked {
            let _ = answer.send(sums.get(&document).cloned().unwrap_or_default());
        }
        Ok(())
    }

    /// The `INDEXED BY` for a read by `column`: refused when there is no
    /// index, since it would scan the table once for every batch.
    async fn index(
        &mut self,
        conn: &mut SqliteConnection,
        table: &'static Table,
        column: &'static str,
    ) -> Result<String> {
        if column == WHOLE {
            return Ok(String::new());
        }
        if let Some(found) = self.indexes.get(&(table.name, column)) {
            return Ok(found.clone());
        }
        let clause = index_clause(conn, table, column).await?;
        self.indexes.insert((table.name, column), clause.clone());
        Ok(clause)
    }
}

/// What the file at `path` holds, if that is what `blake3` is the hash of.
fn read_if_it_is(path: &Path, blake3: &str) -> FileRead {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok((blake3_hex(&bytes) == blake3).then(|| Arc::new(bytes)))
}

/// The `INDEXED BY` for a read of `table` by `column`: its key's own index
/// where that starts with it. A whole-number key is the row's own place and
/// has none, which `NOT INDEXED` says.
pub(crate) async fn index_clause(
    conn: &mut SqliteConnection,
    table: &Table,
    column: &str,
) -> Result<String> {
    if let Some((_, index)) = table.value(column) {
        let index = index.with_context(|| format!("{}'s {column} has no index", table.name))?;
        return Ok(format!("INDEXED BY {}", quote_ident(index)));
    }
    let table = table.name;
    let index: Option<String> = sql!(
        "etl.organize.find_index_starting_with",
        "SELECT l.name FROM pragma_index_list(?1) l \
          WHERE l.partial = 0 \
            AND (SELECT i.name FROM pragma_index_info(l.name) i WHERE i.seqno = 0) = ?2 \
          ORDER BY l.origin = 'pk' DESC, l.name LIMIT 1"
    )
    .query_scalar()
    .bind(table)
    .bind(column)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(name) = index {
        return Ok(format!("INDEXED BY {}", quote_ident(&name)));
    }
    let is_rowid: bool = sql!(
        "etl.organize.check_key_is_the_rowid",
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) \
                         WHERE pk = 1 AND name = ?2 AND upper(type) = 'INTEGER')"
    )
    .query_scalar()
    .bind(table)
    .bind(column)
    .fetch_one(conn)
    .await?;
    match is_rowid {
        true => Ok("NOT INDEXED".to_string()),
        false => {
            bail!("{table} has no index that starts with {column}, so it cannot be read by it")
        }
    }
}

/// The columns of a [`Row`], each as text, behind `prefix`.
pub(crate) fn row_columns(table: &Table, prefix: &str, lacks: &Lacks) -> String {
    let mut out = vec![format!(
        "CAST({} AS TEXT)",
        quote_ident(&format!("{prefix}{}", table.key))
    )];
    for c in table.columns {
        if lacks.column(table.name, c.name) {
            out.push("NULL".to_string());
            continue;
        }
        let name = table.sql(c.name, prefix);
        out.push(match c.holds {
            // One that is not JSON is that row's problem, not the query's:
            // it is handed over as something that will not parse either.
            Holds::Json => format!(
                "CASE WHEN {name} IS NULL OR json_valid({name}, 10) THEN json({name}) \
                 WHEN typeof({name}) = 'text' THEN {name} \
                 ELSE 'not JSON: ' || hex(substr({name}, 1, 100)) END"
            ),
            Holds::Text | Holds::Value(..) => format!("CAST({name} AS TEXT)"),
            // `hex` of a null is an empty text.
            Holds::Blob => format!("CASE WHEN {name} IS NOT NULL THEN hex({name}) END"),
        });
    }
    out.join(", ")
}

/// The [`Row`] whose [`row_columns`] start at column `at`.
pub(crate) fn row_at(table: &'static Table, r: &SqliteRow, at: usize) -> Result<Option<Row>> {
    let Some(key) = r.try_get::<Option<String>, _>(at)? else {
        return Ok(None);
    };
    let values = (1..=table.columns.len())
        .map(|i| {
            let value: Option<String> = r.try_get(at + i)?;
            Ok(value.map(String::into_boxed_str))
        })
        .collect::<Result<_>>()?;
    Ok(Some(Row::new(table, key, values)))
}

/// Hand over each [`Row`] of `found` as it is read: a device's readings
/// are hundreds of thousands, and sqlx's own form of a row is larger than
/// this one.
pub(crate) async fn each_row(
    table: &'static Table,
    mut found: BoxStream<'_, Result<SqliteRow, sqlx::Error>>,
    mut take: impl FnMut(Row),
) -> Result<()> {
    let context = || format!("read rows of {}", table.name);
    while let Some(r) = found.try_next().await.with_context(context)? {
        if let Some(row) = row_at(table, &r, 0)? {
            take(row);
        }
    }
    Ok(())
}

/// What was asked for, each once, in the order the units are in, which is
/// that of a raw table's rows.
fn each_once(questions: &[Question]) -> Result<String> {
    let mut seen = HashSet::new();
    let values = questions.iter().map(|q| q.value.as_str());
    let values: Vec<&str> = values.filter(|v| seen.insert(*v)).collect();
    Ok(serde_json::to_string(&values)?)
}

/// The columns `table` is stored in the order of, where its key names one
/// row and no more.
pub(crate) async fn order_of_units(
    conn: &mut SqliteConnection,
    table: &Table,
) -> Result<Option<String>> {
    let names_one: bool = sql!(
        "etl.organize.check_key_is_unique",
        "SELECT (SELECT group_concat(name) FROM pragma_table_info(?1) WHERE pk > 0) = ?2 \
             OR EXISTS (SELECT 1 FROM pragma_index_list(?1) l \
                         WHERE l.\"unique\" = 1 AND l.partial = 0 \
                           AND (SELECT group_concat(name) FROM pragma_index_info(l.name)) = ?2)"
    )
    .query_scalar()
    .bind(table.name)
    .bind(table.key)
    .fetch_one(&mut *conn)
    .await?;
    Ok(match names_one {
        true => Some(key_of(conn, table.name).await?),
        false => None,
    })
}

/// Those of `units` that are among the rows of `table` from the first of
/// them on, as many as there are units, by key. Units are taken in the
/// order the table is stored in, so where all are owed that is every one,
/// read as one run and not each looked for.
async fn run_of(
    conn: &mut SqliteConnection,
    table: &'static Table,
    order: &str,
    read: &str,
    through: &str,
    units: &[String],
) -> Result<HashMap<String, Rows>> {
    let (name, key) = (quote_ident(table.name), quote_ident(table.key));
    // Without the `+` SQLite seeks by the first column alone, and walks a
    // transcript from its start to the row (docs/dev/doltlite.md).
    let first_of: Vec<String> = order.split(", ").map(|c| format!("+{c}")).collect();
    let first_of = first_of.join(", ");
    let leads = order.split(", ").next().unwrap_or(order).trim_matches('"');
    let stored = match order {
        "rowid" => "NOT INDEXED".to_string(),
        _ => index_clause(conn, table, leads).await?,
    };
    // Audited: as in `rows`.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.read_run_of_rows"),
        table.name,
        format!(
            "SELECT {read} FROM {name} {stored} \
              WHERE ({order}) >= (SELECT {first_of} FROM {name} {through} WHERE {key} = ?1) \
              ORDER BY {order} LIMIT ?2"
        ),
    );
    let first = units.first();
    let found = sql.query().bind(first).bind(units.len() as i64);
    let asked: HashSet<&str> = units.iter().map(String::as_str).collect();
    let mut out = HashMap::new();
    each_row(table, found.fetch(conn), |row| {
        if asked.contains(row.key()) {
            out.insert(row.key().to_string(), Arc::new(vec![row]));
        }
    })
    .await?;
    Ok(out)
}

/// Every row of `table` in the raw store `raw`, by what its `column` holds:
/// for whoever reads one whole, outside a run.
pub async fn rows_by(
    raw: &SqlitePool,
    table: &'static Table,
    column: &str,
) -> Result<HashMap<String, Vec<Row>>> {
    let conn = &mut *raw.acquire().await?;
    let read = row_columns(table, "", &Lacks::default());
    let all = rows(conn, table, WHOLE, &read, "", "").await?;
    let mut out: HashMap<String, Vec<Row>> = HashMap::new();
    for row in all.into_values().flat_map(Arc::unwrap_or_clone) {
        let by = row.by(column).unwrap_or_default().to_string();
        out.entry(by).or_default().push(row);
    }
    Ok(out)
}

/// The rows of `table` in the raw store `raw` whose `column`, which an index
/// starts with, is one of `values`, in the order [`Reader::list`] gives them:
/// for whoever reads some, outside a run.
pub async fn rows_of(
    raw: &SqlitePool,
    table: &'static Table,
    column: &'static str,
    values: &[String],
) -> Result<Vec<Row>> {
    let conn = &mut *raw.acquire().await?;
    let through = index_clause(conn, table, column).await?;
    let read = row_columns(table, "", &Lacks::default());
    let asked = serde_json::to_string(values)?;
    let found = rows(conn, table, column, &read, &through, &asked).await?;
    let found = found.into_values().map(Arc::unwrap_or_clone);
    let mut found: Vec<Row> = found.flatten().collect();
    found.sort_by(|a, b| a.held.cmp(&b.held));
    Ok(found)
}

/// Each distinct value of `column`, which an index starts with, in `table`.
pub async fn values_of(
    raw: &SqlitePool,
    table: &'static Table,
    column: &'static str,
) -> Result<Vec<String>> {
    let conn = &mut *raw.acquire().await?;
    let through = index_clause(conn, table, column).await?;
    // Audited: as in `rows`.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.list_values_of"),
        table.name,
        format!(
            "SELECT DISTINCT CAST({0} AS TEXT) FROM {1} {through} WHERE {0} IS NOT NULL",
            table.sql(column, ""),
            quote_ident(table.name)
        ),
    );
    Ok(sql.query_scalar().fetch_all(conn).await?)
}

/// The rows of `table` whose `column` is one of `asked`, a JSON array, by
/// which.
async fn rows(
    conn: &mut SqliteConnection,
    table: &'static Table,
    column: &'static str,
    read: &str,
    through: &str,
    asked: &str,
) -> Result<HashMap<String, Rows>> {
    let name = quote_ident(table.name);
    let from = match column {
        WHOLE => name,
        c => format!(
            "(SELECT value AS organize_asked FROM json_each(?)) \
             CROSS JOIN {name} {through} ON {} = organize_asked",
            table.sql(c, "")
        ),
    };
    // Audited: every name is one a `Table` constant or the store's own
    // schema gives, quoted; the values are bound.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.read_rows"),
        table.name,
        format!("SELECT {read} FROM {from}"),
    );
    let mut query = sql.query();
    if column != WHOLE {
        query = query.bind(asked);
    }
    let mut out: HashMap<String, Vec<Row>> = HashMap::new();
    each_row(table, query.fetch(conn), |row| {
        let by = match column {
            WHOLE => "",
            c => row.by(c).unwrap_or_default(),
        };
        match out.get_mut(by) {
            Some(rows) => rows.push(row),
            None => drop(out.insert(by.to_string(), vec![row])),
        }
    })
    .await?;
    let sorted = out.into_iter().map(|(by, mut rows)| {
        rows.sort_by(|a, b| a.held.cmp(&b.held));
        (by, Arc::new(rows))
    });
    Ok(sorted.collect())
}
