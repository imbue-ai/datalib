//! Every step's error and warning rows, counted in each store by one
//! `COUNT … GROUP BY` rather than read: what the Manage counts are made
//! of (`problem_mutes/README.md`). A store is counted again only when its
//! file has moved or the set of muted rows has changed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_problems::{ScopeKind, Severity, Stage};
use datalib_sql::sql;
use sqlx::sqlite::SqlitePool;

use super::{holds, open_store, seen, step_ids, store_files, Holds, Seen};

/// What a counted row is, as far as whose count it is in goes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tallied {
    pub source_id: String,
    pub stage: Stage,
    pub scope_kind: ScopeKind,
    /// Its scope key is `datalib_problems::INDEX_OWN_SCOPE_KEY`.
    pub index_own: bool,
    pub severity: Severity,
}

/// How many error and warning rows there are of each kind, and how many
/// of those a person muted.
pub type Tallies = HashMap<Tallied, (i64, i64)>;

/// One step's counts, or why they could not be made.
#[derive(Debug, Default)]
pub struct CountOfStep {
    pub step_id: String,
    pub tallies: Tallies,
    /// The step is writing its doltlite stores, so they were not opened:
    /// what they held when this process last counted them, with the mutes
    /// as they were then.
    pub as_last_counted: Tallies,
    pub held_back: bool,
    pub unread: Vec<String>,
    pub other_shape: Vec<PathBuf>,
}

impl super::Unread for CountOfStep {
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

#[derive(Debug, Clone, Default)]
struct Counted {
    tallies: Tallies,
    other_shape: bool,
}

/// What each file held when last counted, and the mutes it was counted
/// against.
static COUNTED: std::sync::Mutex<BTreeMap<PathBuf, (Seen, u64, Counted)>> =
    std::sync::Mutex::new(BTreeMap::new());

fn mutes_key(muted: &HashSet<String>) -> u64 {
    let sorted: BTreeSet<&String> = muted.iter().collect();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sorted.hash(&mut h);
    h.finish()
}

/// Every step's counts under `data_root`, in order; a step with no store
/// holding problems gives none. The doltlite stores of the steps in
/// `writing` are not opened.
pub async fn counts_of_steps_but_writing(
    data_root: &Path,
    writing: &BTreeSet<String>,
    muted: &HashSet<String>,
) -> Vec<CountOfStep> {
    let key = mutes_key(muted);
    let muted_json = {
        let sorted: BTreeSet<&String> = muted.iter().collect();
        serde_json::to_string(&sorted).expect("strings encode")
    };
    let mut out = Vec::new();
    for step_id in step_ids(data_root) {
        let mut step = CountOfStep {
            step_id: step_id.clone(),
            ..Default::default()
        };
        let mut any = false;
        for (file, plain) in store_files(data_root, &step_id) {
            if !plain && writing.contains(&step_id) {
                step.held_back = true;
                any = true;
                if let Some((_, _, last)) = COUNTED.lock().expect("unpoisoned").get(&file) {
                    add(&mut step.as_last_counted, &last.tallies);
                }
                continue;
            }
            match count_cached(&file, plain, key, &muted_json).await {
                Ok(counted) => {
                    if counted.other_shape {
                        step.other_shape.push(file.clone());
                    }
                    any |= counted.other_shape || !counted.tallies.is_empty();
                    add(&mut step.tallies, &counted.tallies);
                }
                Err(e) => {
                    any = true;
                    step.unread.push(format!("{e:#}"));
                }
            }
        }
        if any {
            out.push(step);
        }
    }
    out
}

fn add(into: &mut Tallies, more: &Tallies) {
    for (k, (rows, muted)) in more {
        let e = into.entry(k.clone()).or_default();
        e.0 += rows;
        e.1 += muted;
    }
}

async fn count_cached(file: &Path, plain: bool, key: u64, muted: &str) -> Result<Counted> {
    let before = seen(file);
    if let Some((was, was_key, counted)) = COUNTED.lock().expect("unpoisoned").get(file) {
        if *was == before && *was_key == key {
            return Ok(counted.clone());
        }
    }
    let pool = open_store(file, plain).await?;
    let counted = count(&pool, file, muted)
        .await
        .with_context(|| format!("count the problems in {}", file.display()));
    pool.close().await;
    let counted = counted?;
    COUNTED
        .lock()
        .expect("unpoisoned")
        .insert(file.to_path_buf(), (before, key, counted.clone()));
    Ok(counted)
}

async fn count(pool: &SqlitePool, file: &Path, muted: &str) -> Result<Counted> {
    match holds(pool, file).await? {
        Holds::Problems(_) => {}
        Holds::Nothing => return Ok(Counted::default()),
        Holds::OtherShape => {
            return Ok(Counted {
                other_shape: true,
                ..Default::default()
            })
        }
    }
    let rows: Vec<(String, String, String, bool, String, i64, i64)> = sql!(
        "step_problems.count_problems_by_whose",
        "SELECT source_id, stage, scope_kind, scope_key = ?, severity, count(*), \
                count(*) FILTER (WHERE problem_uuid IN (SELECT value FROM json_each(?))) \
         FROM problems WHERE severity IN (SELECT value FROM json_each(?)) \
         GROUP BY 1, 2, 3, 4, 5"
    )
    .query_as()
    .bind(datalib_problems::INDEX_OWN_SCOPE_KEY)
    .bind(muted)
    .bind(serde_json::to_string(&[
        Severity::Error.as_str(),
        Severity::Warning.as_str(),
    ])?)
    .fetch_all(pool)
    .await?;
    let mut tallies = Tallies::new();
    for (source_id, stage, scope_kind, index_own, severity, n, muted) in rows {
        let word = |what: &str, w: &str| anyhow::anyhow!("problems.{what}: unknown spelling {w:?}");
        let tallied = Tallied {
            source_id,
            stage: Stage::parse(&stage).ok_or_else(|| word("stage", &stage))?,
            scope_kind: ScopeKind::parse(&scope_kind)
                .ok_or_else(|| word("scope_kind", &scope_kind))?,
            index_own,
            severity: Severity::parse(&severity).ok_or_else(|| word("severity", &severity))?,
        };
        let e = tallies.entry(tallied).or_default();
        e.0 += n;
        e.1 += muted;
    }
    Ok(Counted {
        tallies,
        other_shape: false,
    })
}
