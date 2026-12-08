//! A step's problems, kept in `problems.sqlite` in the step's own folder:
//! the same `problems` table every store carries (`ProblemRow`), and the
//! rules that clear it at the end of a run. A step writes the file itself
//! through [`StepFile`], or sends `problem` and `covered` lines and the
//! runner writes it through the same type (`docs/dev/step_protocol.md`
//! §"Problems: what you could not do").

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_problems::{Problem, ProblemRow, Scope, ScopeKind, Stage};
use datalib_sql::{sql, sql_id, Sql};
use datalib_step_protocol::Covered;
use datalib_table::BulkUpsertable as _;
use datalib_time::StoredStamp;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

pub const FILE_NAME: &str = "problems.sqlite";

/// The runner's own problems file in a step's folder: what it saw the
/// step's process try that its sandbox refused. The runner is its one
/// writer and never clears it; a person mutes what they have seen.
pub const SANDBOX_FILE_NAME: &str = "sandbox.sqlite";

pub fn file_of(data_root: &Path, step_id: &str) -> PathBuf {
    data_root.join(step_id).join(FILE_NAME)
}

/// The row a `problem` line describes, in the source `source_id`.
pub fn row_of(found: datalib_step_protocol::Problem, source_id: &str) -> ProblemRow {
    let scope = match found.scope_kind {
        ScopeKind::Markdown => Scope::Markdown(&found.scope_key),
        ScopeKind::Entity => Scope::Entity(&found.scope_key),
    };
    let problem = Problem {
        reason: found.reason,
        field: found.field.clone(),
        path: found.path.clone(),
        rule: found.rule.clone(),
        sample: found.sample.clone(),
        severity: found.severity,
    };
    ProblemRow {
        upstream_entity_kind: found.upstream_entity_kind.clone(),
        upstream_id: found.upstream_id.clone(),
        upstream_account: found.upstream_account.clone(),
        ..ProblemRow::new(
            source_id,
            found.stage,
            scope,
            found.item_uuid.as_deref(),
            found.outcome,
            problem,
            None,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Succeeded,
    /// Failed, stopped, or ended `incomplete`: it is not known that every
    /// part it covered ran.
    Short,
}

/// Whether a row this run did not find again goes, given what the run
/// covered and how it ended.
pub fn clears(row: &ProblemRow, covered: &[Covered], ended: Ended) -> bool {
    let whole = ended == Ended::Succeeded;
    let but = |all_but: &Option<Vec<String>>, one: &str| match all_but {
        None => whole,
        Some(list) => !list.iter().any(|x| x == one),
    };
    let key = row.scope_key.as_str();
    covered.iter().any(|c| match c {
        Covered::All => whole,
        Covered::Listings => whole && (key.starts_with("listing:") || key.starts_with("phase:")),
        Covered::Records {
            table,
            all_but,
            only,
        } => key
            .strip_prefix(table.as_str())
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|id| match only {
                Some(only) => only.iter().any(|x| x == id),
                None => but(all_but, id),
            }),
        Covered::Files { under, all_but } => key
            .strip_prefix("file:")
            .filter(|p| is_under(p, under))
            .is_some_and(|p| but(all_but, p)),
    })
}

fn is_under(path: &str, under: &str) -> bool {
    let under = under.trim_end_matches('/');
    under.is_empty()
        || path == under
        || path
            .strip_prefix(under)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Write `rows` into the `problems` table `pool` holds, in one
/// transaction, each stamped against the row it holds under the same id
/// (`ProblemRow::stamped`), so a problem found again unchanged changes
/// nothing. Rows sharing an id are one row, their samples joined. Adds
/// every id written to `found`.
pub async fn record(
    pool: &SqlitePool,
    rows: Vec<ProblemRow>,
    now: &StoredStamp,
    found: &mut HashSet<String>,
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let insert = Sql::dynamic(
        sql_id!("step_problems.insert_problem"),
        datalib_table::insert_sql::<ProblemRow>(),
    );
    let mut tx = pool.begin().await.context("begin the problems write")?;
    let mut news = Vec::new();
    for row in one_per_id(rows) {
        let held = sql!(
            "step_problems.read_problem",
            "SELECT * FROM problems WHERE problem_uuid = ?"
        )
        .query()
        .bind(&row.problem_uuid)
        .fetch_optional(&mut *tx)
        .await
        .context("read the problem held")?
        .map(|r| ProblemRow::from_row(&r))
        .transpose()?;
        let row = row.stamped(held.as_ref(), &now.utc, now.tz_offset.as_deref());
        sql!(
            "step_problems.delete_replaced_problem",
            "DELETE FROM problems WHERE problem_uuid = ?"
        )
        .query()
        .bind(&row.problem_uuid)
        .execute(&mut *tx)
        .await
        .context("replace the problem held")?;
        // Audited: `insert` is built from `ProblemRow`'s associated
        // consts, never from row data; every value is bound.
        row.bind_into(insert.query())
            .execute(&mut *tx)
            .await
            .with_context(|| format!("record problem {}", row.problem_uuid))?;
        if row.is_news(held.as_ref()) {
            news.push(row.clone());
        }
        found.insert(row.problem_uuid);
    }
    tx.commit().await.context("commit the problems write")?;
    datalib_problems::note_recorded(&news);
    Ok(())
}

/// Remove from `pool`'s `problems` what the run covered and did not
/// find again (`found`). Returns how many rows went.
pub async fn clear(
    pool: &SqlitePool,
    found: &HashSet<String>,
    covered: &[Covered],
    ended: Ended,
) -> Result<usize> {
    let mut tx = pool.begin().await.context("begin the problems clear")?;
    let held: Vec<ProblemRow> = sql!(
        "step_problems.list_problems_to_clear",
        "SELECT * FROM problems"
    )
    .query()
    .fetch_all(&mut *tx)
    .await
    .context("read the problems held")?
    .iter()
    .map(ProblemRow::from_row)
    .collect::<Result<_>>()?;
    let mut gone = 0;
    for row in held
        .iter()
        .filter(|r| !found.contains(&r.problem_uuid) && clears(r, covered, ended))
    {
        sql!(
            "step_problems.delete_cleared_problem",
            "DELETE FROM problems WHERE problem_uuid = ?"
        )
        .query()
        .bind(&row.problem_uuid)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("clear problem {}", row.problem_uuid))?;
        gone += 1;
    }
    tx.commit().await.context("commit the problems clear")?;
    Ok(gone)
}

/// Make `pool`'s `problems` hold `rows` and nothing else, for a step
/// that finds every one of its problems again on each run
/// (`render_time_series`, `render_occurrences`). Uncommitted to a
/// doltlite store: the caller seals.
pub async fn replace(pool: &SqlitePool, rows: Vec<ProblemRow>, now: &StoredStamp) -> Result<()> {
    let mut found = HashSet::new();
    record(pool, rows, now, &mut found).await?;
    clear(pool, &found, &[Covered::All], Ended::Succeeded).await?;
    Ok(())
}

/// One row per id, in first-seen order, a later row's sample appended
/// to the first's: two reasons for one record are one problem.
fn one_per_id(rows: Vec<ProblemRow>) -> Vec<ProblemRow> {
    let mut out: Vec<ProblemRow> = Vec::with_capacity(rows.len());
    let mut at: std::collections::HashMap<String, usize> = Default::default();
    for row in rows {
        match at.get(&row.problem_uuid) {
            Some(&i) => {
                let first = &mut out[i];
                if !first.sample.split("; ").any(|s| s == row.sample) {
                    first.sample = format!("{}; {}", first.sample, row.sample);
                }
            }
            None => {
                at.insert(row.problem_uuid.clone(), out.len());
                out.push(row);
            }
        }
    }
    out
}

/// One run's writer of one step's own `problems.sqlite`:
/// [`record`](Self::record) as problems are found, then
/// [`finish`](Self::finish) once. The file's one writer while it is open.
pub struct StepFile {
    pool: SqlitePool,
    now: StoredStamp,
    found: HashSet<String>,
}

impl StepFile {
    pub async fn open(data_root: &Path, step_id: &str, now: StoredStamp) -> Result<Self> {
        Self::open_file(&file_of(data_root, step_id), now).await
    }

    /// A problems file of another name in a step's folder.
    pub async fn open_file(path: &Path, now: StoredStamp) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(datalib_runtime::plain_sqlite::uri(path))
            .create_if_missing(true)
            // Readers read it while the step is still writing.
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        if let Err(e) = set_up(&pool).await {
            pool.close().await;
            return Err(e)
                .with_context(|| format!("set up the problems table in {}", path.display()));
        }
        Ok(StepFile {
            pool,
            now,
            found: HashSet::new(),
        })
    }

    pub async fn record(&mut self, rows: Vec<ProblemRow>) -> Result<()> {
        record(&self.pool, rows, &self.now, &mut self.found).await
    }

    /// The shape a step's own `problems.sqlite` is in.
    pub fn shape() -> datalib_store_meta::Shape {
        datalib_store_meta::Shape {
            tables: datalib_store_meta::schema_hash(datalib_problems::DDL.iter().map(|(_, d)| *d)),
            indexes: None,
            versions: datalib_store_meta::Versions {
                schema: 0,
                shared: datalib_problems::SHAPE_VERSION,
            },
        }
    }

    /// End the run: clear what it covered and did not find again, and
    /// close the file. Returns how many rows went.
    pub async fn finish(self, covered: &[Covered], ended: Ended) -> Result<usize> {
        let result = clear(&self.pool, &self.found, covered, ended).await;
        self.pool.close().await;
        result
    }

    /// Close the file, clearing nothing.
    pub async fn close(self) {
        self.pool.close().await;
    }
}

