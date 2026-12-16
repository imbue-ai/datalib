//! Every step's problems, copied into the grid index beside `datalib_nodes`,
//! so the problems grid reads one indexed table and opens no step's store.
//! The stores still own their rows (`etl/README.md` §"Problems stay in the
//! step that found them"); this is a derived copy, like `datalib_nodes` of the
//! rendered documents, replaced one source (group) at a time, and only for
//! a group one of whose stores moved since it was copied.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use datalib_etl::bulk::BulkUpsertable;
use datalib_schema::problems::{ProblemRow, DDL as PROBLEMS_DDL};
use datalib_sql::{sql, sql_id, Sql};
use datalib_step_problems::{Fingerprint, Kept, OfStep};
use datalib_store_meta::StoreKind;
use sqlx::sqlite::SqliteRow;
use sqlx::Row;

/// The index's one write connection, as a held `WriteLock` hands it out.
type Conn = sqlx::pool::PoolConnection<sqlx::Sqlite>;

use super::WriteLock;

/// The table the problems grid reads.
pub const TABLE: &str = "step_problems";

/// Where a row was copied from, beside the problems table's own columns:
/// the group, its step, and the kind of store ([`StoreKind`]).
const FROM: [&str; 3] = ["group_id", "step_id", "kept_in"];

/// `problems`' own DDL under [`TABLE`], with [`FROM`] first.
static TABLE_DDL: LazyLock<String> = LazyLock::new(|| {
    let (_, ddl) = PROBLEMS_DDL[0];
    let head = "CREATE TABLE IF NOT EXISTS problems (\n";
    assert!(
        ddl.starts_with(head),
        "the problems table's DDL is not the shape this build renames: {ddl}"
    );
    let from: String = FROM
        .iter()
        .map(|c| format!("    {c} TEXT NOT NULL,\n"))
        .collect();
    ddl.replacen(
        head,
        &format!("CREATE TABLE IF NOT EXISTS {TABLE} (\n{from}"),
        1,
    )
});

/// What each group's stores looked like when its rows were copied
/// (`datalib_step_problems::Fingerprint::to_text`).
const READS_DDL: &str = "CREATE TABLE IF NOT EXISTS step_problem_reads \
     (group_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL)";

pub(super) fn ddl() -> impl Iterator<Item = &'static str> {
    [TABLE_DDL.as_str(), READS_DDL].into_iter()
}

pub(super) const INDEXES: &[&str] = &[
    // A group's rows, replaced together, and those of one kind of store
    // in it, which `problem_filing` reads.
    "CREATE INDEX IF NOT EXISTS step_problems_by_group ON step_problems (group_id, kept_in)",
    // The grid's default order, and the same within one source.
    "CREATE INDEX IF NOT EXISTS step_problems_by_changed \
     ON step_problems (changed_at_utc DESC, problem_uuid)",
    "CREATE INDEX IF NOT EXISTS step_problems_by_source \
     ON step_problems (source_id, changed_at_utc DESC, problem_uuid)",
    // A document's banner while a step of its source runs: the rows about
    // the document, and those about one of its rows.
    "CREATE INDEX IF NOT EXISTS step_problems_by_document ON step_problems (scope_key)",
    "CREATE INDEX IF NOT EXISTS step_problems_by_item ON step_problems (item_uuid)",
];

/// Whether `table` is one of these, by its name.
pub(super) fn holds(table: &str) -> bool {
    table.starts_with("step_problem")
}

/// What one pass did to the copy.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Copied {
    /// Groups whose stores had moved, and were read again.
    pub groups_read: usize,
    pub rows_removed: usize,
    pub rows_put: usize,
}

/// A problem as the copy keeps it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Found {
    pub step_id: String,
    pub kept: Kept,
}

impl Found {
    pub fn from_row(r: &SqliteRow) -> Result<Self> {
        let store: String = r.try_get("kept_in")?;
        Ok(Self {
            step_id: r.try_get("step_id")?,
            kept: Kept {
                store: StoreKind::parse(&store).with_context(|| {
                    format!("step_problems.kept_in: unknown spelling {store:?}")
                })?,
                row: ProblemRow::from_row(r)?,
            },
        })
    }

    fn uuid(&self) -> &str {
        &self.kept.row.problem_uuid
    }
}

/// The rows to delete, by id, and the rows to insert, that make a group's
/// `held` rows be `now`. A row held unchanged is neither.
#[derive(Debug, Default, PartialEq)]
struct Change {
    removed: Vec<String>,
    put: Vec<Found>,
}

fn change(held: Vec<Found>, now: Vec<Found>) -> Change {
    let mut held: HashMap<String, Found> = held
        .into_iter()
        .map(|r| (r.uuid().to_string(), r))
        .collect();
    let mut out = Change::default();
    for row in now {
        match held.remove(row.uuid()) {
            Some(was) if was == row => {}
            Some(_) => {
                out.removed.push(row.uuid().to_string());
                out.put.push(row);
            }
            None => out.put.push(row),
        }
    }
    out.removed.extend(held.into_keys());
    out.removed.sort();
    out
}

