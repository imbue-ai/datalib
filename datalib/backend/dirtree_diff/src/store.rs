//! Reading `files` and `dirs` out of doltlite stores.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};
use sqlx::Row;

use crate::analyze::Explained;
use crate::model::Entry;
use datalib_sql::{sql, sql_id, Sql};

/// A scan somebody else wrote: read-only, never created, one connection.
/// The only way this tool touches a store it did not make.
pub async fn open_reader_on_main(path: &Path) -> Result<SqlitePool> {
    datalib_pin::open_reader_on_main(path)
        .await
        .with_context(|| format!("open {} read-only", path.display()))
}

/// A store this process made for itself — the unification scratch in
/// its own tempdir — and nothing that belongs to anyone else: those are
/// opened by [`open_reader_on_main`], which cannot write them.
pub async fn open_scratch(path: &Path) -> Result<SqlitePool> {
    let opts = datalib_sqlite_open::file(path).create_if_missing(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        // Same reason `doltlite_raw::open` disables these: retiring the
        // one connection would silently discard the session state the
        // single-connection rule exists to protect.
        .idle_timeout(None)
        .max_lifetime(None)
        .acquire_timeout(Duration::from_secs(300))
        .connect_with(opts)
        .await
        .with_context(|| format!("open {}", path.display()))
}

/// A commit hash as doltlite renders it: 40 lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit(String);

impl Commit {
    pub fn parse(raw: &str) -> Result<Self> {
        if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("not a commit hash: {raw:?}");
        }
        Ok(Commit(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Commit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Resolve a branch name, `HEAD~2`, or a raw hash to a commit.
///
/// Done against the scan's own file, before any unification, because
/// that is the only database where a ref *name* means anything.
pub async fn resolve_ref(pool: &SqlitePool, reference: &str) -> Result<Commit> {
    let raw: String = sql!("dirtree_diff.resolve_ref", "SELECT dolt_hashof(?)")
        .query_scalar()
        .bind(reference)
        .fetch_one(pool)
        .await
        .with_context(|| format!("resolve ref {reference:?}"))?;
    Commit::parse(&raw)
}

pub async fn unify(scratch: &Path, left: &Path, right: &Path) -> Result<SqlitePool> {
    let pool = open_scratch(scratch).await?;
    let left = std::fs::canonicalize(left).with_context(|| format!("{}", left.display()))?;
    let right = std::fs::canonicalize(right).with_context(|| format!("{}", right.display()))?;
    for (name, path) in [("dtd_left", &left), ("dtd_right", &right)] {
        sql!("dirtree_diff.add_remote", "SELECT dolt_remote('add', ?, ?)")
            .query()
            .bind(name)
            .bind(format!("file://{}", path.display()))
            .execute(&pool)
            .await
            .with_context(|| format!("add remote {name} -> {}", path.display()))?;
        sql!("dirtree_diff.fetch_remote", "SELECT dolt_fetch(?)")
            .query()
            .bind(name)
            .execute(&pool)
            .await
            .with_context(|| format!("fetch {name}"))?;
    }
    Ok(pool)
}

/// Which of file_inventory's two entry tables a read goes to. `dirs` is a few
/// percent the size of `files` and a directory's digest covers its
/// whole subtree, so anything that can be answered from `dirs` alone
/// is answered there first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Files,
    Dirs,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Files => "files",
            Table::Dirs => "dirs",
        }
    }

    /// The row-shape both tables are read through: `dirs` has no
    /// `kind` column and `files` has no `entries`, so each side fills
    /// in the constant the other one stores. `size` is the expression
    /// that reads the row's size ([`size_column`]).
    fn columns(self, read: &str, out: &str, size: &str) -> String {
        match self {
            Table::Files => format!(
                "{read}id AS {out}id, {read}kind AS {out}kind, \
                 {size} AS {out}size, 0 AS {out}entries, \
                 hex({read}blake3) AS {out}hash"
            ),
            Table::Dirs => format!(
                "{read}id AS {out}id, 'dir' AS {out}kind, \
                 {size} AS {out}size, {read}entries AS {out}entries, \
                 hex({read}blake3) AS {out}hash"
            ),
        }
    }

    fn for_kind(kind: &str) -> Table {
        if kind == "dir" {
            Table::Dirs
        } else {
            Table::Files
        }
    }
}

/// file_inventory's rung that renamed `files.size` and `dirs.size` to
/// `size_bytes` (`datalib_etl_file_inventory::LADDER`).
pub const SIZE_BYTES_RUNG: u32 = 1;

/// The column `commit`'s `files` and `dirs` keep a size in, by the
/// ladder height the store recorded at that commit. A read at an older
/// commit takes this build's column names, and finds `size_bytes` empty
/// at a commit an older build scanned: its size is still in `size`.
pub async fn size_column(pool: &SqlitePool, commit: &Commit) -> Result<&'static str> {
    // Audited: `commit` is hex by construction.
    let recorded: Option<String> = Sql::dynamic(
        sql_id!("dirtree_diff.read_schema_version_at_commit"),
        format!("SELECT value FROM dolt_at__datalib_meta('{commit}') WHERE key = 'schema_version'"),
    )
    .query_scalar()
    .fetch_optional(pool)
    .await
    .with_context(|| format!("the shape commit {commit} recorded"))?;
    let version: u32 = match recorded {
        None => 0,
        Some(v) => v
            .parse()
            .with_context(|| format!("commit {commit} records schema_version {v:?}"))?,
    };
    Ok(if version >= SIZE_BYTES_RUNG {
        "size_bytes"
    } else {
        "size"
    })
}

