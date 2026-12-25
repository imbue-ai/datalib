//! What a function reads through. A question is queued, and [`Batch`]
//! answers every unit's questions of one shape with one statement, so
//! code written for one unit runs as a bulk query. Every question but
//! one for the rows that name the unit is recorded, answered or not.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use datalib_etl::blob_cas::{BlobCas, Described};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl::run_problems::catching_panics;
use datalib_etl_render::grid_index::WriteLockGuard;
use datalib_etl_render::indexed_markdown::{DocumentSum, IndexedMarkdownStore};
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_sql::{sql, sql_id, Sql};
use futures::channel::oneshot;
use serde_json::Value;
use sqlx::{Row as _, SqliteConnection, SqlitePool};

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

type Queue = Arc<Mutex<Vec<Question>>>;
type BlobQueue = Arc<Mutex<Vec<(String, oneshot::Sender<Option<Described>>)>>>;
type FileAnswer = oneshot::Sender<Option<Arc<Vec<u8>>>>;
type FileQueue = Arc<Mutex<Vec<(String, FileAnswer)>>>;
/// What the units of a batch have made of a row, by what it is made into
/// and the row's table and key.
type Made = Arc<Mutex<HashMap<(TypeId, &'static str, String), Arc<dyn Any + Send + Sync>>>>;
type SumQueue = Arc<Mutex<Vec<(String, oneshot::Sender<DocumentSum>)>>>;

/// Answers for one unit, and records what it asked and what it found
/// wrong.
pub struct Reader {
    source_id: Arc<str>,
    queue: Queue,
    blobs: BlobQueue,
    files: FileQueue,
    sums: SumQueue,
    made: Made,
    problems: Mutex<Vec<ProblemRow>>,
    /// What the unit is named by, which is never recorded.
    own: &'static Function,
    unit: String,
    /// The helper tables this function may read.
    earlier: Arc<Vec<&'static str>>,
    written: Arc<Vec<&'static str>>,
    reads: Arc<Mutex<BTreeSet<Read>>>,
}

impl Reader {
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
        self.sums.lock().expect("sums").push(asked);
        answered.await.context("the batch ended before it answered")
    }

    /// The bytes the blob store holds under `blake3`, a hash a row it read
    /// names. A batch is handed no more of them at once than its limit, so
    /// ask last: a unit that waits for something else still holds its own.
    pub async fn bytes(&self, blake3: &str) -> Result<Option<Arc<Vec<u8>>>> {
        let (answer, answered) = oneshot::channel();
        let asked = (blake3.to_string(), answer);
        self.files.lock().expect("files").push(asked);
        answered.await.context("the batch ended before it answered")
    }

    fn ask_blob(&self, blake3: &str) -> oneshot::Receiver<Option<Described>> {
        let (answer, answered) = oneshot::channel();
        let asked = (blake3.to_string(), answer);
        self.blobs.lock().expect("blobs").push(asked);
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
                self.report_unread(row.table, &row.key, text);
                None
            }
        }
    }

    /// What `make` makes of `row`, made once for all the units of a batch
    /// that ask: for a row that many units each take a part of. Whatever
    /// else it is made from, each of them reads for itself, so that it is
    /// recorded; what `make` reports is the first one's.
    pub fn once<T: Send + Sync + 'static>(&self, row: &Row, make: impl FnOnce() -> T) -> Arc<T> {
        let which = (TypeId::of::<T>(), row.table.name, row.key.clone());
        let held = self.made.lock().expect("made").get(&which).cloned();
        let made = held.unwrap_or_else(|| {
            let made: Arc<dyn Any + Send + Sync> = Arc::new(make());
            let mut all = self.made.lock().expect("made");
            all.insert(which, made.clone());
            made
        });
        made.downcast().expect("it is held by its type")
    }

    /// Something this unit could not do with a raw row. Two units may find
    /// the same: it stands until neither does.
    pub fn report(&self, problem: ProblemRow) {
        self.problems.lock().expect("problems").push(problem);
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
        let problem = self.about_row(table, key, Severity::Error, what);
        let mut found = self.problems.lock().expect("problems");
        // A unit that reads the row twice has found one thing wrong.
        if !found.contains(&problem) {
            found.push(problem);
        }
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
        if !self.is_own(table, column, value) {
            self.reads.lock().expect("reads").insert(Read {
                table: table.name,
                column,
                value: value.to_string(),
            });
        }
        self.queue.lock().expect("queue").push(Question {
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
        let of = |row: Row| ((row.table.name, row.key.clone()), Some(row));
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
    hash: String,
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

    /// Build `units` at once: every one runs until it waits, their
    /// questions are answered together, and they run on. One its function's
    /// sources no longer name has come to nothing and read nothing: `build`
    /// is not asked, and what it wrote and read before goes.
    pub async fn build(
        &mut self,
        source: &dyn Source,
        function: &'static Function,
        earlier: &Arc<Vec<&'static str>>,
        units: Vec<String>,
    ) -> Result<Vec<Built>> {
        let named = self.named(function, &units).await?;
        let (units, gone): (Vec<String>, Vec<String>) =
            units.into_iter().partition(|u| named.contains(u));
        let (queue, blobs) = (Queue::default(), BlobQueue::default());
        let (files, mut files_wanted) = (FileQueue::default(), Vec::new());
        let (sums, made) = (SumQueue::default(), Made::default());
        let written = Arc::new(self.written.clone());
        let readers: Vec<Reader> = units
            .into_iter()
            .map(|unit| Reader {
                source_id: self.source_id.clone(),
                queue: queue.clone(),
                blobs: blobs.clone(),
                files: files.clone(),
                sums: sums.clone(),
                made: made.clone(),
                problems: Mutex::default(),
                own: function,
                unit,
                earlier: earlier.clone(),
                written: written.clone(),
                reads: Arc::default(),
            })
            .collect();
        let mut running: Vec<_> = readers
            .iter()
            .map(|r| Some(source.build(function.name, &r.unit, r)))
            .collect();
        let mut outcomes: Vec<Option<Result<Output>>> = readers.iter().map(|_| None).collect();
        let waker = futures::task::noop_waker();
        loop {
            let mut waiting = 0;
            for (slot, outcome) in running.iter_mut().zip(&mut outcomes) {
                let Some(build) = slot else { continue };
                let mut cx = std::task::Context::from_waker(&waker);
                // A panic is that unit's failure and no other's.
                let polled = catching_panics(|| Ok(build.as_mut().poll(&mut cx)));
                let done = match polled {
                    Ok(std::task::Poll::Pending) => {
                        waiting += 1;
                        continue;
                    }
                    Ok(std::task::Poll::Ready(done)) => done,
                    Err(panicked) => Err(panicked),
                };
                *outcome = Some(done);
                *slot = None;
            }
            if waiting == 0 {
                break;
            }
            let asked = std::mem::take(&mut *queue.lock().expect("queue"));
            let blobs = std::mem::take(&mut *blobs.lock().expect("blobs"));
            let sums = std::mem::take(&mut *sums.lock().expect("sums"));
            let files = std::mem::take(&mut *files.lock().expect("files"));
            let lookups = asked.len() + blobs.len() + sums.len();
            if lookups + files.len() + files_wanted.len() == 0 {
                bail!(
                    "{waiting} units of {} wait on something that is not the reader",
                    function.name
                );
            }
            self.answer(asked).await?;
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
            reads: std::mem::take(&mut *r.reads.lock().expect("reads")),
            problems: r.problems.into_inner().expect("problems"),
        });
        Ok(built.chain(gone).collect())
    }

    /// Those of `units` that `function`'s sources name now.
    async fn named(&mut self, function: &Function, units: &[String]) -> Result<BTreeSet<String>> {
        let mut named = BTreeSet::new();
        for source in function.units() {
            let (table, column) = match source {
                Units::One(unit) => {
                    named.insert(unit.to_string());
                    continue;
                }
                Units::Rows(t) => (t, t.key),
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
                    quote_ident(column)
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
            let mut found = rows(conn, table, column, &read, &through, &questions).await?;
            self.bytes += found.values().flatten().map(Row::size).sum::<usize>();
            let mut answers: HashMap<String, Rows> = HashMap::new();
            for q in questions {
                let rows = answers
                    .entry(q.value)
                    .or_insert_with_key(|value| Arc::new(found.remove(value).unwrap_or_default()));
                // A unit that failed on another answer has stopped waiting.
                let _ = q.answer.send(rows.clone());
            }
        }
        Ok(())
    }

    async fn answer_blobs(
        &mut self,
        asked: Vec<(String, oneshot::Sender<Option<Described>>)>,
    ) -> Result<()> {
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

    /// How long each file is; whoever asked for one that is not held is
    /// told so.
    async fn sizes_of(&mut self, asked: Vec<(String, FileAnswer)>) -> Result<Vec<Wanted>> {
        let hashes: BTreeSet<&str> = asked.iter().map(|(hash, _)| hash.as_str()).collect();
        let held = match self.blobs {
            Some(blobs) if !hashes.is_empty() => {
                self.statements += 1;
                blobs.describe_many(&Vec::from_iter(hashes)).await?
            }
            _ => HashMap::new(),
        };
        let mut wanted = Vec::new();
        for (hash, answer) in asked {
            match held.get(&hash) {
                Some(blob) => wanted.push(Wanted {
                    size: blob.byte_len as usize,
                    hash,
                    answer,
                }),
                None => drop(answer.send(None)),
            }
        }
        Ok(wanted)
    }

    /// Hand out as many of `wanted` as may be held at once, and give back
    /// the rest.
    async fn answer_files(&mut self, mut wanted: Vec<Wanted>) -> Result<Vec<Wanted>> {
        let Some(blobs) = self.blobs.filter(|_| !wanted.is_empty()) else {
            return Ok(wanted);
        };
        let (mut now, mut size): (BTreeSet<&str>, usize) = (BTreeSet::new(), 0);
        for w in &wanted {
            if now.contains(w.hash.as_str()) {
                continue;
            }
            if !now.is_empty() && size + w.size > self.files_at_once {
                break;
            }
            size += w.size;
            now.insert(&w.hash);
        }
        self.statements += 1;
        let files = blobs.bytes_of(&Vec::from_iter(now)).await?;
        let files: HashMap<String, Arc<Vec<u8>>> =
            files.into_iter().map(|(h, b)| (h, Arc::new(b))).collect();
        let answered = |w: &mut Wanted| files.contains_key(&w.hash);
        let later = wanted.extract_if(.., |w| !answered(w)).collect();
        for w in wanted {
            let _ = w.answer.send(files.get(&w.hash).cloned());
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
        let clause = index_clause(conn, table.name, column).await?;
        self.indexes.insert((table.name, column), clause.clone());
        Ok(clause)
    }
}

/// The `INDEXED BY` for a read of `table` by `column`, empty where that
/// leads its key.
pub(crate) async fn index_clause(
    conn: &mut SqliteConnection,
    table: &str,
    column: &str,
) -> Result<String> {
    let leads_key: bool = sql!(
        "etl.organize.check_key_starts_with",
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE pk = 1 AND name = ?2)"
    )
    .query_scalar()
    .bind(table)
    .bind(column)
    .fetch_one(&mut *conn)
    .await?;
    if leads_key {
        return Ok(String::new());
    }
    let index: Option<String> = sql!(
        "etl.organize.find_index_starting_with",
        "SELECT l.name FROM pragma_index_list(?1) l \
          WHERE l.partial = 0 \
            AND (SELECT i.name FROM pragma_index_info(l.name) i WHERE i.seqno = 0) = ?2 \
          ORDER BY l.name LIMIT 1"
    )
    .query_scalar()
    .bind(table)
    .bind(column)
    .fetch_optional(conn)
    .await?;
    match index {
        Some(name) => Ok(format!("INDEXED BY {}", quote_ident(&name))),
        None => bail!("{table} has no index that starts with {column}, so it cannot be read by it"),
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
        let name = quote_ident(&format!("{prefix}{}", c.name));
        out.push(match c.holds {
            // One that is not JSON is that row's problem, not the query's:
            // it is handed over as something that will not parse either.
            Holds::Json => format!(
                "CASE WHEN {name} IS NULL OR json_valid({name}, 10) THEN json({name}) \
                 WHEN typeof({name}) = 'text' THEN {name} \
                 ELSE 'not JSON: ' || hex(substr({name}, 1, 100)) END"
            ),
            Holds::Text => format!("CAST({name} AS TEXT)"),
            // `hex` of a null is an empty text.
            Holds::Blob => format!("CASE WHEN {name} IS NOT NULL THEN hex({name}) END"),
        });
    }
    out.join(", ")
}

/// The [`Row`] whose [`row_columns`] start at column `at`.
pub(crate) fn row_at(
    table: &'static Table,
    r: &sqlx::sqlite::SqliteRow,
    at: usize,
) -> Result<Option<Row>> {
    let Some(key) = r.try_get::<Option<String>, _>(at)? else {
        return Ok(None);
    };
    let values = (1..=table.columns.len())
        .map(|i| Ok(r.try_get::<Option<String>, _>(at + i)?.map(Arc::from)))
        .collect::<Result<_>>()?;
    Ok(Some(Row { table, key, values }))
}

/// What was asked for, each once, in the order the units are in, which is
/// that of a raw table's rows.
fn asked(questions: &[Question]) -> Result<String> {
    let mut seen = HashSet::new();
    let values = questions.iter().map(|q| q.value.as_str());
    let values: Vec<&str> = values.filter(|v| seen.insert(*v)).collect();
    Ok(serde_json::to_string(&values)?)
}

async fn rows(
    conn: &mut SqliteConnection,
    table: &'static Table,
    column: &'static str,
    read: &str,
    through: &str,
    questions: &[Question],
) -> Result<HashMap<String, Vec<Row>>> {
    let name = quote_ident(table.name);
    let from = match column {
        WHOLE => name,
        c => format!(
            "(SELECT value AS organize_asked FROM json_each(?)) \
             CROSS JOIN {name} {through} ON {} = organize_asked",
            quote_ident(c)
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
        query = query.bind(asked(questions)?);
    }
    let found = query
        .fetch_all(conn)
        .await
        .with_context(|| format!("read {} by {column}", table.name))?;
    let mut out: HashMap<String, Vec<Row>> = HashMap::new();
    for r in &found {
        let Some(row) = row_at(table, r, 0)? else {
            continue;
        };
        let by = match column {
            WHOLE => String::new(),
            c => row.by(c).unwrap_or_default().to_string(),
        };
        out.entry(by).or_default().push(row);
    }
    for rows in out.values_mut() {
        // By what they hold too, where the key names several.
        rows.sort_by(|a, b| (&a.key, &a.values).cmp(&(&b.key, &b.values)));
    }
    Ok(out)
}
