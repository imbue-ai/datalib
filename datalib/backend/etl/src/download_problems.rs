//! Problems a run has that are not about one record: a configured entry
//! the upstream does not have, a listing that did not come back as an
//! enumeration, a phase that failed wholesale.
//!
//! Distinct from the per-item transient failures `FetchSummary` counts as
//! `errors` and `record_object_error` pins to the record. These are about
//! the run's shape, so they are keyed by what failed rather than by a
//! record, and a run's set replaces the last one's whole: a corrected
//! config, or a listing that answers again, clears its row.
//!
//! Reporting one must not fail the run. A misspelling in a five-entry
//! list costs that entry and nothing else, the same way a config entry
//! the loader cannot use costs that entry and nothing else.

use datalib_sql::{sql, sql_id, Sql};
use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ProblemReason {
    /// The upstream has nothing by that name.
    NotFound,
    /// It exists, but this credential cannot read it.
    Forbidden,
    /// The run did not use it: another setting takes its place.
    Ignored,
}

impl ProblemReason {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProblem {
    /// The config key that named it, e.g. `only_extract_labels`.
    pub setting: String,
    /// The value, spelled the way the config spelled it.
    pub value: String,
    pub reason: ProblemReason,
    /// What upstream said, or what the reader should do about it.
    pub detail: String,
}

impl DownloadProblem {
    pub fn not_found(setting: &str, value: &str, detail: impl Into<String>) -> Self {
        Self {
            setting: setting.to_string(),
            value: value.to_string(),
            reason: ProblemReason::NotFound,
            detail: detail.into(),
        }
    }

    pub fn forbidden(setting: &str, value: &str, detail: impl Into<String>) -> Self {
        Self {
            setting: setting.to_string(),
            value: value.to_string(),
            reason: ProblemReason::Forbidden,
            detail: detail.into(),
        }
    }

    pub fn ignored(setting: &str, value: &str, detail: impl Into<String>) -> Self {
        Self {
            setting: setting.to_string(),
            value: value.to_string(),
            reason: ProblemReason::Ignored,
            detail: detail.into(),
        }
    }
}

/// A warning for each of `unused` the config set, when `named_by` names
/// what to fetch and so leaves those settings nothing to do: `since`
/// beside a list of conversation ids.
pub fn ignored_beside(named_by: &str, unused: &[(&str, Option<String>)]) -> Vec<DownloadProblem> {
    let detail = format!(
        "{named_by} names what to fetch, so no listing runs and this setting does nothing; \
         remove one of the two"
    );
    unused
        .iter()
        .filter_map(|(setting, value)| {
            value
                .as_deref()
                .map(|v| DownloadProblem::ignored(setting, v, detail.clone()))
        })
        .collect()
}

/// What a configured list of names resolved to.
#[derive(Debug)]
pub struct Resolution<T> {
    pub resolved: Vec<T>,
    pub problems: Vec<DownloadProblem>,
}

impl<T> Default for Resolution<T> {
    fn default() -> Self {
        Self {
            resolved: Vec::new(),
            problems: Vec::new(),
        }
    }
}

impl<T> Resolution<T> {
    /// Every configured entry missed.
    ///
    /// The caller has to decide what that means, because it depends on
    /// what an empty result does downstream. For a *filter* it is
    /// usually fatal: an empty filter means "everything", so falling
    /// through would mirror the whole account the config was narrowing.
    pub fn nothing_resolved(&self) -> bool {
        self.resolved.is_empty() && !self.problems.is_empty()
    }
}

/// Resolve a configured list against what upstream actually has,
/// keeping the entries that resolve and recording the ones that do not.
///
/// `lookup` returns `Err(detail)` for a miss, where `detail` says what
/// the reader should do — usually the list of valid names.
///
/// Never returns an error itself. One misspelling costs that entry, the
/// same way a config entry the loader cannot use costs that entry and
/// nothing else.
pub fn resolve_configured<T, F>(setting: &str, specs: &[String], mut lookup: F) -> Resolution<T>
where
    F: FnMut(&str) -> Result<T, String>,
{
    let mut out = Resolution::default();
    for spec in specs {
        match lookup(spec) {
            Ok(v) => out.resolved.push(v),
            Err(detail) => out
                .problems
                .push(DownloadProblem::not_found(setting, spec, detail)),
        }
    }
    out
}

/// The sweep key's prefix of a configured entry's row: every row
/// [`report`] writes, and only those, so a run's report can replace the
/// last one's whole.
const CONFIG_PREFIX: &str = "config:";

/// What a run could not do as a whole. Each variant is a sweep-key
/// prefix, so a run that reaches its end can replace the last run's rows
/// of every kind at once.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum RunProblemKind {
    /// A listing that did not come back as an enumeration — not an
    /// array, nothing at all, or a page walk that stopped on an error —
    /// so absence from it means nothing and the stored rows were left
    /// alone. What is stored is stale until it lists again.
    Listing,
    /// A whole phase of the run failed before it did its work; the
    /// other phases ran.
    Phase,
}

