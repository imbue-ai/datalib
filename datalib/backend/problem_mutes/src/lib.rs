//! Problem rows a person muted: "I have seen this, stop telling me". The
//! store's shape, its reads and writes over a pool someone else opened,
//! and the Manage counts: every step's problem rows less the muted ones,
//! with the problems grid's query for exactly those rows. Opening the
//! store to write it is the `unified_grid_and_search_index` applet's
//! (`applets/src/unified_grid_and_search_index/mutes.rs`), so this crate
//! links no ingest machinery and `datalib-http` can read the store through it.
//! The design: `README.md` beside this file.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use datalib_etl_macros::PortableTable;
use datalib_problems::{CountedBy, Severity};
use datalib_sql::sql;
use datalib_store_meta::{Migration, Shape};
use serde::Serialize;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

pub const APP_DIR: &str = "datalib_problem_mutes";
pub const STORE_FILE: &str = "mutes.doltlite_db";

pub fn store_path(data_root: &Path) -> PathBuf {
    datalib_runtime::layout::curated_dir(data_root)
        .join(APP_DIR)
        .join(STORE_FILE)
}

use datalib_decided_how::DecidedHow;

pub mod schema {
    use super::*;

    /// One muted problem, by the id `datalib_id::problem_id` mints from
    /// what names it. A problem that changes is a new id, and so unmuted.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, PortableTable)]
    #[portable_table(table = "mutes", primary_key = "problem_uuid")]
    pub struct MuteRow {
        #[col(sql = "TEXT")]
        pub problem_uuid: String,
        #[col(sql = "TEXT", enum)]
        pub decided_how: DecidedHow,
        /// The agent that muted it, for a row a person did not.
        #[col(sql = "TEXT")]
        pub agent: Option<String>,
        #[col(sql = "TEXT")]
        pub muted_at_utc: String,
        #[col(sql = "TEXT")]
        pub tz_offset: Option<String>,
    }
}

pub use schema::MuteRow;

pub const DDL: &[&str] = &[schema::DDL[0].1];

/// The store's migration ladder (etl/README.md §"The migration ladder"),
/// which its writer's open climbs.
pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "a mute's maker is its decided_how, as in every curated store",
    apply: |conn| {
        Box::pin(async move {
            sql!(
                "problem_mutes.migrate.name_decided_how",
                "ALTER TABLE mutes RENAME COLUMN muted_how TO decided_how"
            )
            .query()
            .execute(&mut *conn)
            .await
            .context("rename mutes.muted_how to decided_how")?;
            Ok(())
        })
    },
}];

/// What this crate's reader relies on of the shape the writer's open
/// records (`doltlite_raw::curated_shape(DDL, LADDER)`, which a test in
/// the applet holds this to): the tables and this store's rung. The
/// rung of the framework's shared ladder is left at 0, on both sides of
/// the check: a curated store holds none of the shared tables, and the
/// ladder lives in `etl`, which this crate does not link.
pub fn shape() -> Shape {
    Shape {
        tables: datalib_store_meta::schema_hash(
            std::iter::once(datalib_store_meta::DDL).chain(DDL.iter().copied()),
        ),
        indexes: None,
        versions: datalib_store_meta::Versions {
            schema: datalib_store_meta::ladder::top(LADDER),
            shared: 0,
        },
    }
}

/// `recorded` with the shared ladder's rung left at 0, as [`shape`] has it.
pub fn without_shared_rung(mut recorded: Shape) -> Shape {
    recorded.versions.shared = 0;
    recorded
}

