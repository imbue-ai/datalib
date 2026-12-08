//! Deleting rows because upstream stopped serving them.
//!
//! A downloader that only ever upserts cannot tell "deleted" from "not
//! mentioned this time", so every prune here rests on the caller having
//! *re-enumerated* something completely: a PR's whole comment list, a
//! channel's history over a bounded time window, an account's whole
//! conversation index. What belongs in this file is the part that is the
//! same every time — the SQL, and the judgement about when a proposed
//! deletion is too large to believe.
//!
//! What does not belong here is the decision that an enumeration *was*
//! complete. That is provider knowledge and stays in the provider.

use std::collections::HashSet;

use anyhow::{Context, Result};
use datalib_source_common::WhenDeletedUpstream;
use datalib_sql::{sql_id, Sql};
use sqlx::{Sqlite, SqlitePool, Transaction};

/// The rows of a table a prune looks at: the bound the caller
/// re-enumerated.
///
/// Table, index and column names are interpolated; callers pass trusted
/// identifiers. Values are bound.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    /// Every row, which is only right when the caller enumerated the
    /// whole upstream collection.
    All,
    /// The rows whose columns equal the values, as `(column, value)`
    /// pairs — `[("repo_full_name", repo), ("pr_number", num)]` for one
    /// PR's comments — read through `index`, which leads with those
    /// columns. The statement names it (`INDEXED BY`), so a renamed or
    /// dropped index is an error rather than a walk of the table.
    By {
        index: &'a str,
        equal: &'a [(&'a str, &'a str)],
    },
}

impl<'a> Scope<'a> {
    pub fn by(index: &'a str, equal: &'a [(&'a str, &'a str)]) -> Self {
        Self::By { index, equal }
    }

    fn values(&self) -> impl Iterator<Item = &'a str> {
        let equal: &'a [(&'a str, &'a str)] = match *self {
            Self::All => &[],
            Self::By { equal, .. } => equal,
        };
        equal.iter().map(|(_, value)| *value)
    }
}

/// Delete the rows of `table` inside `scope` whose id is not in `keep`,
/// their bookkeeping sidecars and their fetch problems. Returns the ids
/// that went.
pub async fn prune_scope(
    pool: &SqlitePool,
    table: &str,
    scope: Scope<'_>,
    keep: &HashSet<String>,
) -> Result<Vec<String>> {
    let mut tx = pool.begin().await.context("begin prune tx")?;
    let gone = prune_scope_in_tx(&mut tx, table, scope, keep).await?;
    tx.commit().await.context("commit prune tx")?;
    Ok(gone)
}

/// [`prune_scope`] inside the caller's transaction, so the rows that
/// replace a collection and the prune of what it lost land together.
pub async fn prune_scope_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    scope: Scope<'_>,
    keep: &HashSet<String>,
) -> Result<Vec<String>> {
    let gone = unlisted_in_tx(tx, table, scope, keep).await?;
    delete_ids_in_tx(tx, table, &gone).await?;
    Ok(gone)
}

/// What a re-enumeration found missing upstream, and what became of it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unlisted {
    /// Deleted here because upstream deleted them.
    pub deleted: Vec<String>,
    /// Upstream no longer has them; the source keeps its copy.
    pub kept: Vec<String>,
}

/// [`prune_scope_in_tx`] for a source that lets a person keep what
/// upstream deleted (`docs/dev/deleted_upstream.md`): with
/// `KeepLocalCopy` the rows stay and come back as `kept`.
pub async fn follow_deletions_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    when: WhenDeletedUpstream,
    table: &str,
    scope: Scope<'_>,
    keep: &HashSet<String>,
) -> Result<Unlisted> {
    let gone = unlisted_in_tx(tx, table, scope, keep).await?;
    if when.keeps() {
        return Ok(Unlisted {
            deleted: Vec::new(),
            kept: gone,
        });
    }
    delete_ids_in_tx(tx, table, &gone).await?;
    Ok(Unlisted {
        deleted: gone,
        kept: Vec::new(),
    })
}

