//! The SQLite→doltlite mirror engine.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sqlx::sqlite::{SqliteConnection, SqlitePool, SqlitePoolOptions};
use sqlx::{Connection, Row};

use datalib_etl::progress::Progress;
use datalib_etl::run_problems::RunProblems;
use datalib_source_common::glob_match;

use crate::plan::{self, ColumnSpec, KeyOrigin, SourceColumn, TableKind, TableSpec, UniqueIndex};
use datalib_sql::{sql, sql_id, Sql};

/// Schema alias the source catalog is ATTACHed under. Deliberately
/// unlikely to collide with anything a user would name a database.
const SRC_SCHEMA: &str = "datalib_mirror_src";

/// Tables the mirror must never touch: `datalib_etl`'s shared
/// bookkeeping and its problem sink, created by `doltlite_raw::open`. A
/// source table with one of these names is a hard error rather than a
/// silent clobber of the store's own metadata.
const RESERVED_TABLES: &[&str] = datalib_etl::doltlite_raw::SHARED_TABLES;

/// Everything the engine needs, built from a provider's config by its
/// processor.
#[derive(Debug, Clone)]
pub struct MirrorOptions {
    /// The SQLite database to mirror (a `.lrcat` for Lightroom,
    /// `Photos.sqlite` for Apple Photos).
    pub source_path: PathBuf,
    /// Take a `VACUUM INTO` snapshot before reading. See [`snapshot`].
    pub snapshot: bool,
    pub include_tables: Vec<String>,
    pub exclude_tables: Vec<String>,
    /// Already-expanded `Table.column` globs (the `skip_xmp` preset is
    /// folded in by the caller).
    pub exclude_columns: Vec<String>,
    pub stable_key_columns: Vec<String>,
    pub primary_keys: BTreeMap<String, Vec<String>>,
    /// Run `dolt_gc()` at the start of the run. A collection that fails
    /// is logged and the run goes on.
    pub gc: bool,
    /// Tables the provider keeps in the same store beside the mirror
    /// (whatsapp's media registry). Never dropped by the per-run
    /// rebuild, and a source table with one of these names is an error,
    /// the same as [`RESERVED_TABLES`].
    pub sidecar_tables: Vec<String>,
    /// Keep what the source dropped: upsert each table by its key rather
    /// than drop and refill it, and never drop a table. For a source that
    /// evicts (a cache of the last N days), where keeping what it let go
    /// is the reason to mirror it; `lightroom/INGEST.md` § "A source that
    /// evicts" has the rules.
    pub append_only: bool,
    /// Indexes the provider's render reads a mirrored table by, made
    /// each time the table is filled.
    pub indexes: &'static [MirrorIndex],
}

/// An index on a mirrored table, over columns that are not its key, so
/// a render can read the rows of one parent (a chat's messages) without
/// walking the table. The source's own indexes are not mirrored; a
/// provider names the ones its render needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirrorIndex {
    pub name: &'static str,
    pub table: &'static str,
    pub columns: &'static [&'static str],
    /// For the key the source declared on a table the mirror keys on a
    /// stable column (`Z_PK` beside `ZUUID`): the mirror then refuses a
    /// row the source would, and a render joining by it finds one row.
    pub unique: bool,
}

impl MirrorIndex {
    pub fn create_sql(&self) -> String {
        let columns: Vec<String> = self.columns.iter().map(|c| plan::quote_ident(c)).collect();
        format!(
            "CREATE {}INDEX IF NOT EXISTS {} ON {} ({})",
            if self.unique { "UNIQUE " } else { "" },
            plan::quote_ident(self.name),
            plan::quote_ident(self.table),
            columns.join(", ")
        )
    }
}

/// Makes each of `indexes` whose table the store holds. One on a table
/// the store does not hold yet is made by the run that first mirrors it.
pub async fn create_indexes(conn: &mut SqliteConnection, indexes: &[MirrorIndex]) -> Result<()> {
    let held = plan::table_names(&mut *conn, "main").await?;
    for index in indexes
        .iter()
        .filter(|ix| held.iter().any(|t| t == ix.table))
    {
        create_index(&mut *conn, index).await?;
    }
    Ok(())
}

async fn create_index(conn: &mut SqliteConnection, index: &MirrorIndex) -> Result<()> {
    // Audited: the names are a provider's `&'static str`s, through
    // `plan::quote_ident`.
    Sql::dynamic(
        sql_id!("etl.sqlite_mirror.create_index"),
        index.create_sql(),
    )
    .query()
    .execute(&mut *conn)
    .await
    .with_context(|| format!("create index {} on {}", index.name, index.table))?;
    Ok(())
}

/// Makes the indexes `indexes` names on `spec`'s table, which it has just
/// filled; an index over a column the mirror leaves out is refused.
async fn index_table(
    conn: &mut SqliteConnection,
    spec: &TableSpec,
    indexes: &[MirrorIndex],
) -> Result<()> {
    for index in indexes.iter().filter(|ix| ix.table == spec.name) {
        if let Some(missing) = index
            .columns
            .iter()
            .find(|c| !spec.columns.iter().any(|col| col.name == **c))
        {
            bail!(
                "index {} names column {missing:?} of table {:?}, which is not mirrored",
                index.name,
                spec.name
            );
        }
        create_index(&mut *conn, index).await?;
    }
    Ok(())
}

impl MirrorOptions {
    /// Mirror every table and column of `source_path` from a snapshot,
    /// with no key overrides and no gc. Callers set what they differ on
    /// with struct-update syntax, so a new option touches only the
    /// providers that use it.
    pub fn new(source_path: impl Into<PathBuf>) -> Self {
        Self {
            source_path: source_path.into(),
            snapshot: true,
            include_tables: vec!["*".to_string()],
            exclude_tables: Vec::new(),
            exclude_columns: Vec::new(),
            stable_key_columns: Vec::new(),
            primary_keys: BTreeMap::new(),
            gc: false,
            sidecar_tables: Vec::new(),
            append_only: false,
            indexes: &[],
        }
    }

