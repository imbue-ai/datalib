//! What a function reads through. A question is queued, and [`Batch`]
//! answers every unit's questions of one shape with one statement, so
//! code written for one unit runs as a bulk query. Every question is
//! recorded, answered or not.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use datalib_etl::blob_cas::{BlobCas, Described};
use datalib_etl::doltlite_raw::quote_ident;
use datalib_etl::run_problems::catching_panics;
use datalib_etl_render::grid_index::{WriteLock, WriteLockGuard};
use datalib_etl_render::processor::Unparsed;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_sql::{sql, sql_id, Sql};
use futures::channel::oneshot;
use serde_json::Value;
use sqlx::{Row as _, SqliteConnection, SqlitePool};

use crate::table::{Holds, Row, Table};
use crate::{Organize, Output, Units};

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

/// What a unit is recorded to have read that asked for bytes the blob
/// store had lost: no raw row changes when they come back.
pub(crate) const LOST_BLOB: (&str, &str) = ("#lost_blob", "blake3");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Shape {
    Rows,
    /// The least and the greatest of a column among them.
    Ends(&'static str),
    Any,
}

#[derive(Debug, Clone)]
enum Answer {
    Rows(Arc<Vec<Row>>),
    Ends(Option<Ends>),
    Any(bool),
}

/// The least and the greatest value of a column over the rows asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ends {
    pub first: String,
    pub last: String,
}

struct Question {
    table: &'static Table,
    column: &'static str,
    shape: Shape,
    value: String,
    answer: oneshot::Sender<Answer>,
}

type Queue = Arc<Mutex<Vec<Question>>>;
type BlobQueue = Arc<Mutex<Vec<(String, oneshot::Sender<Option<Described>>)>>>;

/// Answers for one unit, and records what it asked and what it found
/// wrong.
pub struct Reader {
    source_id: Arc<str>,
    queue: Queue,
    blobs: BlobQueue,
    problems: Mutex<Vec<ProblemRow>>,
    /// What the unit is named by, which is never recorded.
    own: Arc<Vec<Units>>,
    unit: String,
    /// The helper tables this function may read.
    earlier: Arc<Vec<&'static str>>,
    later: Arc<Vec<&'static str>>,
    reads: Arc<Mutex<BTreeSet<Read>>>,
}

impl Reader {
    /// The row `key` names, or none; a row that comes to be is noticed.
    pub async fn get(&self, table: &'static Table, key: &str) -> Result<Option<Row>> {
        Ok(self.list(table, table.key, key).await?.into_iter().next())
    }

    /// Every row whose `column` is `value`, by key. The table must have an
    /// index that starts with the column.
    pub async fn list(
        &self,
        table: &'static Table,
        column: &'static str,
        value: &str,
    ) -> Result<Vec<Row>> {
        match self.ask(table, column, Shape::Rows, value).await? {
            Answer::Rows(rows) => Ok(rows.to_vec()),
            other => bail!("asked {} for rows, got {other:?}", table.name),
        }
    }

    /// The first and last `of` among the rows whose `column` is `value`,
    /// without reading the rows between: what a long chat's own node needs
    /// of its messages.
    pub async fn ends(
        &self,
        table: &'static Table,
        column: &'static str,
        value: &str,
        of: &'static str,
    ) -> Result<Option<Ends>> {
        match self.ask(table, column, Shape::Ends(of), value).await? {
            Answer::Ends(ends) => Ok(ends),
            other => bail!("asked {} for its ends, got {other:?}", table.name),
        }
    }

    /// Every row, by key: for a table that stays small.
    pub async fn whole(&self, table: &'static Table) -> Result<Vec<Row>> {
        match self.ask(table, WHOLE, Shape::Rows, "").await? {
            Answer::Rows(rows) => Ok(rows.to_vec()),
            other => bail!("asked {} for rows, got {other:?}", table.name),
        }
    }