/// The table in this build's shape, its rows dropped when the file holds
/// another: they are what an earlier run found, and the run opening it
/// finds them again.
async fn set_up(pool: &SqlitePool) -> Result<()> {
    let want = StepFile::shape();
    let have = datalib_store_meta::read(pool).await?.map(|m| m.shape());
    if have.as_ref() != Some(&want) {
        sql!(
            "step_problems.drop_problems_table",
            "DROP TABLE IF EXISTS problems"
        )
        .query()
        .execute(pool)
        .await?;
    }
    for (_, ddl) in datalib_problems::DDL {
        Sql::dynamic(sql_id!("step_problems.create_schema"), *ddl)
            .query()
            .execute(pool)
            .await?;
    }
    datalib_store_meta::write(pool, datalib_store_meta::StoreKind::StepProblems, &want).await?;
    Ok(())
}

/// Every row of the file at `path`, read-only; none when there is no file.
pub async fn read(path: &Path) -> Result<Vec<ProblemRow>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(read_with(path, true).await?.rows)
}

/// What one store holds that a reader of problems wants: its `problems`,
/// and, in a render store, its `entity_items` (render's map from a raw
/// record a download's problem names to the grid row it belongs to). Its
/// `_datalib_meta` says which it holds; a file that records no kind
/// holding problems gives none.
#[derive(Debug, Clone, Default)]
struct Held {
    rows: Vec<ProblemRow>,
    items: Vec<(String, String)>,
    /// What it holds of these is in another shape than this build reads:
    /// its step writes it in this shape when it runs again.
    other_shape: bool,
}