/// The statement that lists the ids of `table` inside `scope`, its
/// values bound in order.
pub fn scope_ids_sql(table: &str, scope: Scope<'_>) -> String {
    let mut select = format!("SELECT id FROM {table}");
    if let Scope::By { index, equal } = scope {
        select.push_str(" INDEXED BY ");
        select.push_str(index);
        for (i, (col, _)) in equal.iter().enumerate() {
            select.push_str(if i == 0 { " WHERE " } else { " AND " });
            select.push_str(col);
            select.push_str(" = ?");
        }
    }
    select
}

/// The ids of `table` inside `scope` that are not in `keep`.
async fn unlisted_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    scope: Scope<'_>,
    keep: &HashSet<String>,
) -> Result<Vec<String>> {
    let select = Sql::dynamic(
        sql_id!("etl.prune.list_ids_in_scope"),
        scope_ids_sql(table, scope),
    );
    // Audited: `table`, the index and every column are the caller's
    // constants or a `CasEdgeRow`'s names; the scope values are bound
    // below.
    let mut q = select.query_scalar::<String>();
    for val in scope.values() {
        q = q.bind(val.to_string());
    }
    let present: Vec<String> = q
        .fetch_all(&mut **tx)
        .await
        .with_context(|| format!("list {table} ids in scope for prune"))?;

    Ok(present
        .into_iter()
        .filter(|id| !keep.contains(id))
        .collect())
}

/// Delete `table`'s rows by id, with their sidecars and fetch problems.
/// Returns how many rows went.
pub async fn delete_ids_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    gone: &[String],
) -> Result<u64> {
    let mut removed = 0;
    for chunk in gone.chunks(crate::bulk::SQL_CHUNK) {
        let mut placeholders = String::new();
        crate::bulk::push_placeholder_list(&mut placeholders, chunk.len());
        for (i, sql) in [
            format!("DELETE FROM {table} WHERE id IN ({placeholders})"),
            format!("DELETE FROM {table}_bookkeeping WHERE id IN ({placeholders})"),
        ]
        .into_iter()
        .enumerate()
        {
            // Audited: `table` is a `&'static str`; the IN-list is a `?,?,?`
            // run sized from the chunk and every id is bound.
            let mut q =
                Sql::dynamic(sql_id!("etl.prune.delete_rows_and_sidecars_by_id"), sql).query();
            for id in chunk {
                q = q.bind(id.clone());
            }
            let done = q
                .execute(&mut **tx)
                .await
                .with_context(|| format!("prune {table}"))?;
            if i == 0 {
                removed += done.rows_affected();
            }
        }
        delete_problems_in_tx(tx, table, &placeholders, chunk).await?;
    }
    Ok(removed)
}

/// One record's problems, for a record upstream no longer has.
pub async fn delete_record_problems_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    id: &str,
) -> Result<()> {
    delete_problems_in_tx(tx, table, "?", std::slice::from_ref(&id.to_string())).await
}

/// A record upstream no longer has cannot fail to fetch, so its problem
/// goes with it rather than standing for good.
pub(crate) async fn delete_problems_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    placeholders: &str,
    ids: &[String],
) -> Result<()> {
    let sql = Sql::dynamic(
        sql_id!("etl.prune.delete_problems_of_ids"),
        format!(
            "DELETE FROM problems INDEXED BY problems_by_scope \
         WHERE scope_kind = ? AND scope_key IN ({placeholders})"
        ),
    );
    // Audited: the IN-list is a `?,?,?` run sized from `ids`; every key is
    // bound.
    let mut q = sql
        .query()
        .bind(datalib_problems::ScopeKind::Entity.as_str());
    for id in ids {
        q = q.bind(format!("{table}:{id}"));
    }
    q.execute(&mut **tx)
        .await
        .with_context(|| format!("delete the problems of pruned {table} rows"))?;
    Ok(())
}