    pub async fn holds_any(&self, table: &'static Table) -> Result<bool> {
        match self.ask(table, WHOLE, Shape::Any, "").await? {
            Answer::Any(any) => Ok(any),
            other => bail!("asked {} whether it is empty, got {other:?}", table.name),
        }
    }

    /// What the blob store holds under `blake3`, a hash a row it read
    /// names. One it has lost is recorded, since it may come back; one it
    /// holds does not change.
    pub async fn blob(&self, blake3: &str) -> Result<Option<Described>> {
        let blob = self.ask_blob(blake3).await;
        let blob = blob.context("the batch ended before it answered")?;
        self.record_lost(blake3, &blob);
        Ok(blob)
    }

    fn record_lost(&self, blake3: &str, blob: &Option<Described>) {
        if blob.is_none() {
            self.reads.lock().expect("reads").insert(Read {
                table: LOST_BLOB.0,
                column: LOST_BLOB.1,
                value: blake3.to_string(),
            });
        }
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
                unparsed.iter().for_each(|u| self.report_unparsed(u));
                return done;
            }
            drop(done);
            let mut asked = Vec::with_capacity(wanted.len());
            for ((name, key), table) in wanted {
                let answer = self.question(table, table.key, Shape::Rows, &key)?;
                asked.push(((name, key), answer));
            }
            let blobs: Vec<_> = blobs.into_iter().map(|b| (self.ask_blob(&b), b)).collect();
            for (which, answer) in asked {
                let row = match answer.await.context("the batch ended")? {
                    Answer::Rows(rows) => rows.first().cloned(),
                    other => bail!("asked {} for a row, got {other:?}", which.0),
                };
                known.rows.insert(which, row);
            }
            for (answer, blake3) in blobs {
                let blob = answer.await.context("the batch ended")?;
                self.record_lost(&blake3, &blob);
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
                self.report_unparsed(&Unparsed::new(row.table.name, &row.key, text));
                None
            }
        }
    }

    /// Something this unit could not do with a raw row. Two units may find
    /// the same: it stands until neither does.
    pub fn report(&self, problem: ProblemRow) {
        self.problems.lock().expect("problems").push(problem);
    }

    fn report_unparsed(&self, unparsed: &Unparsed) {
        self.report(ProblemRow::new(
            &self.source_id,
            Stage::Parse,
            Scope::Entity(&unparsed.entity_id()),
            None,
            Severity::Error,
            Problem::record(Reason::Undeserializable, &unparsed.sample),
        ));
    }

    async fn ask(
        &self,
        table: &'static Table,
        column: &'static str,
        shape: Shape,
        value: &str,
    ) -> Result<Answer> {
        self.question(table, column, shape, value)?
            .await
            .context("the batch ended before it answered")
    }

    fn question(
        &self,
        table: &'static Table,
        column: &'static str,
        shape: Shape,
        value: &str,
    ) -> Result<oneshot::Receiver<Answer>> {
        if self.later.contains(&table.name) && !self.earlier.contains(&table.name) {
            bail!(
                "{} is written by this function or a later one, so it is not finished yet",
                table.name
            );
        }
        let of = match shape {
            Shape::Ends(of) => Some(of),
            Shape::Rows | Shape::Any => None,
        };
        for c in [Some(column), of].into_iter().flatten() {
            if c != WHOLE && c != table.key && table.position(c).is_none() {
                bail!(
                    "{} declares no column {c}, so a change to it would go unseen",
                    table.name
                );
            }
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
            shape,
            value: value.to_string(),
            answer,
        });
        Ok(answered)
    }

    fn is_own(&self, table: &Table, column: &str, value: &str) -> bool {
        value == self.unit
            && self.own.iter().any(|u| match u {
                Units::Rows(t) => t.name == table.name && column == table.key,
                Units::Values(t, c) => t.name == table.name && column == *c,
                Units::One(_) => false,
            })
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
    unparsed: Mutex<Vec<Unparsed>>,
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

    /// [`Reader::blob`]; none also while it is still to be asked for.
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
                    let unparsed = Unparsed::new(table.name, key, text);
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
    pub organized: &'a WriteLock,
    /// Every table some function of the source writes.
    pub written: Vec<&'static str>,
    /// Every raw table whose changes are followed.
    pub raw_tables: Vec<&'static str>,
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
            true => Conn::Organized(self.organized.acquire().await?),
            false => Conn::Raw(self.raw.acquire().await?),
        })
    }

    /// Build `units` at once: every one runs until it waits, their
    /// questions are answered together, and they run on. One its function's
    /// sources no longer name has come to nothing and read nothing: `build`
    /// is not asked, and what it wrote and read before goes.
    pub async fn build(
        &mut self,
        function: &dyn Organize,
        earlier: &Arc<Vec<&'static str>>,
        units: Vec<String>,
    ) -> Result<Vec<Built>> {
        let named = self.named(function, &units).await?;
        let (units, gone): (Vec<String>, Vec<String>) =
            units.into_iter().partition(|u| named.contains(u));
        let (queue, blobs) = (Queue::default(), BlobQueue::default());
        let later = Arc::new(self.written.clone());
        let own = Arc::new(function.units());
        let readers: Vec<Reader> = units
            .into_iter()
            .map(|unit| Reader {
                source_id: self.source_id.clone(),
                queue: queue.clone(),
                blobs: blobs.clone(),
                problems: Mutex::default(),
                own: own.clone(),
                unit,
                earlier: earlier.clone(),
                later: later.clone(),
                reads: Arc::default(),
            })
            .collect();
        let mut running: Vec<_> = readers
            .iter()
            .map(|r| Some(function.build(&r.unit, r)))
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
            if asked.is_empty() && blobs.is_empty() {
                bail!(
                    "{waiting} units of {} wait on something that is not the reader",
                    function.name()
                );
            }
            self.answer(asked).await?;
            self.answer_blobs(blobs).await?;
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
    async fn named(
        &mut self,
        function: &dyn Organize,
        units: &[String],
    ) -> Result<BTreeSet<String>> {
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
        type Key = (&'static str, &'static str, Shape);
        let mut groups: BTreeMap<Key, (&'static Table, Vec<Question>)> = BTreeMap::new();
        for q in asked {
            groups
                .entry((q.table.name, q.column, q.shape))
                .or_insert((q.table, Vec::new()))
                .1
                .push(q);
        }
        for ((name, column, shape), (table, questions)) in groups {
            let organized = self.written.contains(&name);
            if !organized && !self.raw_tables.contains(&name) {
                bail!("{name} is read, and the source does not list it, so its changes would go unseen");
            }
            let mut conn = self.conn(name).await?;
            let conn = conn.get();
            let through = self.index(conn, table, column).await?;
            self.statements += 1;
            let answers = match shape {
                Shape::Any => vec![(String::new(), Answer::Any(any(conn, table).await?))]
                    .into_iter()
                    .collect(),
                Shape::Ends(of) => ends(conn, table, column, &through, of, &questions)
                    .await?
                    .into_iter()
                    .map(|(v, e)| (v, Answer::Ends(Some(e))))
                    .collect(),
                Shape::Rows => {
                    let found = rows(conn, table, column, &through, &questions).await?;
                    self.bytes += found.values().flatten().map(Row::bytes).sum::<usize>();
                    found
                        .into_iter()
                        .map(|(v, rows)| (v, Answer::Rows(Arc::new(rows))))
                        .collect::<HashMap<_, _>>()
                }
            };
            for q in questions {
                let answer = answers.get(&q.value).cloned().unwrap_or(match shape {
                    Shape::Rows => Answer::Rows(Arc::default()),
                    Shape::Ends(_) => Answer::Ends(None),
                    Shape::Any => Answer::Any(false),
                });
                // A unit that failed on another answer has stopped waiting.
                let _ = q.answer.send(answer);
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

async fn index_clause(conn: &mut SqliteConnection, table: &str, column: &str) -> Result<String> {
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
pub(crate) fn row_columns(table: &Table, prefix: &str) -> String {
    let mut out = vec![format!(
        "CAST({} AS TEXT)",
        quote_ident(&format!("{prefix}{}", table.key))
    )];
    for c in table.columns {
        let name = quote_ident(&format!("{prefix}{}", c.name));
        out.push(match c.holds {
            // One that is not JSON is that row's problem, not the query's:
            // it is handed over as something that will not parse either.
            Holds::Json => format!(
                "CASE WHEN {name} IS NULL OR json_valid({name}, 10) THEN json({name}) \
                 WHEN typeof({name}) = 'text' THEN {name} \
                 ELSE 'not JSON: ' || hex(substr({name}, 1, 100)) END"
            ),
            Holds::Text | Holds::Integer => format!("CAST({name} AS TEXT)"),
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
        .map(|i| r.try_get(at + i))
        .collect::<Result<_, _>>()?;
    Ok(Some(Row { table, key, values }))
}

fn asked(questions: &[Question]) -> Result<String> {
    let values: BTreeSet<&str> = questions.iter().map(|q| q.value.as_str()).collect();
    Ok(serde_json::to_string(&values)?)
}

async fn rows(
    conn: &mut SqliteConnection,
    table: &'static Table,
    column: &'static str,
    through: &str,
    questions: &[Question],
) -> Result<HashMap<String, Vec<Row>>> {
    let which = match column {
        WHOLE => String::new(),
        c => format!(
            "{through} WHERE {} IN (SELECT value FROM json_each(?))",
            quote_ident(c)
        ),
    };
    // Audited: every name is one a `Table` constant or the store's own
    // schema gives, quoted; the values are bound.
    let sql = Sql::dynamic_on(
        sql_id!("etl.organize.read_rows"),
        table.name,
        format!(
            "SELECT {} FROM {} {which}",
            row_columns(table, ""),
            quote_ident(table.name)
        ),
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
        rows.sort_by(|a, b| a.key.cmp(&b.key));
    }
    Ok(out)
}

async fn ends(
    conn: &mut SqliteConnection,
    table: &'static Table,
    column: &'static str,
    through: &str,
    of: &'static str,
    questions: &[Question],
) -> Result<HashMap<String, Ends>> {
    let end = |f: &str| {
        format!(
            "(SELECT CAST({f}({}) AS TEXT) FROM {} {through} WHERE {} = v.value)",
            quote_ident(of),
            quote_ident(table.name),
            quote_ident(column)
        )
    };
    // Audited: as in `rows`.
    let found: Vec<(String, Option<String>, Option<String>)> = Sql::dynamic_on(
        sql_id!("etl.organize.read_ends"),
        table.name,
        format!(
            "SELECT v.value, {}, {} FROM json_each(?) v",
            end("min"),
            end("max")
        ),
    )
    .query_as()
    .bind(asked(questions)?)
    .fetch_all(conn)
    .await
    .with_context(|| format!("read the ends of {} by {column}", table.name))?;
    Ok(found
        .into_iter()
        .filter_map(|(v, first, last)| {
            Some((
                v,
                Ends {
                    first: first?,
                    last: last?,
                },
            ))
        })
        .collect())
}

async fn any(conn: &mut SqliteConnection, table: &'static Table) -> Result<bool> {
    // Audited: the name is a `Table` constant's, quoted.
    Ok(Sql::dynamic_on(
        sql_id!("etl.organize.check_any_row"),
        table.name,
        format!("SELECT EXISTS (SELECT 1 FROM {})", quote_ident(table.name)),
    )
    .query_scalar()
    .fetch_one(conn)
    .await?)
}