/// What a store says, in its `_datalib_meta`, about the problems it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    Problems(datalib_store_meta::StoreKind),
    Nothing,
    /// In another shape than this build reads: its step writes it in
    /// this shape when it runs again.
    OtherShape,
}

/// A store's file opened read-only to read its problems, counted in
/// [`times_opened`]: a plain `.sqlite` file as it is, a doltlite store as
/// its `main` commit has it, what its writer last sealed, read without
/// waiting on the writer.
async fn open_store(path: &Path, plain: bool) -> Result<SqlitePool> {
    let opts = if plain {
        datalib_sqlite_open::file(path).read_only(true)
    } else {
        datalib_sqlite_open::revision(path, "main").read_only(true)
    };
    *OPENED
        .lock()
        .expect("unpoisoned")
        .entry(path.to_path_buf())
        .or_default() += 1;
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await
        .with_context(|| format!("open {}", path.display()))
}

async fn holds(pool: &SqlitePool, path: &Path) -> Result<Holds> {
    let Some(meta) = datalib_store_meta::read(pool).await? else {
        // A step's own file always records its shape, so one that
        // records none is an older build's; any other such file holds
        // no problems.
        return Ok(if path.file_name().is_some_and(|n| n == FILE_NAME) {
            Holds::OtherShape
        } else {
            Holds::Nothing
        });
    };
    let Some(kind) = meta.store_kind.filter(|k| k.holds_problems()) else {
        return Ok(Holds::Nothing);
    };
    // A store that says it holds problems and has no `problems` table is
    // in another shape: an older build's grid index is one until the index
    // step an upgrade runs builds it again.
    if meta.shared_schema_version < datalib_problems::SHAPE_VERSION
        || !has_schema_object(pool, "table", "problems").await?
    {
        return Ok(Holds::OtherShape);
    }
    // The render store's own tables have no version of their own to read
    // here, and this crate sits below the one that knows their shape.
    if kind == datalib_store_meta::StoreKind::Render
        && !has_schema_object(pool, "table", "entity_items").await?
    {
        return Ok(Holds::OtherShape);
    }
    Ok(Holds::Problems(kind))
}