/// The column a delete matches its owners on, and the index that leads
/// with it, which the statements name (`INDEXED BY`).
#[derive(Debug, Clone, Copy)]
pub struct OwnedBy<'a> {
    pub index: &'a str,
    pub column: &'a str,
}

/// Delete the rows of `table` whose owner column is one of `owners`, their
/// bookkeeping sidecars and their fetch problems: the CAS edges of records
/// a prune removed.
/// Returns how many rows went.
///
/// `table` and the names in `by` are interpolated; callers pass trusted
/// identifiers. The owners are bound.
pub async fn delete_owned(
    pool: &SqlitePool,
    table: &str,
    by: OwnedBy<'_>,
    owners: &[String],
) -> Result<u64> {
    let mut tx = pool.begin().await.context("begin delete_owned tx")?;
    let removed = delete_owned_in_tx(&mut tx, table, by, owners).await?;
    tx.commit().await.context("commit delete_owned tx")?;
    Ok(removed)
}

/// [`delete_owned`] inside the caller's transaction.
pub async fn delete_owned_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    table: &str,
    by: OwnedBy<'_>,
    owners: &[String],
) -> Result<u64> {
    let OwnedBy {
        index,
        column: owner_column,
    } = by;
    let mut removed = 0;
    for chunk in owners.chunks(crate::bulk::SQL_CHUNK) {
        let mut placeholders = String::new();
        crate::bulk::push_placeholder_list(&mut placeholders, chunk.len());
        let sidecar = format!(
            "DELETE FROM {table}_bookkeeping WHERE id IN \
             (SELECT id FROM {table} INDEXED BY {index} WHERE {owner_column} IN ({placeholders}))"
        );
        let problems = format!(
            "DELETE FROM problems INDEXED BY problems_by_scope \
             WHERE scope_kind = '{entity}' AND scope_key IN \
             (SELECT '{table}:' || id FROM {table} INDEXED BY {index} \
              WHERE {owner_column} IN ({placeholders}))",
            entity = datalib_problems::ScopeKind::Entity.as_str(),
        );
        let rows = format!(
            "DELETE FROM {table} INDEXED BY {index} WHERE {owner_column} IN ({placeholders})"
        );
        for (i, sql) in [sidecar, problems, rows].into_iter().enumerate() {
            // Audited: `table`, `index` and `owner_column` are the caller's
            // constants or a `CasEdgeRow`'s names, the scope kind a closed vocabulary's spelling; the
            // IN-list is a `?,?,?` run sized from the chunk and every owner
            // is bound.
            let mut q = Sql::dynamic(sql_id!("etl.prune.delete_rows_by_owner"), sql).query();
            for id in chunk {
                q = q.bind(id.clone());
            }
            let done = q
                .execute(&mut **tx)
                .await
                .with_context(|| format!("delete owned {table}"))?;
            if i == 2 {
                removed += done.rows_affected();
            }
        }
    }
    Ok(removed)
}

/// Note that a prune took place, loudly when it was a big one.
///
/// A prune taking most of a collection is not refused, though our own
/// enumeration narrowing — a new page cap, a changed filter, a downgraded
/// token — looks exactly like a mass deletion. Deleting a row here is a
/// commit, so the previous commit still has it: `dolt_diff_<table>` names
/// what went and `dolt_at_<table>('HEAD^1')` reads it back (see
/// `docs/dev/doltlite.md`). Nothing is lost, so there is nothing to
/// protect against by refusing.
///
/// Refusing would leave the store holding rows upstream no longer has,
/// with nothing recording the divergence, and its remedy would be a full
/// re-download.
///
/// A large prune is still logged, because it is worth a look, whichever
/// explanation turns out to be right.
pub fn record(collection: &str, held: usize, gone: usize) {
    if gone == 0 {
        return;
    }
    // A prune of most of a collection is either a real clear-out or a
    // narrowed enumeration, and this line is where someone starts telling
    // them apart.
    let mostly = held > 10 && gone * 2 > held;
    if mostly {
        tracing::warn!(
            event = "prune_large",
            collection,
            held,
            removed = gone,
            "this run deleted most of a collection. If that is not what you \
             did upstream, our enumeration may have narrowed — the old rows \
             are still in history: dolt_diff_<table> names them and \
             dolt_at_<table>('HEAD^1') reads them back"
        );
    } else {
        tracing::info!(
            event = "pruned",
            collection,
            held,
            removed = gone,
            "pruned rows the upstream no longer has"
        );
    }
}