fn entry_from_row(row: &sqlx::sqlite::SqliteRow, prefix: &str) -> Result<Entry> {
    let col = |name: &str| format!("{prefix}{name}");
    let text = |name: &str| -> Result<String> {
        Ok(row
            .try_get::<Option<String>, _>(col(name).as_str())?
            .unwrap_or_default())
    };
    let number = |name: &str| -> Result<i64> {
        Ok(row
            .try_get::<Option<i64>, _>(col(name).as_str())?
            .unwrap_or(0))
    };
    Ok(Entry {
        path: text("id")?,
        kind: text("kind")?,
        size: number("size")?,
        digest: text("hash")?,
        entries: number("entries")?,
    })
}

/// Subtrees to leave out of the `files` diff, one list of path
/// prefixes per side, because the `dirs` diff already explained them:
/// a directory that moved or was copied whole keeps its tree-hash, and
/// the tree-hash covers every row beneath it.
///
/// A diff pushes no predicate down (docs/dev/doltlite.md#diffs), so this
/// saves the rows crossing into Rust, not the engine's work.
#[derive(Debug, Clone, Default)]
pub struct Skip {
    pub left: Vec<String>,
    pub right: Vec<String>,
}

/// Each excluded prefix is one more `AND` term in the statement, and
/// sqlite caps expression depth at 1000. Beyond this many of each
/// list, the rest of the interiors are fetched and rolled up the
/// ordinary way — never one side of a move without the other.
const MAX_SKIPPED_PER_LIST: usize = 100;

impl Skip {
    pub fn new(explained: &Explained) -> Self {
        let take = |list: &[String]| -> Vec<String> {
            list.iter()
                .filter(|p| !p.is_empty())
                .take(MAX_SKIPPED_PER_LIST)
                .cloned()
                .collect()
        };
        let moves: Vec<&(String, String)> = explained
            .moves
            .iter()
            .filter(|(src, dst)| !src.is_empty() && !dst.is_empty())
            .take(MAX_SKIPPED_PER_LIST)
            .collect();
        let mut left: Vec<String> = moves.iter().map(|(src, _)| src.clone()).collect();
        let mut right: Vec<String> = moves.iter().map(|(_, dst)| dst.clone()).collect();
        left.extend(take(&explained.left_copies));
        right.extend(take(&explained.right_copies));
        Skip { left, right }
    }

    fn clause(&self) -> String {
        // A prefix `p` owns the ids in [`p/`, `p0`): `0` is the byte
        // after `/`. `IS NULL` keeps the other side's rows, whose id on
        // this side is absent.
        let term = |column: &str| format!("({column} IS NULL OR {column} < ? OR {column} >= ?)");
        let mut terms: Vec<String> = Vec::new();
        terms.extend(self.left.iter().map(|_| term("d.from_id")));
        terms.extend(self.right.iter().map(|_| term("d.to_id")));
        if terms.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", terms.join(" AND "))
        }
    }

    fn bounds(&self) -> impl Iterator<Item = String> + '_ {
        self.left
            .iter()
            .chain(self.right.iter())
            .flat_map(|p| [format!("{p}/"), format!("{p}0")])
    }
}