impl RunProblemKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    fn key_prefix(self) -> String {
        format!("{}:", self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunProblem {
    pub kind: RunProblemKind,
    /// The listing or phase, as the provider names it: `workouts`,
    /// `devices`, `weight`.
    pub name: String,
    /// What went wrong, in the words of the error.
    pub detail: String,
    pub reason: datalib_problems::Reason,
    pub severity: datalib_problems::Severity,
}

impl RunProblem {
    fn new(
        kind: RunProblemKind,
        name: &str,
        detail: impl Into<String>,
        reason: datalib_problems::Reason,
        severity: datalib_problems::Severity,
    ) -> Self {
        Self {
            kind,
            name: name.to_string(),
            detail: detail.into(),
            reason,
            severity,
        }
    }

    pub fn listing(name: &str, detail: impl Into<String>) -> Self {
        use datalib_problems::{Reason, Severity};
        Self::new(
            RunProblemKind::Listing,
            name,
            detail,
            Reason::FetchFailed,
            Severity::Error,
        )
    }

    /// A listing that was answered and still is not the whole: the service
    /// cuts it off however it is asked, the config limits it, or it names
    /// something it does not identify. A warning, where a listing that
    /// failed is an error and ends the step `incomplete`: nothing failed
    /// that a later attempt could mend, but what it would not list is not
    /// in the mirror.
    pub fn listing_cut_off(name: &str, detail: impl Into<String>) -> Self {
        use datalib_problems::{Reason, Severity};
        Self::new(
            RunProblemKind::Listing,
            name,
            detail,
            Reason::FetchFailed,
            Severity::Warning,
        )
    }

    pub fn phase(name: &str, detail: impl Into<String>) -> Self {
        use datalib_problems::{Reason, Severity};
        Self::new(
            RunProblemKind::Phase,
            name,
            detail,
            Reason::FetchFailed,
            Severity::Error,
        )
    }

    /// A listing the service refused this credential: an org, a
    /// workspace, a scope the token does not reach. A warning, since the
    /// reader can act on it (ask for access).
    pub fn forbidden(name: &str, detail: impl Into<String>) -> Self {
        use datalib_problems::{Reason, Severity};
        Self::new(
            RunProblemKind::Listing,
            name,
            detail,
            Reason::Forbidden,
            Severity::Warning,
        )
    }

    /// A listing the run did not ask for, because the service refused
    /// this credential recently and a refusal does not pass by
    /// itself. Only `info`: nothing failed this run, and a warning every
    /// sync about a call the token was never going to be allowed reads
    /// as something broken.
    pub fn not_asked(name: &str, detail: impl Into<String>) -> Self {
        use datalib_problems::{Reason, Severity};
        Self::new(
            RunProblemKind::Listing,
            name,
            detail,
            Reason::Forbidden,
            Severity::Info,
        )
    }

    pub fn key(&self) -> ProblemKey {
        ProblemKey(format!("{}{}", self.kind.key_prefix(), self.name))
    }
}

/// One record a download could not fetch, named by the id **upstream**
/// uses for it.
///
/// The other way to report this is
/// [`crate::doltlite_raw::record_object_error`], and it is the right one
/// wherever the record has a `_bookkeeping` sidecar to stamp. This is
/// for the case that has none: a fetch that fails never reaches the
/// point of minting an id in our own keyspace, so the only name the run
/// has for it is the one upstream gave. Gmail is the example —
/// `gmail_messages` maps Gmail's id to the row it produced, and a
/// message that would not fetch produced none.
#[derive(Debug, Clone)]
pub struct RecordProblem {
    /// The raw table the id belongs to, e.g. `gmail_messages`.
    pub table: String,
    /// Upstream's id.
    pub id: String,
    /// What upstream said.
    pub detail: String,
    pub reason: datalib_problems::Reason,
    pub severity: datalib_problems::Severity,
}

/// The `scope_key` of a problem a download writes. Only this module makes
/// one, so a raw store's problems are keyed in the few shapes it spells:
/// a record's is `<table>:<id>` ([`ProblemKey::record`]), whoever reports it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProblemKey(String);

impl ProblemKey {
    pub fn record(table: &str, id: &str) -> Self {
        Self(format!("{table}:{id}"))
    }

    /// The start every [`ProblemKey::record`] key of `table` shares.
    pub fn records_of(table: &str) -> String {
        format!("{table}:")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ProblemKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Delete the fetch problems keyed `key`, returning them so the rows that
/// replace them can keep their stamps ([`write_fetch_problems`]).
pub async fn take_fetch_problems(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    key: &ProblemKey,
) -> anyhow::Result<Vec<datalib_problems::ProblemRow>> {
    use anyhow::Context as _;
    use datalib_problems::{ProblemRow, ScopeKind, Stage};
    let earlier = sql!(
        "etl.download_problems.find_fetch_problems",
        "SELECT * FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key = ? AND stage = ?"
    )
    .query()
    .bind(ScopeKind::Entity.as_str())
    .bind(key.as_str())
    .bind(Stage::Fetch.as_str())
    .fetch_all(&mut **tx)
    .await
    .with_context(|| format!("read the fetch problems of {key}"))?
    .iter()
    .map(ProblemRow::from_row)
    .collect::<anyhow::Result<Vec<_>>>()?;
    sql!(
        "etl.download_problems.delete_fetch_problems",
        "DELETE FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key = ? AND stage = ?"
    )
    .query()
    .bind(ScopeKind::Entity.as_str())
    .bind(key.as_str())
    .bind(Stage::Fetch.as_str())
    .execute(&mut **tx)
    .await
    .with_context(|| format!("clear the fetch problems of {key}"))?;
    Ok(earlier)
}

/// Write the fetch problems keyed `key`, those sharing an id folded into
/// one ([`datalib_problems::one_per_id`]), each stamped against the row
/// with its id that [`take_fetch_problems`] took from under it.
pub async fn write_fetch_problems(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    key: &ProblemKey,
    outcome: datalib_problems::Outcome,
    problems: impl IntoIterator<Item = datalib_problems::Problem>,
    earlier: &[datalib_problems::ProblemRow],
    now: &datalib_time::IsoOffsetTimestamp,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use datalib_problems::{one_per_id, ProblemRow, Scope, Stage};
    use datalib_table::BulkUpsertable as _;
    let (now, tz_offset) = now.to_utc_and_offset();
    let rows = one_per_id(problems.into_iter().map(|problem| {
        ProblemRow::new(
            datalib_problems::step_source(),
            Stage::Fetch,
            Scope::Entity(key.as_str()),
            None,
            outcome,
            problem,
            None,
        )
    }));
    let sql = Sql::dynamic(
        sql_id!("etl.download_problems.insert_fetch_problem"),
        crate::bulk::insert_sql::<ProblemRow>(),
    );
    for row in rows {
        let before = earlier.iter().find(|e| e.problem_uuid == row.problem_uuid);
        let row = row.stamped(before, &now, Some(&tz_offset));
        // Audited: `sql` is built from `ProblemRow`'s associated consts,
        // never from row data; all values bound.
        row.bind_into(sql.query())
            .execute(&mut **tx)
            .await
            .with_context(|| format!("record the fetch problem of {key}"))?;
        if row.is_news(before) {
            datalib_problems::note_recorded([&row]);
        }
    }
    Ok(())
}

/// The ids of `table`'s records that have a fetch problem.
pub async fn ids_with_fetch_problems(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
) -> anyhow::Result<Vec<String>> {
    use anyhow::Context as _;
    use datalib_problems::{ScopeKind, Stage};
    let prefix = ProblemKey::records_of(table);
    let end = crate::key_range::prefix_end(&prefix).context("a prefix with an end")?;
    let keys: Vec<String> = sql!(
        "etl.download_problems.list_fetch_problems_of_table",
        "SELECT scope_key FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key >= ? AND scope_key < ? AND stage = ?"
    )
    .query_scalar()
    .bind(ScopeKind::Entity.as_str())
    .bind(&prefix)
    .bind(&end)
    .bind(Stage::Fetch.as_str())
    .fetch_all(conn)
    .await
    .with_context(|| format!("list the fetch problems of {table}"))?;
    Ok(keys
        .into_iter()
        .map(|k| k[prefix.len()..].to_string())
        .collect())
}

/// Delete every problem about the records `ids` of `table`, as when the
/// records themselves go. Returns how many rows went.
pub async fn delete_record_problems(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    ids: &[impl AsRef<str>],
) -> anyhow::Result<u64> {
    use anyhow::Context as _;
    if ids.is_empty() {
        return Ok(0);
    }
    let keys: Vec<ProblemKey> = ids
        .iter()
        .map(|id| ProblemKey::record(table, id.as_ref()))
        .collect();
    let keys: Vec<&str> = keys.iter().map(ProblemKey::as_str).collect();
    let done = sql!(
        "etl.download_problems.delete_problems_of_records",
        "DELETE FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(datalib_problems::ScopeKind::Entity.as_str())
    .bind(serde_json::to_string(&keys)?)
    .execute(conn)
    .await
    .with_context(|| format!("delete the problems of {} {table} records", ids.len()))?;
    Ok(done.rows_affected())
}

/// What became of a record a download did not get: still in the mirror
/// as an earlier fetch left it, or not in the mirror at all.
pub fn not_fetched_outcome(held_before: bool) -> datalib_problems::Outcome {
    if held_before {
        datalib_problems::Outcome::Ok
    } else {
        datalib_problems::Outcome::Dropped
    }
}

impl RecordProblem {
    pub fn new(table: &str, id: &str, detail: impl Into<String>) -> Self {
        Self {
            table: table.to_string(),
            id: id.to_string(),
            detail: detail.into(),
            reason: datalib_problems::Reason::FetchFailed,
            severity: datalib_problems::Severity::Error,
        }
    }

    /// A record a limit in the config said not to read. A warning: nothing
    /// failed, but the record is not in the mirror.
    pub fn over_size_limit(table: &str, id: &str, detail: impl Into<String>) -> Self {
        Self {
            reason: datalib_problems::Reason::OverSizeLimit,
            severity: datalib_problems::Severity::Warning,
            ..Self::new(table, id, detail)
        }
    }

    fn key(&self) -> ProblemKey {
        ProblemKey::record(&self.table, &self.id)
    }
}

/// An entry the download read and chose not to store: no usable key, or
/// a kind the mirror does not hold. Named by `entry`, whatever names it
/// stably in the export (a URL, the entry's own text); the key hashes it,
/// so the length and contents of `entry` never reach the sweep key.
#[derive(Debug, Clone)]
pub struct SkippedRecord {
    pub entry: String,
    pub problem: datalib_problems::Problem,
}

/// The sweep key's prefix of a [`report_skipped`] row.
pub const SKIPPED_PREFIX: &str = "skipped:";

/// A configured entry upstream has sent nothing new for a while, named
/// the way the config names it.
#[derive(Debug, Clone)]
pub struct SilentEntry {
    pub name: String,
    /// Since when, in words the reader can act on.
    pub detail: String,
}

/// The sweep key's prefix of a [`report_silent`] row.
const SILENT_PREFIX: &str = "silent:";

/// One row to write: its sweep key, what became of the thing, and why.
pub(crate) type Row = (
    ProblemKey,
    datalib_problems::Outcome,
    datalib_problems::Problem,
);

pub(crate) fn config_rows(problems: &[DownloadProblem]) -> Vec<Row> {
    use datalib_problems::{Outcome, Problem, Reason, Severity};
    problems
        .iter()
        .map(|p| {
            let (reason, outcome) = match p.reason {
                ProblemReason::NotFound => (Reason::NotFound, Outcome::Dropped),
                ProblemReason::Forbidden => (Reason::Forbidden, Outcome::Dropped),
                ProblemReason::Ignored => (Reason::Ignored, Outcome::Ok),
            };
            (
                ProblemKey(format!("{CONFIG_PREFIX}{}:{}", p.setting, p.value)),
                outcome,
                Problem::explained(reason, Some(p.setting.clone()), &p.detail)
                    .severity(Severity::Warning),
            )
        })
        .collect()
}

pub(crate) fn run_rows(problems: &[RunProblem]) -> Vec<Row> {
    use datalib_problems::{Outcome, Problem};
    problems
        .iter()
        .map(|p| {
            let problem = Problem::explained(p.reason, None, &p.detail).severity(p.severity);
            (p.key(), Outcome::Dropped, problem)
        })
        .collect()
}

pub(crate) fn run_prefixes() -> Vec<String> {
    RunProblemKind::VARIANTS
        .iter()
        .map(|k| k.key_prefix())
        .collect()
}

pub(crate) fn record_rows(problems: &[RecordProblem]) -> Vec<Row> {
    use datalib_problems::Problem;
    problems
        .iter()
        .map(|p| {
            (
                p.key(),
                not_fetched_outcome(false),
                Problem::explained(p.reason, None, &p.detail).severity(p.severity),
            )
        })
        .collect()
}

pub(crate) fn skipped_rows(part: &str, skipped: &[SkippedRecord]) -> Vec<Row> {
    skipped
        .iter()
        .map(|s| {
            let hash = blake3::hash(s.entry.as_bytes()).to_hex();
            (
                ProblemKey(format!("{}{}", skipped_prefix(part), &hash[..16])),
                datalib_problems::Outcome::Dropped,
                s.problem.clone(),
            )
        })
        .collect()
}

pub(crate) fn skipped_prefix(part: &str) -> String {
    format!("{SKIPPED_PREFIX}{part}:")
}

pub(crate) fn silent_rows(silent: &[SilentEntry]) -> Vec<Row> {
    use datalib_problems::{Outcome, Problem, Reason, Severity};
    silent
        .iter()
        .map(|s| {
            (
                ProblemKey(format!("{SILENT_PREFIX}{}", s.name)),
                Outcome::Ok,
                Problem::explained(Reason::Silent, None, &s.detail).severity(Severity::Warning),
            )
        })
        .collect()
}

/// What a download's row is about, read off its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject<'a> {
    Listing(&'a str),
    Phase(&'a str),
    /// A configured entry, by its setting and its value.
    Setting {
        setting: &'a str,
        value: &'a str,
    },
    /// A configured entry upstream has sent nothing new for.
    Silent(&'a str),
    /// An entry of this part of the download, read and not stored.
    Skipped(&'a str),
    /// A program the step ran.
    Process(&'a str),
    /// The raw record `id` of `table`.
    Record {
        table: &'a str,
        id: &'a str,
    },
}

impl<'a> Subject<'a> {
    /// `None` for a key no download writes.
    pub fn parse(scope_key: &'a str) -> Option<Self> {
        let (first, rest) = scope_key.split_once(':')?;
        let prefix = &scope_key[..first.len() + 1];
        Some(match (RunProblemKind::parse(first), prefix) {
            (Some(RunProblemKind::Listing), _) => Subject::Listing(rest),
            (Some(RunProblemKind::Phase), _) => Subject::Phase(rest),
            (None, CONFIG_PREFIX) => {
                let (setting, value) = rest.split_once(':')?;
                Subject::Setting { setting, value }
            }
            (None, SILENT_PREFIX) => Subject::Silent(rest),
            (None, datalib_problems::PROCESS_PREFIX) => Subject::Process(rest),
            (None, SKIPPED_PREFIX) => Subject::Skipped(rest.split_once(':')?.0),
            (None, _) => Subject::Record {
                table: first,
                id: rest,
            },
        })
    }
}

impl std::fmt::Display for Subject<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Subject::Listing(name) => write!(f, "listing {name}"),
            Subject::Phase(name) => write!(f, "the {name} phase"),
            Subject::Setting { setting, value } => write!(f, "config {setting}: {value}"),
            Subject::Silent(name) => write!(f, "config entry {name}"),
            Subject::Process(program) => write!(f, "the program {program}"),
            Subject::Skipped(part) => write!(f, "an entry in {part}, skipped"),
            Subject::Record { table, id } => write!(f, "{table} record {id}"),
        }
    }
}

pub(crate) const CONFIG_SWEEP: &str = CONFIG_PREFIX;
pub(crate) const SILENT_SWEEP: &str = SILENT_PREFIX;

/// The rows a run has a verdict on: every entity-scoped row whose key
/// starts with `prefix`, less the ones `keep` says the run did not try
/// again (it is given the key with the prefix taken off).
pub(crate) struct Sweep {
    pub prefix: String,
    pub keep: Option<Untried>,
}

/// Says, of a key with its sweep prefix taken off, whether the run left
/// it untried.
pub(crate) type Untried = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Delete what `sweeps` cover, then write `rows`, in one transaction. A
/// key that was there before keeps its `first_seen_at_utc`, so the screen
/// can say how long something has been failing, and one recorded again
/// unchanged keeps every stamp (`ProblemRow::stamped`); two rows on one
/// key keep the first, since the key is the row's identity.
pub(crate) async fn apply(
    pool: &sqlx::SqlitePool,
    sweeps: &[Sweep],
    rows: Vec<Row>,
    now: &datalib_time::IsoOffsetTimestamp,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use datalib_problems::{ProblemRow, Scope, ScopeKind, Stage};
    use datalib_table::BulkUpsertable as _;
    use std::collections::{HashMap, HashSet};

    let mut seen = HashSet::new();
    let rows: Vec<Row> = rows
        .into_iter()
        .filter(|(key, _, _)| seen.insert(key.clone()))
        .collect();

    let mut tx = pool.begin().await.context("begin")?;
    let mut earlier: HashMap<String, ProblemRow> = HashMap::new();
    let mut gone: Vec<String> = Vec::new();
    for sweep in sweeps {
        let end = crate::key_range::prefix_end(&sweep.prefix)
            .with_context(|| format!("no key follows the prefix {:?}", sweep.prefix))?;
        let swept = sql!(
            "etl.download_problems.list_problems_under_prefix",
            "SELECT * FROM problems INDEXED BY problems_by_scope \
             WHERE scope_kind = ? AND scope_key >= ? AND scope_key < ?"
        )
        .query()
        .bind(ScopeKind::Entity.as_str())
        .bind(&sweep.prefix)
        .bind(&end)
        .fetch_all(&mut *tx)
        .await
        .with_context(|| format!("read the last run's {} problems", sweep.prefix))?;
        for r in &swept {
            let row = ProblemRow::from_row(r)?;
            let key = row.scope_key.clone();
            let kept = sweep
                .keep
                .as_ref()
                .is_some_and(|keep| keep(key.strip_prefix(sweep.prefix.as_str()).unwrap_or(&key)));
            if !kept {
                gone.push(key.clone());
            }
            earlier.entry(key).or_insert(row);
        }
    }
    let unswept: Vec<&str> = rows
        .iter()
        .map(|(key, _, _)| key.as_str())
        .filter(|key| !earlier.contains_key(*key))
        .collect();
    let found = sql!(
        "etl.download_problems.list_problems_of_keys",
        "SELECT * FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(ScopeKind::Entity.as_str())
    .bind(serde_json::to_string(&unswept)?)
    .fetch_all(&mut *tx)
    .await
    .context("read the rows this run writes again")?;
    for r in &found {
        let row = ProblemRow::from_row(r)?;
        gone.push(row.scope_key.clone());
        earlier.entry(row.scope_key.clone()).or_insert(row);
    }
    sql!(
        "etl.download_problems.delete_problems_of_keys",
        "DELETE FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(ScopeKind::Entity.as_str())
    .bind(serde_json::to_string(&gone)?)
    .execute(&mut *tx)
    .await
    .context("clear the rows this run has a verdict on")?;
    let (now, tz_offset) = now.to_utc_and_offset();
    let mut news = Vec::new();
    for (key, outcome, problem) in &rows {
        let row = ProblemRow::new(
            datalib_problems::step_source(),
            Stage::Fetch,
            Scope::Entity(key.as_str()),
            None,
            *outcome,
            problem.clone(),
            None,
        )
        .stamped(earlier.get(key.as_str()), &now, Some(&tz_offset));
        let sql = Sql::dynamic(
            sql_id!("etl.download_problems.insert_problem"),
            crate::bulk::insert_sql::<ProblemRow>(),
        );
        // Audited: `sql` is built from `ProblemRow`'s associated consts,
        // never from row data; all values bound.
        row.bind_into(sql.query())
            .execute(&mut *tx)
            .await
            .with_context(|| format!("record {key}"))?;
        if row.is_news(earlier.get(key.as_str())) {
            news.push(row);
        }
    }
    tx.commit().await.context("commit")?;
    datalib_problems::note_recorded(&news);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `since` beside `conv_uuids` did nothing, and nothing said so.
    #[test]
    fn a_setting_a_named_fetch_leaves_unused_is_a_warning_row() {
        let rows = ignored_beside(
            "conv_uuids",
            &[("since", Some("2369-05-01".into())), ("limit", None)],
        );
        assert_eq!(
            rows,
            vec![DownloadProblem::ignored(
                "since",
                "2369-05-01",
                "conv_uuids names what to fetch, so no listing runs and this setting does \
                 nothing; remove one of the two"
            )]
        );
        let (_, outcome, problem) = &config_rows(&rows)[0];
        assert_eq!(*outcome, datalib_problems::Outcome::Ok);
        assert_eq!(problem.reason, datalib_problems::Reason::Ignored);
        assert_eq!(problem.severity, Some(datalib_problems::Severity::Warning));
        assert!(ignored_beside("conv_uuids", &[("since", None)]).is_empty());
    }

    /// strum and serde are independent derives producing independent
    /// strings; the agreement is a real check, not a tautology.
    #[test]
    fn strum_and_serde_agree_on_every_variant() {
        for r in ProblemReason::VARIANTS {
            let serde = serde_json::to_string(r).unwrap();
            let serde = serde.trim_matches('"');
            assert_eq!(serde, r.as_str(), "{r:?}");
            assert_eq!(ProblemReason::parse(serde), Some(*r));
        }
        for k in RunProblemKind::VARIANTS {
            let serde = serde_json::to_string(k).unwrap();
            let serde = serde.trim_matches('"');
            assert_eq!(serde, k.as_str(), "{k:?}");
            assert_eq!(RunProblemKind::parse(serde), Some(*k));
        }
    }

    /// Every kind of row a download writes reads as what it is about,
    /// and the explanation of a run-level one is stored whole rather
    /// than cut at a sample's 80 characters.
    #[test]
    fn every_download_row_says_what_it_is_about() {
        let about = |key| Subject::parse(key).map(|s| s.to_string());
        let long = "this org refuses the credential's requests (conversations and \
                    projects); nothing from it is mirrored";
        let runs = run_rows(&[
            RunProblem::forbidden("org:Acme", long),
            RunProblem::phase("devices", "boom"),
        ]);
        assert_eq!(
            about(runs[0].0.as_str()).as_deref(),
            Some("listing org:Acme")
        );
        assert_eq!(runs[0].2.sample, long);
        assert_eq!(
            about(runs[1].0.as_str()).as_deref(),
            Some("the devices phase")
        );
        let config = config_rows(&[DownloadProblem::not_found(
            "labels",
            "Work",
            "no such label",
        )]);
        assert_eq!(
            about(config[0].0.as_str()).as_deref(),
            Some("config labels: Work")
        );
        let records = record_rows(&[RecordProblem::new("messages", "m1", "403")]);
        assert_eq!(
            about(records[0].0.as_str()).as_deref(),
            Some("messages record m1")
        );
        let silent = silent_rows(&[SilentEntry {
            name: "porch".into(),
            detail: "nothing since Tuesday".into(),
        }]);
        assert_eq!(
            about(silent[0].0.as_str()).as_deref(),
            Some("config entry porch")
        );
        assert_eq!(about("render_store"), None, "not a download's key");
    }

    /// A refusal a run remembered and did not ask again is `info`,
    /// which the Manage row does not count; one it was refused is a
    /// warning, and one that failed an error.
    #[test]
    fn a_run_rows_severity_says_how_it_went() {
        use datalib_problems::{Reason, Severity};
        let rows = run_rows(&[
            RunProblem::listing("users.list", "HTTP 500"),
            RunProblem::forbidden("saved.list", "missing_scope"),
            RunProblem::not_asked("client.counts", "refused on 2369-01-01"),
        ]);
        let got: Vec<_> = rows
            .iter()
            .map(|(key, _, p)| (key.as_str(), p.reason, p.severity))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "listing:users.list",
                    Reason::FetchFailed,
                    Some(Severity::Error)
                ),
                (
                    "listing:saved.list",
                    Reason::Forbidden,
                    Some(Severity::Warning)
                ),
                (
                    "listing:client.counts",
                    Reason::Forbidden,
                    Some(Severity::Info)
                ),
            ]
        );
    }

    #[test]
    fn keeps_the_hits_and_records_the_misses() {
        let specs = vec!["a".to_string(), "nope".to_string(), "b".to_string()];
        let out = resolve_configured("things", &specs, |s| match s {
            "a" | "b" => Ok(s.to_uppercase()),
            _ => Err("known: a, b".to_string()),
        });
        assert_eq!(out.resolved, vec!["A", "B"]);
        assert_eq!(out.problems.len(), 1);
        assert_eq!(out.problems[0].value, "nope");
        assert_eq!(out.problems[0].setting, "things");
        assert!(!out.nothing_resolved());
    }

    /// The distinction the callers branch on. An empty configured list
    /// resolves to nothing and that is fine — it means "no filter". A
    /// list where every entry missed also resolves to nothing, and for a
    /// filter that would silently widen the scope to everything.
    #[test]
    fn tells_an_empty_config_apart_from_a_wholly_unresolvable_one() {
        let none = resolve_configured("things", &[], |s: &str| Ok::<_, String>(s.to_string()));
        assert!(
            !none.nothing_resolved(),
            "no filter configured is not a miss"
        );

        let specs = vec!["nope".to_string()];
        let all_missed = resolve_configured("things", &specs, |_| {
            Err::<String, _>("known: a".to_string())
        });
        assert!(all_missed.nothing_resolved());
        assert!(all_missed.resolved.is_empty());
    }

    #[test]
    fn an_unknown_spelling_is_none_rather_than_a_guess() {
        assert_eq!(ProblemReason::parse("teleported"), None);
    }
}