/// Note the rows a source kept although upstream no longer has them.
/// Counted every run, so the line says how many the copy holds that
/// upstream does not, not how many went this time.
pub fn record_kept(collection: &str, kept: usize) {
    if kept == 0 {
        return;
    }
    tracing::info!(
        event = "kept_deleted_upstream",
        collection,
        kept,
        "kept rows upstream no longer has, as when_deleted_upstream = \"keep_local_copy\" says"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    use datalib_sql::test_sql;
    /// With `keep_local_copy`, a re-enumeration that leaves rows out
    /// names them and deletes nothing: not the row, its sidecar or its
    /// problem.
    #[tokio::test(flavor = "multi_thread")]
    async fn keep_local_copy_names_what_upstream_lost_and_deletes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let pool = open_notes(&d.path().join("t.doltlite_db")).await;
        for id in ["a", "b"] {
            test_sql!("INSERT INTO notes (id, owner, payload) VALUES (?, 'x', '{}')")
                .query()
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            record_failed(&pool, id).await;
        }
        let keep: HashSet<String> = ["a".to_string()].into_iter().collect();
        let mut tx = pool.begin().await.unwrap();
        let kept = follow_deletions_in_tx(
            &mut tx,
            WhenDeletedUpstream::KeepLocalCopy,
            "notes",
            Scope::All,
            &keep,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            kept,
            Unlisted {
                deleted: vec![],
                kept: vec!["b".to_string()],
            }
        );
        let sidecars: i64 = test_sql!("SELECT COUNT(*) FROM notes_bookkeeping")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(sidecars, 2);
        assert_eq!(problem_keys(&pool).await, ["notes:a", "notes:b"]);

        let mut tx = pool.begin().await.unwrap();
        let deleted = follow_deletions_in_tx(
            &mut tx,
            WhenDeletedUpstream::DeleteLocalCopy,
            "notes",
            Scope::All,
            &keep,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(deleted.deleted, ["b".to_string()]);
        assert_eq!(problem_keys(&pool).await, ["notes:a"]);
    }

    const NOTES_BY_OWNER: &str = "notes_by_owner";
    const OWNER: OwnedBy<'static> = OwnedBy {
        index: NOTES_BY_OWNER,
        column: "owner",
    };

    // With its bookkeeping sidecar, because that is the shape every
    // caller has and `prune_scope` clears both. A table without one is
    // not an entity table and has no business being pruned here.
    async fn open_notes(db: &std::path::Path) -> SqlitePool {
        let ddl = [
            "CREATE TABLE IF NOT EXISTS notes (
             id TEXT PRIMARY KEY, owner TEXT NOT NULL, payload TEXT )"
                .to_string(),
            format!("CREATE INDEX IF NOT EXISTS {NOTES_BY_OWNER} ON notes (owner)"),
            crate::doltlite_raw::bookkeeping_ddl_for("notes"),
        ];
        let slices: Vec<&str> = ddl.iter().map(String::as_str).collect();
        crate::doltlite_raw::open(db, &slices).await.unwrap()
    }

    async fn record_failed(pool: &SqlitePool, id: &str) {
        let mut tx = pool.begin().await.unwrap();
        crate::doltlite_raw::record_object_error(
            &mut tx,
            "notes",
            id,
            "HTTP 500",
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn problem_keys(pool: &SqlitePool) -> Vec<String> {
        test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
            .query_scalar()
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// A record upstream no longer has takes its fetch problem with it,
    /// whichever way it is pruned; a kept record keeps its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pruned_record_takes_its_problem_with_it() {
        let d = tempfile::tempdir().unwrap();
        let pool = open_notes(&d.path().join("t.doltlite_db")).await;
        for (id, owner) in [("a", "x"), ("b", "x"), ("e1", "gone")] {
            test_sql!("INSERT INTO notes (id, owner, payload) VALUES (?, ?, '{}')")
                .query()
                .bind(id)
                .bind(owner)
                .execute(&pool)
                .await
                .unwrap();
            record_failed(&pool, id).await;
        }
        let keep: HashSet<String> = ["a".to_string()].into_iter().collect();
        prune_scope(
            &pool,
            "notes",
            Scope::by(NOTES_BY_OWNER, &[("owner", "x")]),
            &keep,
        )
        .await
        .unwrap();
        delete_owned(&pool, "notes", OWNER, &["gone".to_string()])
            .await
            .unwrap();
        assert_eq!(problem_keys(&pool).await, ["notes:a"]);
    }

    /// `prune_scope` must delete inside its scope and nowhere else. The
    /// scope is the whole safety story, since nothing refuses a large
    /// prune: a scope that leaks deletes rows the caller never enumerated.
    #[tokio::test(flavor = "multi_thread")]
    async fn prune_scope_deletes_only_inside_its_scope() {
        let d = tempfile::tempdir().unwrap();
        let pool = open_notes(&d.path().join("t.doltlite_db")).await;
        for (id, owner) in [("a", "x"), ("b", "x"), ("c", "y")] {
            test_sql!("INSERT INTO notes (id, owner, payload) VALUES (?, ?, '{}')")
                .query()
                .bind(id)
                .bind(owner)
                .execute(&pool)
                .await
                .unwrap();
        }

        // Owner x was re-enumerated and only `a` came back.
        let keep: HashSet<String> = ["a".to_string()].into_iter().collect();
        let gone = prune_scope(
            &pool,
            "notes",
            Scope::by(NOTES_BY_OWNER, &[("owner", "x")]),
            &keep,
        )
        .await
        .unwrap();
        assert_eq!(gone, vec!["b".to_string()]);

        let mut left: Vec<String> = test_sql!("SELECT id FROM notes ORDER BY id")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        left.sort();
        assert_eq!(
            left,
            vec!["a".to_string(), "c".to_string()],
            "`c` belongs to another owner, which this walk said nothing about",
        );
    }

    /// An empty scope is the whole table, and an empty `keep` with it would
    /// delete everything — correct, but only for a caller that really did
    /// enumerate the whole collection and get nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_empty_scope_covers_the_table() {
        let d = tempfile::tempdir().unwrap();
        let pool = open_notes(&d.path().join("t.doltlite_db")).await;
        for id in ["a", "b"] {
            test_sql!("INSERT INTO notes (id, owner, payload) VALUES (?, 'x', '{}')")
                .query()
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        let keep: HashSet<String> = ["a".to_string()].into_iter().collect();
        let gone = prune_scope(&pool, "notes", Scope::All, &keep)
            .await
            .unwrap();
        assert_eq!(gone, vec!["b".to_string()]);
    }

    /// A pruned record's edges go with it, and nobody else's.
    #[tokio::test(flavor = "multi_thread")]
    async fn delete_owned_removes_only_the_named_owners_rows() {
        let d = tempfile::tempdir().unwrap();
        let pool = open_notes(&d.path().join("t.doltlite_db")).await;
        for (id, owner) in [("e1", "gone"), ("e2", "gone"), ("e3", "kept")] {
            test_sql!("INSERT INTO notes (id, owner, payload) VALUES (?, ?, '{}')")
                .query()
                .bind(id)
                .bind(owner)
                .execute(&pool)
                .await
                .unwrap();
        }
        let n = delete_owned(&pool, "notes", OWNER, &["gone".to_string()])
            .await
            .unwrap();
        assert_eq!(n, 2);
        let left: Vec<String> = test_sql!("SELECT id FROM notes")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(left, vec!["e3".to_string()]);
    }
}