pub async fn fetch_diff(
    pool: &SqlitePool,
    table: Table,
    from: &Commit,
    to: &Commit,
    skip: &Skip,
) -> Result<crate::model::Diff> {
    // A diff names its columns as `to` does, so a side whose commit
    // keeps its size under another name reads it from that commit, by
    // the row's id.
    let mut joins = String::new();
    let mut size_of = |side: &str, commit: &Commit, column: &str| {
        if column == "size_bytes" {
            format!("d.{side}size_bytes")
        } else {
            joins.push_str(&format!(
                " LEFT JOIN dolt_at_{}('{commit}') AS at_{side} ON at_{side}.id = d.{side}id",
                table.name()
            ));
            format!("at_{side}.{column}")
        }
    };
    let from_size = size_of("from_", from, size_column(pool, from).await?);
    let to_size = size_of("to_", to, size_column(pool, to).await?);
    // Audited: both commits are `Commit`, which
    // only parses from ASCII hex, and the table-valued function takes
    // them as literals rather than bindable parameters; the table name,
    // the size columns and the column list are this file's own
    // constants; every skipped prefix is bound.
    let sql = Sql::dynamic(
        sql_id!("dirtree_diff.diff_entries"),
        format!(
            "SELECT d.diff_type AS diff_type, {}, {} FROM dolt_diff_{}('{from}','{to}') AS d{joins}{}",
            table.columns("d.from_", "from_", &from_size),
            table.columns("d.to_", "to_", &to_size),
            table.name(),
            skip.clause(),
        ),
    );
    let mut query = sql.query();
    for bound in skip.bounds() {
        query = query.bind(bound);
    }
    let rows = query
        .fetch_all(pool)
        .await
        .with_context(|| format!("dolt_diff_{}", table.name()))?;

    let mut diff = crate::model::Diff::default();
    for row in &rows {
        let kind: String = row.try_get("diff_type")?;
        match kind.as_str() {
            "removed" => diff.removed.push(entry_from_row(row, "from_")?),
            "added" => diff.added.push(entry_from_row(row, "to_")?),
            "modified" => diff
                .modified
                .push((entry_from_row(row, "from_")?, entry_from_row(row, "to_")?)),
            other => bail!("unexpected diff_type {other:?}"),
        }
    }
    Ok(diff)
}

/// Every row of both tables at `commit`. Only for `--full-tree`.
pub async fn load_side(pool: &SqlitePool, commit: &Commit) -> Result<Vec<Entry>> {
    let size = size_column(pool, commit).await?;
    let mut out = Vec::new();
    for table in [Table::Dirs, Table::Files] {
        // Audited: `commit` is hex by construction
        // and the rest is `Table`'s own constants.
        let sql = Sql::dynamic(
            sql_id!("dirtree_diff.list_entries_at_commit"),
            format!(
                "SELECT {} FROM dolt_at_{}('{commit}')",
                table.columns("", "", size),
                table.name()
            ),
        );
        let rows = sql
            .query()
            .fetch_all(pool)
            .await
            .context("load full tree")?;
        for row in &rows {
            out.push(entry_from_row(row, "")?);
        }
    }
    Ok(out)
}