async fn read_with(path: &Path, plain: bool) -> Result<Held> {
    let pool = open_store(path, plain).await?;
    let held = async {
        let mut held = Held::default();
        let kind = match holds(&pool, path).await? {
            Holds::Problems(kind) => kind,
            Holds::Nothing => return anyhow::Ok(held),
            Holds::OtherShape => {
                held.other_shape = true;
                return anyhow::Ok(held);
            }
        };
        held.rows = sql!(
            "step_problems.list_problems",
            "SELECT * FROM problems ORDER BY scope_key, problem_uuid"
        )
        .query()
        .fetch_all(&pool)
        .await?
        .iter()
        .map(ProblemRow::from_row)
        .collect::<Result<_>>()?;
        if kind == datalib_store_meta::StoreKind::Render {
            held.items = sql!(
                "step_problems.list_entity_items",
                "SELECT entity_key, item_uuid FROM entity_items ORDER BY entity_key"
            )
            .query_as()
            .fetch_all(&pool)
            .await?;
        }
        anyhow::Ok(held)
    }
    .await
    .with_context(|| format!("read the problems in {}", path.display()));
    pool.close().await;
    held
}

async fn has_schema_object(pool: &SqlitePool, kind: &str, name: &str) -> Result<bool> {
    let n: i64 = sql!(
        "step_problems.has_schema_object",
        "SELECT count(*) FROM sqlite_master WHERE type = ? AND name = ?"
    )
    .query_scalar()
    .bind(kind)
    .bind(name)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

/// What a file looked like when it was read: its modification time and
/// size, and its write-ahead log's, which a plain SQLite writer grows long
/// before it touches the file itself.
type Seen = Vec<(Option<std::time::SystemTime>, Option<u64>)>;

fn seen(file: &Path) -> Seen {
    let mut wal = file.as_os_str().to_owned();
    wal.push("-wal");
    [file.to_path_buf(), PathBuf::from(wal)]
        .iter()
        .map(|p| match std::fs::metadata(p) {
            Ok(m) => (m.modified().ok(), Some(m.len())),
            Err(_) => (None, None),
        })
        .collect()
}

/// How many times this process has opened each file to read its problems.
static OPENED: std::sync::Mutex<std::collections::BTreeMap<PathBuf, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// How many times this process has opened `file` to read its problems:
/// what a test of "this refresh did not open that store" asserts on.
pub fn times_opened(file: &Path) -> usize {
    OPENED
        .lock()
        .expect("unpoisoned")
        .get(file)
        .copied()
        .unwrap_or(0)
}

/// One step's problems, or why they could not be read.
#[derive(Debug)]
pub struct OfStep {
    pub step_id: String,
    pub rows: Vec<ProblemRow>,
    /// `(entity_key, item_uuid)`: render's map from a raw record a
    /// download's problem names to the grid row it belongs to.
    pub items: Vec<(String, String)>,
    pub unread: Vec<String>,
    /// Stores in another shape than this build reads, whose problems are
    /// read once the step runs again and rewrites them. Not a failure: a
    /// step turned off after an upgrade keeps one for good.
    pub other_shape: Vec<PathBuf>,
}

/// What a step's problems are: the `problems` table of every store
/// directly in its folder (a `.doltlite_db` read at `main`, or a plain
/// `.sqlite` file, its own `problems.sqlite` among them).
pub async fn of_step(data_root: &Path, step_id: &str) -> OfStep {
    let mut out = OfStep {
        step_id: step_id.to_string(),
        rows: Vec::new(),
        items: Vec::new(),
        unread: Vec::new(),
        other_shape: Vec::new(),
    };
    for (file, plain) in store_files(data_root, step_id) {
        match read_with(&file, plain).await {
            Ok(held) => {
                if held.other_shape {
                    out.other_shape.push(file.clone());
                }
                out.rows.extend(held.rows);
                out.items.extend(held.items);
            }
            Err(e) => out.unread.push(format!("{e:#}")),
        }
    }
    out
}

/// Every step's problems under `data_root`: [`of_step`] for each
/// `<group>/<function>` folder, in order, each download's problem linked
/// to the grid row its record belongs to ([`link`]). A folder with no
/// store holding either table gives none.
pub async fn of_steps(data_root: &Path) -> Vec<OfStep> {
    let steps = step_ids(data_root);
    let mut out = Vec::with_capacity(steps.len());
    for step in steps {
        let read = of_step(data_root, &step).await;
        if !read.rows.is_empty()
            || !read.items.is_empty()
            || !read.unread.is_empty()
            || !read.other_shape.is_empty()
        {
            out.push(read);
        }
    }
    link(&mut out);
    out
}

/// What a reader could not read of one step, for [`say_unread`].
pub trait Unread {
    fn step_id(&self) -> &str;
    /// Why a store could not be read.
    fn unread(&self) -> &[String];
    /// Stores in another shape than this build reads.
    fn other_shape(&self) -> &[PathBuf];
}

impl<T: Unread> Unread for &T {
    fn step_id(&self) -> &str {
        (*self).step_id()
    }
    fn unread(&self) -> &[String] {
        (*self).unread()
    }
    fn other_shape(&self) -> &[PathBuf] {
        (*self).other_shape()
    }
}

impl Unread for OfStep {
    fn step_id(&self) -> &str {
        &self.step_id
    }
    fn unread(&self) -> &[String] {
        &self.unread
    }
    fn other_shape(&self) -> &[PathBuf] {
        &self.other_shape
    }
}

/// What the stores of a step look like now, for a reader that keeps what
/// it made of them: an unchanged fingerprint, nothing to read again.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fingerprint(Vec<(PathBuf, Seen)>);

impl Fingerprint {
    /// One line a store: its path, then each file's modification time in
    /// nanoseconds and its size, `-` for one that is not there. Two equal
    /// fingerprints give the same text, so a reader in another process
    /// can keep it and compare. Each path is written under `data_root`,
    /// so a library copied to another path keeps no text of the old one.
    pub fn to_text(&self, data_root: &Path) -> String {
        let stamp = |t: &Option<std::time::SystemTime>| {
            t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or("-".to_string(), |d| d.as_nanos().to_string())
        };
        self.0
            .iter()
            .map(|(path, files)| {
                let files = files
                    .iter()
                    .map(|(at, len)| {
                        let len = len.map_or("-".to_string(), |n| n.to_string());
                        format!("{} {len}", stamp(at))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                let path = path.strip_prefix(data_root).unwrap_or(path);
                format!("{}\t{files}\n", path.display())
            })
            .collect()
    }
}

pub fn fingerprint(data_root: &Path, step_id: &str) -> Fingerprint {
    Fingerprint(
        store_files(data_root, step_id)
            .into_iter()
            .map(|(file, _)| {
                let now = seen(&file);
                (file, now)
            })
            .collect(),
    )
}

/// One thing [`say_unread`] says about a step: why a store could not be
/// read, or which store is in another shape.
type Said = (String, String, bool);

/// What a reader of every step's problems logs of what it could not read:
/// each thing once, the first pass it appears in, and again only after a
/// pass without it. The Manage screen reads them on every refresh, so
/// saying each every time would fill the log (26,830 lines in two hours
/// on one library). One reader per process, so one record of what it said.
pub fn say_unread<S: Unread>(steps: &[S]) {
    static SAID: std::sync::Mutex<std::collections::BTreeSet<Said>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let now = unread_of(steps);
    let mut said = SAID.lock().expect("unpoisoned");
    for (step, what, older) in newly(&said, &now) {
        if older {
            tracing::info!(
                step = %step,
                store = %what,
                "this step's problems are in another shape than this build reads; they are \
                 read once the step runs again"
            );
        } else {
            tracing::error!(step = %step, error = %what, "could not read a step's problems");
        }
    }
    *said = now;
}

fn unread_of<S: Unread>(steps: &[S]) -> std::collections::BTreeSet<Said> {
    steps
        .iter()
        .flat_map(|s| {
            let why = s
                .unread()
                .iter()
                .map(|w| (s.step_id().to_string(), w.clone(), false));
            let older = s
                .other_shape()
                .iter()
                .map(|p| (s.step_id().to_string(), p.display().to_string(), true));
            why.chain(older)
        })
        .collect()
}

/// What is in `now` and was not in `said`: what to say this pass.
fn newly(
    said: &std::collections::BTreeSet<Said>,
    now: &std::collections::BTreeSet<Said>,
) -> Vec<Said> {
    now.difference(said).cloned().collect()
}

/// Fill in `item_uuid` on each download problem that names none, from
/// the map a step of the same source keeps (`entity_items`, by the raw
/// record the problem names). A record with no row stays unlinked.
pub fn link(steps: &mut [OfStep]) {
    let group = |step_id: &str| {
        step_id
            .rsplit_once('/')
            .map_or(step_id, |(g, _)| g)
            .to_string()
    };
    let items: std::collections::HashMap<(String, String), String> = steps
        .iter()
        .flat_map(|s| {
            let g = group(&s.step_id);
            s.items
                .iter()
                .map(move |(entity, item)| ((g.clone(), entity.clone()), item.clone()))
        })
        .collect();
    for row in steps.iter_mut().flat_map(|s| s.rows.iter_mut()) {
        if row.item_uuid.is_some()
            || row.stage != Stage::Fetch
            || row.scope_kind != ScopeKind::Entity
        {
            continue;
        }
        row.item_uuid = items
            .get(&(row.source_id.clone(), row.scope_key.clone()))
            .cloned();
    }
}

/// Every `<group>/<function>` folder under `data_root`, in order: the
/// steps whose stores a reader of every step's problems opens.
pub fn step_ids(data_root: &Path) -> Vec<String> {
    sorted_dirs(data_root)
        .iter()
        .filter_map(|group| group.file_name().and_then(|n| n.to_str()))
        .flat_map(|group| steps_of_group(data_root, group))
        .collect()
}

/// The steps of one group, `<group>/<function>`, in order.
fn steps_of_group(data_root: &Path, group: &str) -> Vec<String> {
    sorted_dirs(&data_root.join(group))
        .iter()
        .filter_map(|f| f.file_name().and_then(|n| n.to_str()))
        .map(|f| format!("{group}/{f}"))
        .collect()
}

/// The stores directly in a step's folder that may hold problems, in
/// order, each with whether it is a plain `.sqlite` file rather than a
/// `.doltlite_db`.
fn store_files(data_root: &Path, step_id: &str) -> Vec<(PathBuf, bool)> {
    let Ok(entries) = std::fs::read_dir(data_root.join(step_id)) else {
        return Vec::new();
    };
    let mut files: Vec<(PathBuf, bool)> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter_map(|p| match p.extension().and_then(|e| e.to_str()) {
            Some("doltlite_db") => Some((p, false)),
            Some("sqlite") => Some((p, true)),
            _ => None,
        })
        .collect();
    files.sort();
    files
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs
}

mod counted;
pub use counted::{counts_of_steps_but_writing, CountOfStep, Tallied, Tallies};

#[cfg(test)]
mod tests;