    /// Without case, as SQLite matches table names.
    fn is_kept(&self, name: &str) -> bool {
        RESERVED_TABLES
            .iter()
            .copied()
            .chain(self.sidecar_tables.iter().map(String::as_str))
            .any(|t| t.eq_ignore_ascii_case(name))
    }
}

/// A source that holds no table to mirror: a 0-byte file (which SQLite
/// opens as an empty database), a database with no tables left, or
/// filters that match none of its tables. Mirroring it would empty the
/// mirror, so [`run`] refuses before it drops anything.
#[derive(Debug)]
pub struct NothingToMirror {
    pub source: PathBuf,
    /// Tables the source does have, all of which the filters left out.
    pub filtered_out: usize,
}

impl std::fmt::Display for NothingToMirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = self.source.display();
        if self.filtered_out == 0 {
            write!(
                f,
                "{source} holds no table: it is empty or not the database it should be, \
                 so the mirror keeps what it had"
            )
        } else {
            write!(
                f,
                "the table filters leave none of {source}'s {} tables to mirror, \
                 so the mirror keeps what it had",
                self.filtered_out
            )
        }
    }
}

impl std::error::Error for NothingToMirror {}

/// A source table named like one the store keeps for itself (`problems`,
/// a provider's sidecar). Mirroring it would overwrite datalib's own
/// rows, so [`run`] refuses before it drops anything.
#[derive(Debug)]
pub struct TableCollides {
    pub source: PathBuf,
    pub table: String,
}

impl std::fmt::Display for TableCollides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (source, table) = (self.source.display(), &self.table);
        write!(
            f,
            "{source} has a table {table:?}, which collides with a table the store keeps \
             for itself, so the mirror keeps what it had; exclude it with \
             exclude_tables = [{table:?}]"
        )
    }
}

impl std::error::Error for TableCollides {}

/// What one mirror run did. Feeds the run summary and the tests.
#[derive(Debug, Default, Clone)]
pub struct MirrorStats {
    pub tables: usize,
    pub rows: u64,
    /// Mirror tables the source no longer has, dropped so HEAD keeps
    /// meaning "the catalog as it is now". Not the per-run rebuild —
    /// that drops every table by definition and is not worth counting.
    pub stale_tables_dropped: usize,
    pub columns_dropped: usize,
    /// Tables keyed on a stable column instead of the declared primary
    /// key — the `id_global` / `ZUUID` rewrite, whether the source
    /// declared the column UNIQUE or the run checked it.
    pub tables_restably_keyed: usize,
    /// Virtual tables' backing storage, never mirrored: the virtual
    /// table itself carries the rows.
    pub shadow_tables_skipped: usize,
    /// Virtual tables whose module this build lacks, so their rows
    /// could not be read. Each one is also a warning in the log.
    pub virtual_tables_skipped: usize,
    pub source_bytes: u64,
    /// The file the run read. `VACUUM INTO` rewrites the source, so this
    /// differs from `source_bytes` whenever the source has free pages.
    pub snapshot_bytes: u64,
    /// `None` when the run read the source in place.
    pub snapshot_by: Option<SnapshotBy>,
    pub gc_ms: u64,
    pub snapshot_ms: u64,
    /// Emptying the mirror and copying every table into it.
    pub tables_ms: u64,
    /// The tables that took longest to copy, slowest first.
    pub slowest_tables: Vec<(String, u64)>,
}

/// How [`snapshot`] made its copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotBy {
    VacuumInto,
    /// The read-only open failed, as for a WAL file with no `-shm` that
    /// the reader may not create.
    FileCopy,
}

impl SnapshotBy {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotBy::VacuumInto => "vacuum_into",
            SnapshotBy::FileCopy => "file_copy",
        }
    }
}

const SLOWEST_TABLES: usize = 3;

fn slowest(mut times: Vec<(String, u64)>, n: usize) -> Vec<(String, u64)> {
    times.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    times.truncate(n);
    times
}

fn millis(since: std::time::Instant) -> u64 {
    since.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

/// A `VACUUM INTO` snapshot that deletes itself when dropped.
pub struct Snapshot {
    dir: Option<tempfile::TempDir>,
    path: PathBuf,
    by: SnapshotBy,
}

impl Snapshot {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn by(&self) -> SnapshotBy {
        self.by
    }
    pub fn is_copy(&self) -> bool {
        self.dir.is_some()
    }
}

fn file_len(path: &Path) -> Result<u64> {
    Ok(std::fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .len())
}

pub async fn snapshot(source: &Path) -> Result<Snapshot> {
    let dir = tempfile::tempdir().context("create snapshot tempdir")?;
    let dest = dir.path().join("snapshot.sqlite");

    match vacuum_into(source, &dest).await {
        Ok(()) => Ok(Snapshot {
            path: dest,
            dir: Some(dir),
            by: SnapshotBy::VacuumInto,
        }),
        Err(e) => {
            tracing::warn!(
                source = %source.display(),
                error = %format!("{e:#}"),
                "sqlite_mirror: VACUUM INTO snapshot failed; falling back to a file copy. \
                 If the database is open in its application the copy may be \
                 inconsistent — close the application for a clean backup."
            );
            let dest = dir.path().join(
                source
                    .file_name()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("snapshot.sqlite")),
            );
            std::fs::copy(source, &dest)
                .with_context(|| format!("copy {} for snapshot", source.display()))?;
            // The WAL and shared-memory sidecars carry committed pages
            // that aren't in the main file yet. Copy them alongside so
            // SQLite's recovery can replay them; absent ones are the
            // normal (non-WAL, or checkpointed) case.
            for suffix in ["-wal", "-shm", "-journal"] {
                let mut side = source.as_os_str().to_os_string();
                side.push(suffix);
                let side = PathBuf::from(side);
                if side.exists() {
                    let mut to = dest.as_os_str().to_os_string();
                    to.push(suffix);
                    std::fs::copy(&side, PathBuf::from(to))
                        .with_context(|| format!("copy sidecar {}", side.display()))?;
                }
            }
            Ok(Snapshot {
                path: dest,
                dir: Some(dir),
                by: SnapshotBy::FileCopy,
            })
        }
    }
}