/// Rows at or above `threshold` bytes — the duplicate candidates.
///
/// A full scan of both tables. Neither carries an index on its size, so
/// the filter saves transfer and grouping work, not the scan.
pub async fn duplicate_candidates(
    pool: &SqlitePool,
    commit: &Commit,
    threshold: i64,
) -> Result<Vec<Entry>> {
    if threshold <= 0 {
        return Ok(Vec::new());
    }
    tracing::info!(
        commit = %commit, threshold,
        "scanning the tree for duplicate content — this is a full corpus scan"
    );
    let size = size_column(pool, commit).await?;
    let mut out = Vec::new();
    for table in [Table::Dirs, Table::Files] {
        // Audited: `commit` is hex by construction,
        // `threshold` is an i64 rendered by Rust, not caller text, and
        // the rest is `Table`'s own constants.
        let sql = Sql::dynamic(
            sql_id!("dirtree_diff.list_large_entries_at_commit"),
            format!(
                "SELECT {} FROM dolt_at_{}('{commit}') WHERE {size} >= {threshold}",
                table.columns("", "", size),
                table.name()
            ),
        );
        let rows = sql
            .query()
            .fetch_all(pool)
            .await
            .context("duplicate candidates")?;
        for row in &rows {
            out.push(entry_from_row(row, "")?);
        }
    }
    Ok(out)
}

/// digest -> a path holding it at `commit`, for every digest found.
/// Each `(kind, digest)` is looked up in the table its kind lives in,
/// so a directory digest never costs the `files` scan. One statement
/// per table, so one scan, however many digests are wanted.
pub async fn lookup_digests(
    pool: &SqlitePool,
    commit: &Commit,
    wanted: &std::collections::BTreeSet<(String, String)>,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut found = std::collections::BTreeMap::new();
    for table in [Table::Dirs, Table::Files] {
        let digests: Vec<&String> = wanted
            .iter()
            .filter(|(kind, _)| Table::for_kind(kind) == table)
            .map(|(_, digest)| digest)
            .collect();
        if digests.is_empty() {
            continue;
        }
        if table == Table::Files {
            tracing::info!(
                commit = %commit, digests = digests.len(),
                "scanning the corpus for unmatched digests — `files` has no blake3 index, \
                 so this is a full scan"
            );
        }
        // Audited: `commit` is hex by construction,
        // the table name is `Table`'s own constant, and the digests are
        // one bound JSON array.
        let sql = Sql::dynamic(
            sql_id!("dirtree_diff.find_entries_by_digest"),
            format!(
                "SELECT id, hex(blake3) AS h FROM dolt_at_{}('{commit}') \
             WHERE hex(blake3) IN (SELECT value FROM json_each(?))",
                table.name()
            ),
        );
        let rows = sql
            .query()
            .bind(serde_json::to_string(&digests)?)
            .fetch_all(pool)
            .await
            .context("digest lookup")?;
        for row in &rows {
            let h: String = row.try_get("h")?;
            let id: Option<String> = row.try_get("id")?;
            found.entry(h).or_insert_with(|| id.unwrap_or_default());
        }
    }
    Ok(found)
}

/// `path[#ref]`, the way each side is named on the command line.
#[derive(Debug, Clone)]
pub struct SideSpec {
    pub db: PathBuf,
    pub reference: String,
}

impl FromStr for SideSpec {
    type Err = anyhow::Error;

    fn from_str(spec: &str) -> Result<Self> {
        let (db, reference) = match spec.rsplit_once('#') {
            Some((db, r)) if !r.is_empty() => (db, r),
            _ => (spec, "HEAD"),
        };
        Ok(SideSpec {
            db: PathBuf::from(db),
            reference: reference.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_spec_defaults_to_head() {
        let s: SideSpec = "scans.doltlite_db".parse().unwrap();
        assert_eq!(s.db, PathBuf::from("scans.doltlite_db"));
        assert_eq!(s.reference, "HEAD");
    }

    #[test]
    fn a_side_spec_takes_a_ref_after_a_hash() {
        let s: SideSpec = "scans.doltlite_db#nightly".parse().unwrap();
        assert_eq!(s.db, PathBuf::from("scans.doltlite_db"));
        assert_eq!(s.reference, "nightly");
    }

    #[test]
    fn only_the_last_hash_splits() {
        let s: SideSpec = "od.d/a#b.doltlite_db#main".parse().unwrap();
        assert_eq!(s.db, PathBuf::from("od.d/a#b.doltlite_db"));
        assert_eq!(s.reference, "main");
    }

    #[test]
    fn commits_must_be_hex() {
        assert!(Commit::parse("deadBEEF00").is_ok());
        assert!(Commit::parse("").is_err());
        // The shape that matters: anything that could close the quote.
        assert!(Commit::parse("abc'); DROP TABLE files;--").is_err());
    }
}