/// Every mute, by problem id.
pub async fn read_all(pool: &SqlitePool) -> Result<HashMap<String, MuteRow>> {
    let rows = sql!(
        "problem_mutes.list_mutes",
        "SELECT problem_uuid, decided_how, agent, muted_at_utc, tz_offset FROM mutes"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read the mutes")?;
    let mut out = HashMap::new();
    for r in rows {
        let how: String = r.try_get("decided_how")?;
        let row = MuteRow {
            problem_uuid: r.try_get("problem_uuid")?,
            decided_how: DecidedHow::parse(&how)
                .with_context(|| format!("mutes.decided_how: unknown spelling {how:?}"))?,
            agent: r.try_get("agent")?,
            muted_at_utc: r.try_get("muted_at_utc")?,
            tz_offset: r.try_get("tz_offset")?,
        };
        out.insert(row.problem_uuid.clone(), row);
    }
    Ok(out)
}

/// Mutes `ids`, keeping the stamp of any already muted: muting again
/// says nothing new. Writes on the pool's branch; the caller commits.
pub async fn mute(
    pool: &SqlitePool,
    ids: &[String],
    how: DecidedHow,
    agent: Option<&str>,
    now: &datalib_time::StoredStamp,
) -> Result<()> {
    sql!(
        "problem_mutes.insert_mutes",
        "INSERT INTO mutes (problem_uuid, decided_how, agent, muted_at_utc, tz_offset) \
         SELECT value, ?, ?, ?, ? FROM json_each(?) WHERE true \
         ON CONFLICT (problem_uuid) DO NOTHING"
    )
    .query()
    .bind(how.as_str())
    .bind(agent)
    .bind(&now.utc)
    .bind(now.tz_offset.as_deref())
    .bind(serde_json::to_string(ids)?)
    .execute(pool)
    .await
    .context("mute")?;
    Ok(())
}

/// Unmutes `ids`; one not muted is left alone. The caller commits.
pub async fn unmute(pool: &SqlitePool, ids: &[String]) -> Result<()> {
    sql!(
        "problem_mutes.delete_mutes",
        "DELETE FROM mutes WHERE problem_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(ids)?)
    .execute(pool)
    .await
    .context("unmute")?;
    Ok(())
}

/// Every muted id as the store last published it, for a process that
/// does not write it: read-only, at `main`'s head. No store, or nothing
/// published yet, is no mutes; a store in another shape is refused until
/// its writer's open climbs it.
pub async fn read_published(data_root: &Path) -> Result<HashMap<String, MuteRow>> {
    let path = store_path(data_root);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let head = {
        let pool = datalib_pin::open_reader(&path).await?;
        let head = datalib_pin::head(&pool).await;
        pool.close().await;
        head?
    };
    let Some(pin) = head else {
        return Ok(HashMap::new());
    };
    let pool = datalib_pin::open_at(&path, &pin).await?;
    let mutes = read_shaped(&path, &pool).await;
    pool.close().await;
    mutes
}

async fn read_shaped(path: &Path, pool: &SqlitePool) -> Result<HashMap<String, MuteRow>> {
    let have = datalib_store_meta::read(pool)
        .await?
        .map(|m| without_shared_rung(m.shape()));
    datalib_store_meta::require_recorded(path, None, have, &shape())?;
    read_all(pool).await
}

/// Errors and warnings, as a count is kept. An `info` row is in no count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub errors: i64,
    pub warnings: i64,
}

impl Tally {
    fn add(&mut self, severity: Severity, n: i64) {
        match severity {
            Severity::Error => self.errors += n,
            Severity::Warning => self.warnings += n,
            Severity::Info => {}
        }
    }

    pub fn is_empty(self) -> bool {
        self == Tally::default()
    }

    /// Each kind less `other`'s, never below zero.
    fn less(self, other: Tally) -> Tally {
        Tally {
            errors: (self.errors - other.errors).max(0),
            warnings: (self.warnings - other.warnings).max(0),
        }
    }
}

/// Whose count a row is in: a source's download or render, or
/// `(None, Index)` for the index's own rows, which the index's row counts
/// whatever source they are about.
pub type Counter = (Option<String>, CountedBy);

pub fn counter_of(source_id: &str, by: CountedBy) -> Counter {
    match by {
        CountedBy::Index => (None, CountedBy::Index),
        by => (Some(source_id.to_string()), by),
    }
}

/// One counter's rows: those a person has not muted, which
/// are the number shown, and those they have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counted {
    pub shown: Tally,
    pub muted: Tally,
}

/// Whose rows a step's are, by its function: a source's download,
/// render, time series and occurrences, and the grid index's own. Every
/// other step writes no rows.
pub fn counter_of_step(step: &str) -> Option<Counter> {
    let (group, function) = step.rsplit_once('/')?;
    let by = match function {
        "ingest" => CountedBy::Download,
        "render_markdown" => CountedBy::Render,
        "render_time_series" => CountedBy::TimeSeries,
        "render_occurrences" => CountedBy::Occurrences,
        "unified_grid_and_search_index" => CountedBy::Index,
        _ => return None,
    };
    Some(counter_of(group, by))
}