async fn vacuum_into(source: &Path, dest: &Path) -> Result<()> {
    let opts = datalib_sqlite_open::file(source)
        .read_only(true)
        .create_if_missing(false);
    let mut conn = SqliteConnection::connect_with(&opts)
        .await
        .with_context(|| format!("open {} read-only", source.display()))?;
    // `VACUUM INTO` takes an expression, but binding the destination is
    // not portable across the versions we care about; the path is ours
    // (a tempdir), so escape it for a SQL string literal instead.
    let literal = dest.display().to_string().replace('\'', "''");
    // Audited: `literal` is our own tempdir destination path with `'` doubled
    // for a SQL string literal, as the comment above explains.
    let r = Sql::dynamic(
        sql_id!("etl.sqlite_mirror.vacuum_into_snapshot"),
        format!("VACUUM INTO '{literal}'"),
    )
    .query()
    .execute(&mut conn)
    .await
    .with_context(|| format!("VACUUM INTO {}", dest.display()));
    let _ = conn.close().await;
    r.map(|_| ())
}

/// Open a mirror store. Thin wrapper over `doltlite_raw::open` with no
/// provider DDL: the mirror's tables are discovered from the source at
/// run time, so they're applied by [`run`], not at open.
pub async fn open_mirror(db_path: &Path) -> Result<SqlitePool> {
    datalib_etl::doltlite_raw::open(db_path, &[]).await
}

pub async fn open_sqlite(path: &Path, create: bool) -> Result<SqlitePool> {
    let opts = datalib_sqlite_open::file(path).create_if_missing(create);
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .acquire_timeout(Duration::from_secs(300))
        .connect_with(opts)
        .await
        .with_context(|| format!("open sqlite pool at {}", path.display()))
}

pub async fn run(
    pool: &SqlitePool,
    opts: &MirrorOptions,
    progress: &Progress,
) -> Result<MirrorStats> {
    let source_bytes = file_len(&opts.source_path)?;

    let gc_started = std::time::Instant::now();
    if opts.gc {
        // Best-effort: a failed collection costs disk, not correctness,
        // and must not fail the backup.
        match sql!("etl.sqlite_mirror.collect_garbage", "SELECT dolt_gc()")
            .query()
            .execute(pool)
            .await
        {
            Ok(_) => tracing::info!("sqlite_mirror: collected unreachable chunks"),
            Err(e) => tracing::warn!(
                error = %format!("{e:#}"),
                "sqlite_mirror: dolt_gc failed; continuing (the store keeps its garbage)"
            ),
        }
    }

    let gc_ms = millis(gc_started);

    let snapshot_started = std::time::Instant::now();
    let snap = if opts.snapshot {
        Some(snapshot(&opts.source_path).await?)
    } else {
        None
    };
    let snapshot_ms = millis(snapshot_started);
    let snapshot_by = snap.as_ref().map(Snapshot::by);
    let src_path = snap
        .as_ref()
        .map(|s| s.path().to_path_buf())
        .unwrap_or_else(|| opts.source_path.clone());
    let snapshot_bytes = file_len(&src_path)?;

    // One connection for the whole run: ATTACH is connection-scoped, and
    // the pool is `max_connections(1)` anyway (doltlite's HEAD pointer is
    // per-connection — see `doltlite_raw`'s notes).
    let mut conn = pool.acquire().await.context("acquire mirror connection")?;

    let literal = src_path.display().to_string().replace('\'', "''");
    // Audited: `literal` is the source path, `'`-escaped; the schema alias is
    // a const through `quote_ident`.
    Sql::dynamic(
        sql_id!("etl.sqlite_mirror.attach_source"),
        format!(
            "ATTACH DATABASE '{literal}' AS {}",
            plan::quote_ident(SRC_SCHEMA)
        ),
    )
    .query()
    .execute(&mut *conn)
    .await
    .with_context(|| format!("attach source {}", src_path.display()))?;

    let result = mirror_attached(&mut conn, opts, progress).await;

    // Detach even on failure, so a retry on the same pooled connection
    // doesn't trip over a stale alias.
    let _ = Sql::dynamic(
        sql_id!("etl.sqlite_mirror.detach_source"),
        format!("DETACH DATABASE {}", plan::quote_ident(SRC_SCHEMA)),
    )
    .query()
    .execute(&mut *conn)
    .await;
    drop(conn);
    drop(snap);

    let mut stats = result?;
    stats.source_bytes = source_bytes;
    stats.snapshot_bytes = snapshot_bytes;
    stats.snapshot_by = snapshot_by;
    stats.gc_ms = gc_ms;
    stats.snapshot_ms = snapshot_ms;
    tracing::info!(
        source = %opts.source_path.display(),
        snapshot_by = snapshot_by.map_or("none", SnapshotBy::as_str),
        gc_ms,
        snapshot_ms,
        snapshot_bytes,
        tables_ms = stats.tables_ms,
        tables = stats.tables,
        rows = stats.rows,
        slowest_tables = %stats
            .slowest_tables
            .iter()
            .map(|(t, ms)| format!("{t}={ms}ms"))
            .collect::<Vec<_>>()
            .join(" "),
        "sqlite_mirror: where the mirror's time went"
    );
    Ok(stats)
}