/// One row per id, the first in step order: two steps of one group are
/// not meant to mint one id, since the stage is part of it, and the
/// table keys on it.
fn first_per_id(group: &str, rows: Vec<Found>) -> Vec<Found> {
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter(|r| {
            let first = seen.insert(r.uuid().to_string());
            if !first {
                tracing::warn!(
                    group,
                    problem = %r.uuid(),
                    "two of this group's steps hold a problem under one id; copying the first"
                );
            }
            first
        })
        .collect()
}

/// Bring the copy in line with every step's stores under `data_root`: a
/// group whose stores look as they did at its last copy is not read; any
/// other is read, each download problem linked to the node its record
/// belongs to (`datalib_step_problems::link`), and its rows made to be
/// what it holds, in one transaction that raises the generation when a
/// row changed. A group with a store that could not be read keeps the
/// rows it had, and is read again next pass.
pub async fn copy(write_lock: &WriteLock, data_root: &Path) -> Result<Copied> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for step in datalib_step_problems::step_ids(data_root) {
        let group = step.split_once('/').map_or(step.as_str(), |(g, _)| g);
        groups
            .entry(group.to_string())
            .or_default()
            .push(step.clone());
    }
    let read_before: HashMap<String, String> = {
        let mut guard = write_lock.acquire().await?;
        sql!(
            "etl.render.grid.list_step_problem_reads",
            "SELECT group_id, fingerprint FROM step_problem_reads"
        )
        .query_as::<(String, String)>()
        .fetch_all(&mut **guard.conn())
        .await
        .context("read what each group's problems were copied from")?
        .into_iter()
        .collect()
    };

    let mut copied = Copied::default();
    let mut unread: Vec<OfStep> = Vec::new();
    // `(group, its fingerprint, its rows)`, each read before the write
    // begins.
    let mut moved: Vec<(String, String, Vec<Found>)> = Vec::new();
    for (group, steps) in &groups {
        let print = fingerprint(data_root, steps);
        if read_before.get(group) == Some(&print) {
            continue;
        }
        copied.groups_read += 1;
        let mut read = Vec::with_capacity(steps.len());
        for step in steps {
            read.push(datalib_step_problems::of_step(data_root, step).await);
        }
        datalib_step_problems::link(&mut read);
        let failed = read.iter().any(|s| !s.unread.is_empty());
        let mut rows: Vec<Found> = Vec::new();
        for of in &mut read {
            let step_id = &of.step_id;
            rows.extend(of.rows.drain(..).map(|kept| Found {
                step_id: step_id.clone(),
                kept,
            }));
        }
        unread.extend(read);
        if failed {
            continue;
        }
        moved.push((group.clone(), print, first_per_id(group, rows)));
    }
    datalib_step_problems::say_unread(&unread);
    let gone: Vec<&String> = read_before
        .keys()
        .filter(|g| !groups.contains_key(*g))
        .collect();
    if moved.is_empty() && gone.is_empty() {
        return Ok(copied);
    }

    write_lock
        .begin_transaction()
        .await
        .context("begin copying the steps' problems")?;
    let written = async {
        let mut guard = write_lock.acquire().await?;
        let conn = guard.conn();
        for group in gone {
            let held = held_ids(conn, group).await?;
            delete(conn, &held).await?;
            copied.rows_removed += held.len();
            set_read(conn, group, None).await?;
        }
        for (group, print, rows) in moved {
            let held = held_rows(conn, &group).await?;
            let Change { removed, put } = change(held, rows);
            delete(conn, &removed).await?;
            insert(conn, &group, &put).await?;
            copied.rows_removed += removed.len();
            copied.rows_put += put.len();
            set_read(conn, &group, Some(&print)).await?;
        }
        if copied.rows_removed + copied.rows_put > 0 {
            super::bump_generation(conn).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match written {
        Ok(()) => write_lock
            .commit_transaction()
            .await
            .context("commit the steps' problems")?,
        Err(e) => {
            let _ = write_lock.rollback_transaction().await;
            return Err(e);
        }
    }
    Ok(copied)
}

fn fingerprint(data_root: &Path, steps: &[String]) -> String {
    steps
        .iter()
        .map(|step| datalib_step_problems::fingerprint(data_root, step))
        .map(|print: Fingerprint| print.to_text(data_root))
        .collect()
}

async fn held_rows(conn: &mut Conn, group: &str) -> Result<Vec<Found>> {
    sql!(
        "etl.render.grid.list_group_step_problems",
        "SELECT * FROM step_problems INDEXED BY step_problems_by_group WHERE group_id = ?"
    )
    .query()
    .bind(group)
    .fetch_all(&mut **conn)
    .await
    .with_context(|| format!("read {group}'s problems in the index"))?
    .iter()
    .map(Found::from_row)
    .collect()
}

async fn held_ids(conn: &mut Conn, group: &str) -> Result<Vec<String>> {
    sql!(
        "etl.render.grid.list_group_step_problem_ids",
        "SELECT problem_uuid FROM step_problems INDEXED BY step_problems_by_group \
         WHERE group_id = ?"
    )
    .query_scalar()
    .bind(group)
    .fetch_all(&mut **conn)
    .await
    .with_context(|| format!("read {group}'s problem ids in the index"))
}

async fn delete(conn: &mut Conn, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sql!(
        "etl.render.grid.delete_step_problems",
        "DELETE FROM step_problems WHERE problem_uuid IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(ids)?)
    .execute(&mut **conn)
    .await
    .context("delete problems from the index")?;
    Ok(())
}

/// `rows` into [`TABLE`] under `group`, many rows a statement.
async fn insert(conn: &mut Conn, group: &str, rows: &[Found]) -> Result<()> {
    // The problems table's own one-row INSERT, its table renamed and our
    // columns put first, its values repeated once a row.
    let one_row = datalib_etl::bulk::insert_sql::<ProblemRow>();
    let (into, values) = one_row
        .strip_prefix("INSERT INTO problems (")
        .and_then(|rest| rest.split_once(") VALUES ("))
        .with_context(|| {
            format!("the problems table's INSERT is not the shape this build extends: {one_row}")
        })?;
    // One `?` for each of `FROM`.
    let one = format!("(?, ?, ?, {values}");
    let ours = FROM.join(", ");
    // SQLite binds at most 32,766 values in one statement.
    let per_statement = 32_000 / (1 + FROM.len() + ProblemRow::TYPED_COLUMNS.len());
    for chunk in rows.chunks(per_statement) {
        let sql = Sql::dynamic(
            sql_id!("etl.render.grid.insert_step_problems"),
            format!(
                "INSERT INTO {TABLE} ({ours}, {into}) VALUES {}",
                vec![one.as_str(); chunk.len()].join(", ")
            ),
        );
        // Audited: the columns are `ProblemRow`'s associated consts and
        // our literals, the placeholder run sized from the chunk, and
        // every value bound.
        let mut query = sql.query();
        for row in chunk {
            query = row.kept.row.bind_into(
                query
                    .bind(group)
                    .bind(&row.step_id)
                    .bind(row.kept.store.as_str()),
            );
        }
        query
            .execute(&mut **conn)
            .await
            .with_context(|| format!("copy {group}'s problems into the index"))?;
    }
    Ok(())
}

/// Record what `group`'s stores looked like when copied; `None` forgets
/// the group.
async fn set_read(conn: &mut Conn, group: &str, print: Option<&str>) -> Result<()> {
    let done = match print {
        Some(print) => {
            sql!(
                "etl.render.grid.upsert_step_problem_read",
                "INSERT INTO step_problem_reads (group_id, fingerprint) VALUES (?, ?) \
                 ON CONFLICT (group_id) DO UPDATE SET fingerprint = excluded.fingerprint"
            )
            .query()
            .bind(group)
            .bind(print)
            .execute(&mut **conn)
            .await
        }
        None => {
            sql!(
                "etl.render.grid.delete_step_problem_read",
                "DELETE FROM step_problem_reads WHERE group_id = ?"
            )
            .query()
            .bind(group)
            .execute(&mut **conn)
            .await
        }
    };
    done.with_context(|| format!("record where {group}'s problems were copied from"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::problems::{Outcome, Problem, Reason, Scope, Stage};

    fn row(key: &str, sample: &str) -> Found {
        let row = ProblemRow::new(
            "enterprise",
            Stage::Render,
            Scope::Markdown(key),
            None,
            Outcome::Dropped,
            Problem::record(Reason::RenderFailed, sample),
            None,
        );
        Found {
            step_id: "enterprise/render_markdown".to_string(),
            kept: Kept {
                store: StoreKind::Render,
                row,
            },
        }
    }

    /// A pass writes what moved, not the group: a re-render of a source
    /// that holds 112,000 problems would otherwise delete and insert every
    /// one of them.
    #[test]
    fn a_group_changes_by_the_rows_that_moved() {
        let kept = row("log-1", "a");
        let changed = row("log-2", "b");
        let gone = row("log-3", "c");
        let new = row("log-4", "d");
        let changed_now = row("log-2", "b again");
        let got = change(
            vec![kept.clone(), changed.clone(), gone.clone()],
            vec![kept, changed_now.clone(), new.clone()],
        );
        let mut removed = vec![changed.uuid().to_string(), gone.uuid().to_string()];
        removed.sort();
        assert_eq!(
            got,
            Change {
                removed,
                put: vec![changed_now, new],
            }
        );
    }

    #[test]
    fn the_table_is_the_problems_table_with_its_group() {
        assert!(TABLE_DDL.starts_with(
            "CREATE TABLE IF NOT EXISTS step_problems (\n    group_id TEXT NOT NULL,\n    \
             step_id TEXT NOT NULL,\n    kept_in TEXT NOT NULL,\n    problem_uuid "
        ));
        assert!(ddl().all(|d| holds(
            d.trim_start_matches("CREATE TABLE IF NOT EXISTS ")
                .split_whitespace()
                .next()
                .unwrap()
        )));
    }
}