/// The error and warning rows of `tallies`, counted by whose they are
/// ([`CountedBy::of`]) and whether a person muted them.
pub fn count_tallies(tallies: &datalib_step_problems::Tallies) -> HashMap<Counter, Counted> {
    let mut out: HashMap<Counter, Counted> = HashMap::new();
    for (t, (rows, muted)) in tallies {
        let own_key = if t.index_own {
            datalib_problems::INDEX_OWN_SCOPE_KEY
        } else {
            ""
        };
        let by = CountedBy::of(t.stage, t.scope_kind, own_key);
        let entry = out.entry(counter_of(&t.source_id, by)).or_default();
        entry.muted.add(t.severity, *muted);
        entry.shown.add(t.severity, rows - muted);
    }
    out
}

/// The steps running now, by id, each with the errors and warnings it
/// has reported of its own stores in this run (`problems{severity=…}`,
/// which a download sends at each seal and a render at each
/// checkpoint), or `None` before its first report.
pub type Writing = HashMap<String, Option<Tally>>;

/// [`count_tallies`] over every step's counts, where a step that is
/// writing its stores counts what it reported of them rather than what
/// the last count found: its number less the rows of it that count found
/// muted. Before its first report, it counts what that count found.
pub fn count_steps(
    steps: &[datalib_step_problems::CountOfStep],
    writing: &Writing,
) -> HashMap<Counter, Counted> {
    let mut out: HashMap<Counter, Counted> = HashMap::new();
    let mut sum_into = |counts: HashMap<Counter, Counted>| {
        for (counter, counted) in counts {
            let entry = out.entry(counter).or_default();
            for (sum, add) in [
                (&mut entry.shown, counted.shown),
                (&mut entry.muted, counted.muted),
            ] {
                sum.errors += add.errors;
                sum.warnings += add.warnings;
            }
        }
    };
    for step in steps {
        sum_into(count_tallies(&step.tallies));
        if !step.held_back {
            continue;
        }
        let mut held = count_tallies(&step.as_last_counted);
        let reported = writing.get(&step.step_id).copied().flatten();
        if let (Some(reported), Some(own)) = (reported, counter_of_step(&step.step_id)) {
            let entry = held.entry(own).or_default();
            entry.shown = reported.less(entry.muted);
        }
        sum_into(held);
    }
    out
}

/// The last count of one data root, which a caller that was waiting
/// while it was made takes instead of making its own.
struct LastRead {
    writing: std::collections::BTreeSet<String>,
    finished: std::time::Instant,
    steps: Arc<Vec<datalib_step_problems::CountOfStep>>,
}

type Slot = Arc<tokio::sync::Mutex<Option<LastRead>>>;

/// One slot per data root. The Manage rows and every chip ask for the
/// counts on each refresh, often at the same moment, and each count of
/// the stores is the same count: the first caller makes it while the
/// others wait, and they take it.
static LAST_READ: std::sync::Mutex<BTreeMap<PathBuf, Slot>> =
    std::sync::Mutex::new(BTreeMap::new());

async fn read_once(
    data_root: &Path,
    writing: std::collections::BTreeSet<String>,
) -> Result<Arc<Vec<datalib_step_problems::CountOfStep>>> {
    let arrived = std::time::Instant::now();
    let slot = LAST_READ
        .lock()
        .expect("unpoisoned")
        .entry(data_root.to_path_buf())
        .or_default()
        .clone();
    let mut last = slot.lock().await;
    if let Some(l) = last.as_ref() {
        if l.finished > arrived && l.writing == writing {
            return Ok(l.steps.clone());
        }
    }
    let muted: HashSet<String> = read_published(data_root).await?.into_keys().collect();
    let steps =
        datalib_step_problems::counts_of_steps_but_writing(data_root, &writing, &muted).await;
    datalib_step_problems::say_unread(&steps);
    let steps = Arc::new(steps);
    *last = Some(LastRead {
        writing,
        finished: std::time::Instant::now(),
        steps: steps.clone(),
    });
    Ok(steps)
}

/// [`count_steps`] over every step's problems, each counted where its
/// step keeps it (`datalib_step_problems::counts_of_steps_but_writing`),
/// less the muted. Callers that ask at once share one count.
pub async fn counts(
    data_root: &Path,
    writing: &Writing,
) -> Result<Option<HashMap<Counter, Counted>>> {
    let steps = read_once(data_root, writing.keys().cloned().collect()).await?;
    Ok(Some(count_steps(&steps, writing)))
}