/// [`run`] inside a download's problem collector: a source it refuses —
/// [`NothingToMirror`], [`TableCollides`] — leaves the mirror as it was
/// and is a `phase:source` problem, so the run's seal publishes the
/// problem rather than the step failing with nothing to show for it.
/// `None` then.
pub async fn run_or_report(
    pool: &SqlitePool,
    opts: &MirrorOptions,
    progress: &Progress,
    found: &RunProblems,
) -> Result<Option<MirrorStats>> {
    match run(pool, opts, progress).await {
        Ok(stats) => Ok(Some(stats)),
        Err(e)
            if e.downcast_ref::<NothingToMirror>().is_some()
                || e.downcast_ref::<TableCollides>().is_some() =>
        {
            found.phase("source", format!("{e:#}"));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

async fn mirror_attached(
    conn: &mut SqliteConnection,
    opts: &MirrorOptions,
    progress: &Progress,
) -> Result<MirrorStats> {
    let mut stats = MirrorStats::default();
    let (specs, source_tables) = build_specs(&mut *conn, opts, &mut stats).await?;
    if specs.is_empty() {
        return Err(NothingToMirror {
            source: opts.source_path.clone(),
            filtered_out: source_tables,
        }
        .into());
    }
    stats.tables = specs.len();
    stats.columns_dropped = specs.iter().map(|s| s.dropped_columns.len()).sum();
    stats.tables_restably_keyed = specs
        .iter()
        .filter(|s| {
            matches!(
                s.key_origin,
                KeyOrigin::StableUnique | KeyOrigin::StableVerified
            )
        })
        .count();

    progress.set_length(Some(specs.len() as u64));
    let tables_started = std::time::Instant::now();
    let mut times = Vec::with_capacity(specs.len());

    if opts.append_only {
        check_append_keys(&mut *conn, &specs).await?;
        for spec in &specs {
            progress.set_message(&spec.name);
            let started = std::time::Instant::now();
            let rows = append_table(&mut *conn, spec, opts.indexes).await?;
            times.push(table_took(&spec.name, rows, started));
            stats.rows += rows;
            progress.inc(1);
        }
        progress.finish_and_clear();
        stats.tables_ms = millis(tables_started);
        stats.slowest_tables = slowest(times, SLOWEST_TABLES);
        return Ok(stats);
    }

    // Empty the mirror, then refill it from the source. Everything goes,
    // including tables the source no longer has — see
    // [`drop_all_mirror_tables`].
    progress.set_message("clearing");
    let dropped = drop_all_mirror_tables(&mut *conn, opts).await?;
    let wanted: BTreeSet<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    // For the run summary only. The drop above doesn't care whether a
    // table is stale, but "the catalog lost a table since last run" is
    // worth telling the user about.
    stats.stale_tables_dropped = dropped
        .iter()
        .filter(|n| !wanted.contains(n.as_str()))
        .inspect(|n| tracing::info!(table = %n, "sqlite_mirror: table gone from source"))
        .count();

    for spec in &specs {
        progress.set_message(&spec.name);
        let started = std::time::Instant::now();
        let rows = rebuild_table(&mut *conn, spec, opts.indexes).await?;
        times.push(table_took(&spec.name, rows, started));
        stats.rows += rows;
        progress.inc(1);
    }
    progress.finish_and_clear();
    stats.tables_ms = millis(tables_started);
    stats.slowest_tables = slowest(times, SLOWEST_TABLES);
    Ok(stats)
}

fn table_took(table: &str, rows: u64, started: std::time::Instant) -> (String, u64) {
    let elapsed_ms = millis(started);
    tracing::debug!(table, rows, elapsed_ms, "sqlite_mirror: copied a table");
    (table.to_string(), elapsed_ms)
}

/// The tables to mirror, and how many tables the source has at all.
async fn build_specs(
    conn: &mut SqliteConnection,
    opts: &MirrorOptions,
    stats: &mut MirrorStats,
) -> Result<(Vec<TableSpec>, usize)> {
    let tables = plan::source_tables(&mut *conn, SRC_SCHEMA).await?;
    let source_tables = tables.len();
    let mut specs = Vec::new();
    for table in tables {
        let name = table.name;
        if !wants_table(opts, &name) {
            continue;
        }
        if opts.is_kept(&name) {
            return Err(TableCollides {
                source: opts.source_path.clone(),
                table: name,
            }
            .into());
        }
        if table.kind == TableKind::Shadow {
            stats.shadow_tables_skipped += 1;
            continue;
        }
        let source_cols = match plan::table_columns(&mut *conn, SRC_SCHEMA, &name).await {
            Ok(cols) => cols,
            // A virtual table whose module this build lacks cannot be
            // read at all. Say so and move on rather than fail the
            // backup over an index: its shadow tables were skipped above,
            // so nothing of it lands.
            Err(e) if table.kind == TableKind::Virtual => {
                tracing::warn!(
                    table = %name,
                    error = %format!("{e:#}"),
                    "sqlite_mirror: cannot read virtual table; skipping it"
                );
                stats.virtual_tables_skipped += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        let unique = plan::unique_indexes(&mut *conn, SRC_SCHEMA, &name).await?;
        let unique_cols = plan::single_columns(&unique);
        let verified =
            verified_stable_columns(&mut *conn, opts, &name, &source_cols, &unique_cols).await?;
        let sole_index = sole_index_key(&mut *conn, &name, &source_cols, &unique).await?;
        let candidates = KeyCandidates {
            unique: unique_cols,
            verified,
            sole_index,
        };
        specs.push(build_spec(opts, &name, &source_cols, &candidates)?);
    }
    Ok((specs, source_tables))
}

/// What a table offers as its key besides a declared one, read and
/// checked by the run so that [`build_spec`] can choose without a query.
#[derive(Debug, Default)]
pub struct KeyCandidates {
    /// Columns that are by themselves a UNIQUE index.
    pub unique: Vec<String>,
    /// `stable_key_columns` the source did not declare UNIQUE but which
    /// this run found distinct and non-NULL in every row.
    pub verified: Vec<String>,
    /// See [`sole_index_key`].
    pub sole_index: Option<UniqueIndex>,
}

/// The table's only UNIQUE index, for a table that declares no key, when
/// no row holds a NULL in it: a UNIQUE index lets NULLs repeat and a key
/// does not. With several UNIQUE indexes none of them is more the key
/// than another, so the table stays keyless.
async fn sole_index_key(
    conn: &mut SqliteConnection,
    table: &str,
    source_cols: &[SourceColumn],
    unique: &[UniqueIndex],
) -> Result<Option<UniqueIndex>> {
    let [only] = unique else {
        return Ok(None);
    };
    if source_cols.iter().any(|c| c.pk_seq > 0) {
        return Ok(None);
    }
    let any_null = only
        .columns
        .iter()
        .map(|c| format!("{} IS NULL", plan::quote_ident(c)))
        .collect::<Vec<_>>()
        .join(" OR ");
    // Audited: table and column names come out of the source's own schema
    // and go through `plan::quote_ident`; the schema alias is a const.
    let sql = Sql::dynamic(
        sql_id!("etl.sqlite_mirror.check_key_column_for_nulls"),
        format!(
            "SELECT EXISTS (SELECT 1 FROM {}.{} WHERE {any_null})",
            plan::quote_ident(SRC_SCHEMA),
            plan::quote_ident(table),
        ),
    );
    let has_nulls: bool = sql
        .query_scalar()
        .fetch_one(&mut *conn)
        .await
        .with_context(|| format!("check {table}.{} for NULLs", only.name))?;
    if has_nulls {
        tracing::warn!(
            table,
            index = %only.name,
            "sqlite_mirror: the table's UNIQUE index has NULLs, which a key cannot; \
             mirroring the table keyless"
        );
        return Ok(None);
    }
    Ok(Some(only.clone()))
}

/// The stable-key candidates the source did not declare UNIQUE but
/// which hold a distinct non-NULL value in every row right now. Apple
/// Photos indexes `ZUUID` without declaring it unique, so without this
/// check its tables would key on a rowid the app renumbers.
async fn verified_stable_columns(
    conn: &mut SqliteConnection,
    opts: &MirrorOptions,
    table: &str,
    source_cols: &[SourceColumn],
    unique_cols: &[String],
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for c in &opts.stable_key_columns {
        if unique_cols.contains(c) || !source_cols.iter().any(|s| &s.spec.name == c) {
            continue;
        }
        // Audited: table and column names come out of the source's own
        // schema and go through `plan::quote_ident`; the schema alias is
        // a const.
        let sql = Sql::dynamic(
            sql_id!("etl.sqlite_mirror.count_distinct_key_values"),
            format!(
                "SELECT COUNT(*) AS n, COUNT(DISTINCT {c}) AS distinct_n, COUNT({c}) AS non_null \
             FROM {s}.{t}",
                c = plan::quote_ident(c),
                s = plan::quote_ident(SRC_SCHEMA),
                t = plan::quote_ident(table),
            ),
        );
        let row = sql
            .query()
            .fetch_one(&mut *conn)
            .await
            .with_context(|| format!("check stable key {table}.{c}"))?;
        let n: i64 = row.get("n");
        let distinct_n: i64 = row.get("distinct_n");
        let non_null: i64 = row.get("non_null");
        if n == distinct_n && n == non_null {
            out.push(c.clone());
        } else {
            tracing::warn!(
                table,
                column = %c,
                rows = n,
                distinct = distinct_n,
                non_null,
                "sqlite_mirror: stable key column is not unique and non-NULL in every row; \
                 keying on the declared primary key instead"
            );
        }
    }
    Ok(out)
}

fn wants_table(opts: &MirrorOptions, name: &str) -> bool {
    opts.include_tables.iter().any(|p| glob_match(p, name))
        && !opts.exclude_tables.iter().any(|p| glob_match(p, name))
}

pub fn build_spec(
    opts: &MirrorOptions,
    name: &str,
    source_cols: &[SourceColumn],
    candidates: &KeyCandidates,
) -> Result<TableSpec> {
    let mut columns: Vec<ColumnSpec> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for c in source_cols {
        // A generated column has no stored value to copy; mirroring the
        // expression is out of scope (and `table_xinfo` doesn't expose
        // it), so it's dropped like a filtered column.
        let filtered = c.generated
            || opts
                .exclude_columns
                .iter()
                .any(|p| glob_match(p, &format!("{name}.{}", c.spec.name)));
        if filtered {
            dropped.push(c.spec.name.clone());
        } else {
            columns.push(c.spec.clone());
        }
    }
    if columns.is_empty() {
        bail!("every column of table {name:?} was excluded; exclude the table instead");
    }

    let declared: Vec<String> = {
        let mut keyed: Vec<&SourceColumn> = source_cols.iter().filter(|c| c.pk_seq > 0).collect();
        keyed.sort_by_key(|c| c.pk_seq);
        keyed.iter().map(|c| c.spec.name.clone()).collect()
    };
    let present = |c: &String| columns.iter().any(|x| &x.name == c);
    let KeyCandidates {
        unique,
        verified,
        sole_index,
    } = candidates;

    let (pk, key_origin) = if let Some(over) = opts.primary_keys.get(name) {
        for c in over {
            if !present(c) {
                bail!(
                    "primary_keys override for {name:?} names column {c:?}, which is not mirrored"
                );
            }
        }
        let origin = if over.is_empty() {
            KeyOrigin::Keyless
        } else {
            KeyOrigin::Override
        };
        (over.clone(), origin)
    } else if let Some(stable) = opts
        .stable_key_columns
        .iter()
        .find(|c| (unique.contains(c) || verified.contains(c)) && present(c))
        // A stable key that IS the declared key is not a rewrite.
        .filter(|c| declared.as_slice() != std::slice::from_ref(*c))
    {
        let origin = if unique.contains(stable) {
            KeyOrigin::StableUnique
        } else {
            KeyOrigin::StableVerified
        };
        (vec![stable.clone()], origin)
    } else if !declared.is_empty() && declared.iter().all(present) {
        (declared, KeyOrigin::Declared)
    } else if let Some(index) = sole_index
        .as_ref()
        .filter(|ix| ix.columns.iter().all(present))
    {
        (index.columns.clone(), KeyOrigin::UniqueIndex)
    } else {
        // Either the source table is keyless, or its key was filtered
        // out. Keyless is a legitimate mirror shape: doltlite still
        // diffs the table, by position rather than by key.
        (Vec::new(), KeyOrigin::Keyless)
    };

    Ok(TableSpec {
        name: name.to_string(),
        columns,
        pk,
        dropped_columns: dropped,
        key_origin,
    })
}

async fn rebuild_table(
    conn: &mut SqliteConnection,
    spec: &TableSpec,
    indexes: &[MirrorIndex],
) -> Result<u64> {
    let mut tx = conn
        .begin()
        .await
        .with_context(|| format!("begin rebuild tx for {}", spec.name))?;
    // Audited: every fragment `create_ddl()` / `copy_sql()` take from the
    // source catalog — table names, column names, and the columns'
    // declared types — goes through `plan::quote_ident`, which
    // double-quotes and escapes embedded quotes. Nothing else from the
    // catalog reaches these statements: column DEFAULTs, the one other
    // piece of SQL text `table_xinfo` reports, are not mirrored at all
    // (`ColumnSpec::decl` says why).
    Sql::dynamic(
        sql_id!("etl.sqlite_mirror.rebuild_create_table"),
        spec.create_ddl(),
    )
    .query()
    .execute(&mut *tx)
    .await
    .with_context(|| format!("create mirror table {}", spec.name))?;

    Sql::dynamic(
        sql_id!("etl.sqlite_mirror.rebuild_copy_rows"),
        spec.copy_sql(SRC_SCHEMA),
    )
    .query()
    .execute(&mut *tx)
    .await
    .with_context(|| format!("copy rows into {}", spec.name))?;
    index_table(&mut tx, spec, indexes).await?;

    // Count from the table rather than trusting `rows_affected` on an
    // `INSERT … SELECT`: it is the number the summary reports and the
    // tests assert, so it should be read back from what actually landed.
    let n: i64 = Sql::dynamic(
        sql_id!("etl.sqlite_mirror.rebuild_count_rows"),
        format!(
            "SELECT COUNT(*) AS n FROM main.{}",
            plan::quote_ident(&spec.name)
        ),
    )
    .query()
    .fetch_one(&mut *tx)
    .await
    .with_context(|| format!("count rows in {}", spec.name))?
    .get("n");
    tx.commit()
        .await
        .with_context(|| format!("commit rebuild tx for {}", spec.name))?;
    Ok(n as u64)
}

/// The mirror's own key for each table it already holds, which an
/// append-only run cannot change: the rows it kept are keyed by it. A
/// source that re-keys a table fails the run before anything is written.
async fn check_append_keys(conn: &mut SqliteConnection, specs: &[TableSpec]) -> Result<()> {
    for spec in specs {
        let held = plan::table_columns(&mut *conn, "main", &spec.name).await?;
        if held.is_empty() {
            continue;
        }
        let mut keyed: Vec<&SourceColumn> = held.iter().filter(|c| c.pk_seq > 0).collect();
        keyed.sort_by_key(|c| c.pk_seq);
        let key: Vec<&str> = keyed.iter().map(|c| c.spec.name.as_str()).collect();
        if key != spec.pk.iter().map(String::as_str).collect::<Vec<_>>() {
            bail!(
                "table {:?} is keyed on {key:?} in the mirror and on {:?} in the source; \
                 the mirror keeps rows the source dropped, and cannot re-key them",
                spec.name,
                spec.pk
            );
        }
    }
    Ok(())
}

/// Upsert the source's rows into the mirror's table; returns the rows the
/// table holds.
async fn append_table(
    conn: &mut SqliteConnection,
    spec: &TableSpec,
    indexes: &[MirrorIndex],
) -> Result<u64> {
    let held = plan::table_columns(&mut *conn, "main", &spec.name).await?;
    let mut tx = conn
        .begin()
        .await
        .with_context(|| format!("begin append tx for {}", spec.name))?;
    // Audited, for every statement here: table and column names come out
    // of the source's or the mirror's own schema and go through
    // `plan::quote_ident`, declared types too, inside `decl()`.
    if held.is_empty() {
        Sql::dynamic(
            sql_id!("etl.sqlite_mirror.append_create_table"),
            spec.create_ddl(),
        )
        .query()
        .execute(&mut *tx)
        .await
        .with_context(|| format!("create mirror table {}", spec.name))?;
    }
    let gained = spec
        .columns
        .iter()
        .filter(|c| !held.is_empty() && !held.iter().any(|h| h.spec.name == c.name));
    for col in gained {
        // Nullable whatever the source says: the rows already kept have
        // no value for it. A column the source dropped stays, and its
        // new rows hold NULL there.
        let added = ColumnSpec {
            not_null: false,
            ..col.clone()
        };
        Sql::dynamic(
            sql_id!("etl.sqlite_mirror.append_add_column"),
            format!(
                "ALTER TABLE main.{} ADD COLUMN {}",
                plan::quote_ident(&spec.name),
                added.decl()
            ),
        )
        .query()
        .execute(&mut *tx)
        .await
        .with_context(|| format!("add column {} to {}", col.name, spec.name))?;
    }
    // A keyed table replaces each row by its key, so an edit is a
    // modification. A keyless one has nothing to match an edited row by,
    // so it adds the rows it does not hold whole and keeps both versions.
    let sql = Sql::dynamic(
        sql_id!("etl.sqlite_mirror.append_upsert_rows"),
        if spec.pk.is_empty() {
            spec.copy_new_sql(SRC_SCHEMA)
        } else {
            spec.upsert_sql(SRC_SCHEMA)
        },
    );
    sql.query()
        .execute(&mut *tx)
        .await
        .with_context(|| format!("append rows into {}", spec.name))?;
    index_table(&mut tx, spec, indexes).await?;
    let n: i64 = Sql::dynamic(
        sql_id!("etl.sqlite_mirror.append_count_rows"),
        format!(
            "SELECT COUNT(*) AS n FROM main.{}",
            plan::quote_ident(&spec.name)
        ),
    )
    .query()
    .fetch_one(&mut *tx)
    .await
    .with_context(|| format!("count rows in {}", spec.name))?
    .get("n");
    tx.commit()
        .await
        .with_context(|| format!("commit append tx for {}", spec.name))?;
    Ok(n as u64)
}

async fn drop_all_mirror_tables(
    conn: &mut SqliteConnection,
    opts: &MirrorOptions,
) -> Result<Vec<String>> {
    let existing = plan::table_names(&mut *conn, "main").await?;
    let mut tx = conn.begin().await.context("begin drop-all tx")?;
    let mut dropped = Vec::new();
    for name in existing {
        if opts.is_kept(&name) {
            continue;
        }
        Sql::dynamic(
            sql_id!("etl.sqlite_mirror.drop_mirror_table"),
            format!("DROP TABLE IF EXISTS main.{}", plan::quote_ident(&name)),
        )
        .query()
        .execute(&mut *tx)
        .await
        .with_context(|| format!("drop mirror table {name}"))?;
        dropped.push(name);
    }
    tx.commit().await.context("commit drop-all tx")?;
    Ok(dropped)
}

impl MirrorStats {
    pub fn summary(&self) -> String {
        format!(
            "tables={} rows={} stale_tables_dropped={} dropped_columns={} \
             stable_keys={} shadow_tables_skipped={} virtual_tables_skipped={} \
             source_bytes={} snapshot_bytes={}",
            self.tables,
            self.rows,
            self.stale_tables_dropped,
            self.columns_dropped,
            self.tables_restably_keyed,
            self.shadow_tables_skipped,
            self.virtual_tables_skipped,
            self.source_bytes,
            self.snapshot_bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slowest_tables_come_first_and_a_tie_goes_by_name() {
        let times = [("b", 5), ("a", 5), ("c", 90), ("d", 1)]
            .map(|(t, ms)| (t.to_string(), ms))
            .to_vec();
        assert_eq!(
            slowest(times, 3),
            [("c", 90), ("a", 5), ("b", 5)].map(|(t, ms)| (t.to_string(), ms))
        );
    }

    fn opts() -> MirrorOptions {
        MirrorOptions {
            snapshot: false,
            stable_key_columns: vec!["id_global".into()],
            ..MirrorOptions::new("/dev/null")
        }
    }

    /// SQLite matches table names without case, so a source table named
    /// `Problems` is the store's own `problems`; in append-only mode its
    /// rows were upserted into it.
    #[test]
    fn a_kept_table_is_kept_in_any_case() {
        let o = MirrorOptions {
            sidecar_tables: vec!["ingested_files".into()],
            ..opts()
        };
        for name in [
            "problems",
            "Problems",
            "SYNC_RUNS",
            "_DataLib_Meta",
            "Ingested_Files",
        ] {
            assert!(o.is_kept(name), "{name}");
        }
        assert!(!o.is_kept("photos"));
    }

    fn unique(column: &str) -> KeyCandidates {
        KeyCandidates {
            unique: vec![column.to_string()],
            ..KeyCandidates::default()
        }
    }

    fn verified(column: &str) -> KeyCandidates {
        KeyCandidates {
            verified: vec![column.to_string()],
            ..KeyCandidates::default()
        }
    }

    fn scol(name: &str, ty: &str, pk_seq: i64) -> SourceColumn {
        SourceColumn {
            spec: ColumnSpec {
                name: name.into(),
                decl_type: ty.into(),
                not_null: false,
            },
            pk_seq,
            generated: false,
        }
    }

    /// The Lightroom table shape: `id_local INTEGER PRIMARY KEY` plus
    /// `id_global UNIQUE NOT NULL`.
    fn lightroom_cols() -> Vec<SourceColumn> {
        vec![
            scol("id_local", "INTEGER", 1),
            scol("id_global", "", 0),
            scol("xmp", "", 0),
        ]
    }

    #[test]
    fn stable_key_beats_the_declared_rowid_key() {
        let s = build_spec(
            &opts(),
            "Adobe_AdditionalMetadata",
            &lightroom_cols(),
            &unique("id_global"),
        )
        .unwrap();
        assert_eq!(s.pk, vec!["id_global".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::StableUnique);
        // id_local is still mirrored — it is data, just not the key.
        assert!(s.columns.iter().any(|c| c.name == "id_local"));
    }

    /// The Apple Photos shape: `ZUUID` is indexed but never declared
    /// UNIQUE, so the run itself has to vouch for it.
    #[test]
    fn a_verified_stable_key_beats_the_declared_rowid_key() {
        let cols = vec![
            scol("Z_PK", "INTEGER", 1),
            scol("ZUUID", "VARCHAR", 0),
            scol("ZFAVORITE", "INTEGER", 0),
        ];
        let mut o = opts();
        o.stable_key_columns = vec!["ZUUID".into()];
        let s = build_spec(&o, "ZASSET", &cols, &verified("ZUUID")).unwrap();
        assert_eq!(s.pk, vec!["ZUUID".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::StableVerified);
        // Unverified and undeclared, the same column is not a key.
        let s = build_spec(&o, "ZASSET", &cols, &KeyCandidates::default()).unwrap();
        assert_eq!(s.pk, vec!["Z_PK".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::Declared);
    }

    #[test]
    fn declared_key_is_used_when_no_stable_candidate_exists() {
        let cols = vec![scol("id_local", "INTEGER", 1), scol("v", "", 0)];
        let s = build_spec(
            &opts(),
            "AgHarvestedExifMetadata",
            &cols,
            &KeyCandidates::default(),
        )
        .unwrap();
        assert_eq!(s.pk, vec!["id_local".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::Declared);
    }

    #[test]
    fn disabling_stable_keys_mirrors_the_declared_key() {
        let mut o = opts();
        o.stable_key_columns.clear();
        let s = build_spec(&o, "Adobe_images", &lightroom_cols(), &unique("id_global")).unwrap();
        assert_eq!(s.pk, vec!["id_local".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::Declared);
    }

    #[test]
    fn a_non_integer_primary_key_is_mirrored_as_the_key() {
        // `CREATE TABLE MigrationSchemaVersion(version TEXT PRIMARY KEY)`
        // — a key that is not a rowid alias. SQLite reports the column as
        // nullable and dolt stores it NOT NULL; the mirror emits the
        // source's shape verbatim and lets dolt apply its own rule,
        // because nothing here ever compares the two. (An earlier design
        // did compare them, and rebuilt ten of a real catalog's 133
        // tables on every run over exactly this mismatch.)
        let cols = vec![SourceColumn {
            spec: ColumnSpec {
                name: "version".into(),
                decl_type: "TEXT".into(),
                not_null: false,
            },
            pk_seq: 1,
            generated: false,
        }];
        let s = build_spec(
            &opts(),
            "MigrationSchemaVersion",
            &cols,
            &KeyCandidates::default(),
        )
        .unwrap();
        assert_eq!(s.pk, vec!["version".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::Declared);
        assert!(s.create_ddl().contains(r#"PRIMARY KEY ("version")"#));
    }

    #[test]
    fn a_source_table_with_no_key_mirrors_keyless() {
        let cols = vec![scol("a", "", 0), scol("b", "", 0)];
        let s = build_spec(&opts(), "AgOzSpaceIds", &cols, &KeyCandidates::default()).unwrap();
        assert!(s.pk.is_empty());
        assert_eq!(s.key_origin, KeyOrigin::Keyless);
    }

    fn index(columns: &[&str]) -> UniqueIndex {
        UniqueIndex {
            name: "index_T_primaryKey".into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
        }
    }

    fn sole(index: UniqueIndex) -> KeyCandidates {
        KeyCandidates {
            sole_index: Some(index),
            ..KeyCandidates::default()
        }
    }

    #[test]
    fn a_keyless_table_keys_on_its_sole_unique_index() {
        let cols = vec![scol("image", "INTEGER", 0), scol("payloadKey", "", 0)];
        let ix = index(&["image", "payloadKey"]);
        let s = build_spec(&opts(), "T", &cols, &sole(ix.clone())).unwrap();
        assert_eq!(s.pk, ix.columns);
        assert_eq!(s.key_origin, KeyOrigin::UniqueIndex);
    }

    #[test]
    fn a_declared_key_beats_a_sole_unique_index() {
        let ix = index(&["xmp"]);
        let s = build_spec(&opts(), "T", &lightroom_cols(), &sole(ix.clone())).unwrap();
        assert_eq!(s.pk, vec!["id_local".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::Declared);
    }

    /// A sole index is not an override: a column the filters drop leaves
    /// the table keyless instead of failing the run.
    #[test]
    fn a_sole_index_over_an_excluded_column_leaves_the_table_keyless() {
        let mut o = opts();
        o.exclude_columns = vec!["T.b".into()];
        let cols = vec![scol("a", "", 0), scol("b", "", 0)];
        let s = build_spec(&o, "T", &cols, &sole(index(&["a", "b"]))).unwrap();
        assert!(s.pk.is_empty());
        assert_eq!(s.key_origin, KeyOrigin::Keyless);
    }

    #[test]
    fn excluding_the_key_column_falls_back_to_keyless_rather_than_lying() {
        let mut o = opts();
        o.exclude_columns = vec!["T.id_local".into()];
        o.stable_key_columns.clear();
        let s = build_spec(&o, "T", &lightroom_cols(), &KeyCandidates::default()).unwrap();
        assert!(s.pk.is_empty());
        assert_eq!(s.key_origin, KeyOrigin::Keyless);
        assert_eq!(s.dropped_columns, vec!["id_local".to_string()]);
    }

    #[test]
    fn excluded_columns_are_absent_not_blanked() {
        let mut o = opts();
        o.exclude_columns = vec!["Adobe_AdditionalMetadata.xmp".into()];
        let s = build_spec(
            &o,
            "Adobe_AdditionalMetadata",
            &lightroom_cols(),
            &KeyCandidates::default(),
        )
        .unwrap();
        assert!(!s.columns.iter().any(|c| c.name == "xmp"));
        assert_eq!(s.dropped_columns, vec!["xmp".to_string()]);
        assert!(!s.create_ddl().contains("xmp"));
        assert!(!s.copy_sql("src").contains("xmp"));
    }

    #[test]
    fn primary_key_override_beats_everything() {
        let mut o = opts();
        o.primary_keys
            .insert("T".into(), vec!["id_local".into(), "id_global".into()]);
        let s = build_spec(&o, "T", &lightroom_cols(), &unique("id_global")).unwrap();
        assert_eq!(s.pk, vec!["id_local".to_string(), "id_global".to_string()]);
        assert_eq!(s.key_origin, KeyOrigin::Override);
        assert!(s
            .create_ddl()
            .contains(r#"PRIMARY KEY ("id_local", "id_global")"#));
    }

    #[test]
    fn an_empty_override_forces_keyless() {
        let mut o = opts();
        o.primary_keys.insert("T".into(), Vec::new());
        let s = build_spec(&o, "T", &lightroom_cols(), &unique("id_global")).unwrap();
        assert!(s.pk.is_empty());
        assert_eq!(s.key_origin, KeyOrigin::Keyless);
    }

    #[test]
    fn an_override_naming_an_unmirrored_column_is_an_error() {
        let mut o = opts();
        o.exclude_columns = vec!["T.xmp".into()];
        o.primary_keys.insert("T".into(), vec!["xmp".into()]);
        assert!(build_spec(&o, "T", &lightroom_cols(), &KeyCandidates::default()).is_err());
    }

    #[test]
    fn generated_columns_are_not_mirrored() {
        let mut cols = lightroom_cols();
        cols.push(SourceColumn {
            spec: ColumnSpec {
                name: "computed".into(),
                decl_type: "".into(),
                not_null: false,
            },
            pk_seq: 0,
            generated: true,
        });
        let s = build_spec(&opts(), "T", &cols, &KeyCandidates::default()).unwrap();
        assert!(!s.columns.iter().any(|c| c.name == "computed"));
        assert!(s.dropped_columns.contains(&"computed".to_string()));
    }

    #[test]
    fn excluding_every_column_is_an_error_not_an_empty_table() {
        let mut o = opts();
        o.exclude_columns = vec!["T.*".into()];
        assert!(build_spec(&o, "T", &lightroom_cols(), &KeyCandidates::default()).is_err());
    }

    #[test]
    fn table_filters_compose() {
        let mut o = opts();
        o.include_tables = vec!["Ag*".into()];
        o.exclude_tables = vec!["*Oz*".into()];
        assert!(wants_table(&o, "AgLibraryFile"));
        assert!(!wants_table(&o, "AgOzSpaceIds"));
        assert!(!wants_table(&o, "Adobe_images"));
    }
}