/// What every query below ends in: a count leaves out info rows and
/// muted ones.
const COUNTED_ONLY: &str = "-severity:info muted:no";

/// Every counter a source has: whose rows a source's steps find.
const SOURCE_COUNTERS: [CountedBy; 4] = [
    CountedBy::Download,
    CountedBy::Render,
    CountedBy::TimeSeries,
    CountedBy::Occurrences,
];

/// The problems grid's query for exactly the rows a counter shows.
pub fn query(counter: &Counter) -> String {
    match counter {
        (_, CountedBy::Index) => format!(
            "scope:entity doc:{} {COUNTED_ONLY}",
            datalib_problems::INDEX_OWN_SCOPE_KEY
        ),
        (Some(source), by) => {
            source_query(source, &[*by]).expect("one source counter always has a query")
        }
        (None, by) => unreachable!("a {by:?} count is always a source's"),
    }
}

/// The query for the rows of `source` that the counters `bys` show
/// together. The search bar has no `OR`, so a set holding the render's
/// is the source's rows less the stages of the counters it lacks, and
/// any other set must be one counter. `None` when no query names them.
fn source_query(source: &str, bys: &[CountedBy]) -> Option<String> {
    let stages: String = if bys.contains(&CountedBy::Render) {
        SOURCE_COUNTERS
            .iter()
            .filter(|by| !bys.contains(by))
            .flat_map(|by| by.own_stages())
            .map(|stage| format!(" -stage:{}", stage.as_str()))
            .collect()
    } else {
        match bys {
            [one] => one
                .own_stages()
                .iter()
                .map(|stage| format!(" stage:{}", stage.as_str()))
                .collect(),
            _ => return None,
        }
    };
    Some(format!(
        "source:{source}{stages} -doc:{} {COUNTED_ONLY}",
        datalib_problems::INDEX_OWN_SCOPE_KEY
    ))
}

/// The query for the rows a group's counters show together: one
/// counter's, or several of one source's that one query names. `None`
/// for any other mix.
pub fn group_query(counters: &[Counter]) -> Option<String> {
    let mut counters: Vec<&Counter> = counters.iter().collect();
    counters.sort_by_key(|(s, by)| (s.clone(), *by as u8));
    counters.dedup();
    match counters.as_slice() {
        [] => None,
        [one] => Some(query(one)),
        [(Some(source), _), ..] => {
            let mut bys = Vec::new();
            for (s, by) in &counters {
                if s.as_deref() != Some(source.as_str()) || *by == CountedBy::Index {
                    return None;
                }
                bys.push(*by);
            }
            source_query(source, &bys)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_problems::{
        Outcome, Problem, ProblemRow, Reason, Scope, Stage, INDEX_OWN_SCOPE_KEY,
    };

    use datalib_sql::{test_sql_id, Sql};
    #[test]
    fn a_group_query_names_one_counter_or_one_source() {
        let c = |s: Option<&str>, by| (s.map(str::to_string), by);
        let download = c(Some("enterprise"), CountedBy::Download);
        let render = c(Some("enterprise"), CountedBy::Render);
        assert_eq!(
            group_query(std::slice::from_ref(&render)),
            Some(query(&render))
        );
        assert_eq!(
            query(&render),
            "source:enterprise -stage:fetch -stage:time_series -stage:occurrences \
             -doc:render_store -severity:info muted:no"
        );
        assert_eq!(
            group_query(&[render.clone(), download.clone()]).as_deref(),
            Some(
                "source:enterprise -stage:time_series -stage:occurrences -doc:render_store \
                 -severity:info muted:no"
            )
        );
        let series = c(Some("enterprise"), CountedBy::TimeSeries);
        assert_eq!(
            query(&series),
            "source:enterprise stage:time_series -doc:render_store -severity:info muted:no"
        );
        assert_eq!(
            group_query(&[download.clone(), render.clone(), series.clone()]).as_deref(),
            Some("source:enterprise -stage:occurrences -doc:render_store -severity:info muted:no")
        );
        assert_eq!(
            group_query(&[download.clone(), series]),
            None,
            "no query names two stages without the render's"
        );
        assert_eq!(
            group_query(&[download, c(Some("defiant"), CountedBy::Render)]),
            None
        );
        assert_eq!(group_query(&[]), None);
    }

    async fn plain(path: &Path) -> SqlitePool {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap()
    }

    /// Muting again keeps the first stamp, and unmuting removes only what
    /// it names.
    #[tokio::test]
    async fn mute_and_unmute_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let pool = plain(&dir.path().join("m.sqlite")).await;
        Sql::dynamic(test_sql_id!(), DDL[0])
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let first = datalib_time::split_stamp("2370-01-01T00:00:00+02:00");
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        mute(&pool, &ids(&["a", "b"]), DecidedHow::Manual, None, &first)
            .await
            .unwrap();
        let later = datalib_time::split_stamp("2370-02-01T00:00:00+02:00");
        mute(
            &pool,
            &ids(&["b", "c"]),
            DecidedHow::Agent,
            Some("data"),
            &later,
        )
        .await
        .unwrap();
        let all = read_all(&pool).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(
            all["b"].muted_at_utc, first.utc,
            "muting again says nothing new"
        );
        assert_eq!(all["b"].decided_how, DecidedHow::Manual);
        assert_eq!(all["c"].agent.as_deref(), Some("data"));
        assert_eq!(all["a"].tz_offset.as_deref(), Some("+02:00"));
        unmute(&pool, &ids(&["a", "z"])).await.unwrap();
        let mut left: Vec<String> = read_all(&pool).await.unwrap().into_keys().collect();
        left.sort();
        assert_eq!(left, ["b", "c"]);
        pool.close().await;
    }

    /// Rows written to a step's own file, through the writer every step
    /// uses, and counted where they are kept.
    async fn counted_in_step_file(
        rows: Vec<ProblemRow>,
        muted: &HashSet<String>,
    ) -> HashMap<Counter, Counted> {
        let dir = tempfile::tempdir().unwrap();
        let stamp = datalib_time::split_stamp("2370-01-01T00:00:00+02:00");
        let mut file =
            datalib_step_problems::StepFile::open(dir.path(), "enterprise/render_markdown", stamp)
                .await
                .unwrap();
        file.record(rows).await.unwrap();
        file.finish(&[], datalib_step_problems::Ended::Succeeded)
            .await
            .unwrap();
        let steps = datalib_step_problems::counts_of_steps_but_writing(
            dir.path(),
            &Default::default(),
            muted,
        )
        .await;
        count_steps(&steps, &Writing::new())
    }

    /// Each row is counted against the step that found it, a muted one
    /// apart, an info row nowhere, and a mute of a row no step holds any
    /// more counts nothing.
    #[tokio::test]
    async fn rows_are_counted_by_whose_they_are_and_whether_muted() {
        assert!(counted_in_step_file(Vec::new(), &HashSet::new())
            .await
            .is_empty());
        let row = |source: &str, stage, scope, severity, sample: &str| {
            ProblemRow::new(
                source,
                stage,
                scope,
                None,
                Outcome::Dropped,
                Problem::record(Reason::RenderFailed, sample).severity(severity),
                None,
            )
        };
        let fetch = row(
            "enterprise",
            Stage::Fetch,
            Scope::Entity("logs:1"),
            Severity::Error,
            "a",
        );
        let parse = row(
            "enterprise",
            Stage::Parse,
            Scope::Entity("logs:2"),
            Severity::Warning,
            "b",
        );
        let info = row(
            "enterprise",
            Stage::Render,
            Scope::Markdown("md-1"),
            Severity::Info,
            "c",
        );
        let unreadable = row(
            "defiant",
            Stage::Render,
            Scope::Entity(INDEX_OWN_SCOPE_KEY),
            Severity::Warning,
            "d",
        );
        let muted = HashSet::from([parse.problem_uuid.clone(), "fixed-since".to_string()]);
        let counted = counted_in_step_file(vec![fetch, parse, info, unreadable], &muted).await;
        let t = |errors, warnings| Tally { errors, warnings };
        assert_eq!(
            counted[&counter_of("enterprise", CountedBy::Download)],
            Counted {
                shown: t(1, 0),
                muted: t(0, 0)
            }
        );
        assert_eq!(
            counted[&counter_of("enterprise", CountedBy::Render)],
            Counted {
                shown: t(0, 0),
                muted: t(0, 1)
            }
        );
        assert_eq!(
            counted[&(None, CountedBy::Index)],
            Counted {
                shown: t(0, 1),
                muted: t(0, 0)
            }
        );
        assert_eq!(counted.len(), 3, "{counted:?}");
    }

    /// A root with no store has no mutes, and making none is the reader's
    /// whole job: it must never create the file.
    #[tokio::test]
    async fn a_root_with_no_store_has_no_mutes_and_gets_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_published(dir.path()).await.unwrap().is_empty());
        assert_eq!(
            counts(dir.path(), &Writing::new()).await.unwrap(),
            Some(HashMap::new())
        );
        assert!(!store_path(dir.path()).exists());
    }

    fn warning(source: &str, stage: Stage, key: &str) -> ProblemRow {
        ProblemRow::new(
            source,
            stage,
            Scope::Entity(key),
            None,
            Outcome::Dropped,
            Problem::record(Reason::RenderFailed, key).severity(Severity::Warning),
            None,
        )
    }

    fn tallied(rows: &[(&ProblemRow, bool)]) -> datalib_step_problems::Tallies {
        let mut out = datalib_step_problems::Tallies::new();
        for (row, muted) in rows {
            let e = out
                .entry(datalib_step_problems::Tallied {
                    source_id: row.source_id.clone(),
                    stage: row.stage,
                    scope_kind: row.scope_kind,
                    index_own: false,
                    severity: row.severity,
                })
                .or_default();
            e.0 += 1;
            e.1 += i64::from(*muted);
        }
        out
    }

    fn of_step(
        step: &str,
        tallies: datalib_step_problems::Tallies,
        last: datalib_step_problems::Tallies,
    ) -> datalib_step_problems::CountOfStep {
        datalib_step_problems::CountOfStep {
            step_id: step.into(),
            tallies,
            held_back: !last.is_empty(),
            as_last_counted: last,
            ..Default::default()
        }
    }

    /// A step writing its store counts what it reported this run, less
    /// the rows the last count found muted; before it reports, the rows
    /// that count found; and a step at rest counts its rows as before.
    #[test]
    fn a_writing_step_counts_its_report_less_what_was_muted() {
        let t = |errors, warnings| Tally { errors, warnings };
        let muted_one = warning("enterprise", Stage::Fetch, "logs:1");
        let other = warning("enterprise", Stage::Fetch, "logs:2");
        let render = warning("enterprise", Stage::Parse, "logs:3");
        let steps = [
            of_step(
                "enterprise/ingest",
                Default::default(),
                tallied(&[(&muted_one, true), (&other, false)]),
            ),
            of_step(
                "enterprise/render_markdown",
                tallied(&[(&render, false)]),
                Default::default(),
            ),
        ];
        let download = counter_of("enterprise", CountedBy::Download);
        let rendered = counter_of("enterprise", CountedBy::Render);
        let at_rest_render = Counted {
            shown: t(0, 1),
            muted: t(0, 0),
        };

        let before_report =
            count_steps(&steps, &Writing::from([("enterprise/ingest".into(), None)]));
        assert_eq!(
            before_report[&download],
            Counted {
                shown: t(0, 1),
                muted: t(0, 1)
            }
        );
        assert_eq!(before_report[&rendered], at_rest_render);

        let reported = count_steps(
            &steps,
            &Writing::from([("enterprise/ingest".into(), Some(t(2, 5)))]),
        );
        assert_eq!(
            reported[&download],
            Counted {
                shown: t(2, 4),
                muted: t(0, 1)
            },
            "the report's warnings less the one muted"
        );
        assert_eq!(
            reported[&rendered], at_rest_render,
            "a step at rest is its rows"
        );
    }

    /// The Manage rows and the chips each asked for the counts on every
    /// refresh, at the same moment, and each opened every store. Callers
    /// that ask while a read is being made share it.
    #[tokio::test]
    async fn callers_that_ask_at_once_share_one_read() {
        let dir = tempfile::tempdir().unwrap();
        let step = "enterprise/render_markdown";
        let stamp = datalib_time::split_stamp("2370-01-01T00:00:00+02:00");
        let mut file = datalib_step_problems::StepFile::open(dir.path(), step, stamp)
            .await
            .unwrap();
        file.record(vec![warning("enterprise", Stage::Parse, "logs:1")])
            .await
            .unwrap();
        file.finish(&[], datalib_step_problems::Ended::Succeeded)
            .await
            .unwrap();
        let path = datalib_step_problems::file_of(dir.path(), step);

        let none = Writing::new();
        let (a, b) = tokio::join!(counts(dir.path(), &none), counts(dir.path(), &none));
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(datalib_step_problems::times_opened(&path), 1);
    }
}
