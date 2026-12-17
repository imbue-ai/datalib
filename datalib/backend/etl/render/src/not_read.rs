//! The one row saying which of a raw store's tables no render reads. A source
//! that stores everything in an export and renders part of it would otherwise
//! hold data a person can only find by opening the store.

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw::SHARED_TABLES;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_sql::{sql, sql_id, Sql};
use sqlx::SqlitePool;

/// What the machinery under a download keeps, beside [`SHARED_TABLES`], and no
/// export holds.
const THE_DOWNLOADS_OWN: &[&str] = &["ingested_files", "read_marks", "cas_objects", "coverage"];

/// The raw "table" the row's key names, for
/// [`ReadScope::Whole`](crate::processor::ReadScope::Whole).
pub const SCOPE: &str = "unrendered_tables";

/// Stored tables that hold rows and are not in `read`, with their row counts,
/// by name. What the store keeps for itself is no part of an export.
pub async fn tables_not_read(pool: &SqlitePool, read: &[&str]) -> Result<Vec<(String, i64)>> {
    let names: Vec<String> = sql!(
        "etl.render.list_raw_tables",
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
         AND name NOT LIKE 'dolt_%' AND name NOT LIKE '%\\_bookkeeping' ESCAPE '\\' ORDER BY name"
    )
    .query_scalar()
    .fetch_all(pool)
    .await
    .context("list the store's tables")?;
    let mut out = Vec::new();
    for name in names {
        if read.contains(&name.as_str())
            || SHARED_TABLES.contains(&name.as_str())
            || THE_DOWNLOADS_OWN.contains(&name.as_str())
        {
            continue;
        }
        // Audited: the name comes from `sqlite_master` and is quoted.
        let sql = Sql::dynamic(
            sql_id!("etl.render.count_rows_of_unread_table"),
            format!("SELECT COUNT(*) FROM \"{}\"", name.replace('"', "\"\"")),
        );
        let rows: i64 = sql
            .query_scalar()
            .fetch_one(pool)
            .await
            .with_context(|| format!("count {name}"))?;
        if rows > 0 {
            out.push((name, rows));
        }
    }
    Ok(out)
}

/// The row for what [`tables_not_read`] found, naming a few of them. `None` when
/// a render reads everything.
pub fn tables_not_read_row(source_id: &str, tables: &[(String, i64)]) -> Option<ProblemRow> {
    const NAMED: usize = 5;
    if tables.is_empty() {
        return None;
    }
    let rows: i64 = tables.iter().map(|(_, n)| n).sum();
    let names: Vec<&str> = tables.iter().take(NAMED).map(|(t, _)| t.as_str()).collect();
    let more = match tables.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let (rows, them) = match rows {
        1 => (
            "1 row".to_string(),
            "is stored, but no page shows it and search cannot find it",
        ),
        n => (
            format!("{n} rows"),
            "are stored, but no page shows them and search cannot find them",
        ),
    };
    let in_tables = match tables.len() {
        1 => "1 table".to_string(),
        n => format!("{n} tables"),
    };
    Some(ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Entity(&format!("{SCOPE}:all")),
        None,
        Severity::Warning,
        Problem::explained(
            Reason::DeliberateLoss,
            None,
            &format!("{rows} in {in_tables} {them}: {}{more}", names.join(", ")),
        ),
    ))
}

/// Whether `row` is the one [`tables_not_read_row`] makes, whose explanation
/// is its whole title: nothing of it was trimmed, it is stored whole.
pub fn is_its_row(row: &ProblemRow) -> bool {
    row.scope_key.strip_suffix(":all") == Some(SCOPE)
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::test_sql;
    /// A table nothing reads is named with its rows; one a render reads, an
    /// empty one and the store's own are not.
    #[tokio::test]
    async fn only_a_table_holding_rows_that_nothing_reads_is_named() {
        let d = tempfile::tempdir().unwrap();
        let pool = datalib_etl::doltlite_raw::open(&d.path().join("p.doltlite_db"), &[])
            .await
            .unwrap();
        for sql in [
            test_sql!("CREATE TABLE shares (id TEXT)"),
            test_sql!("INSERT INTO shares VALUES ('a')"),
            test_sql!("CREATE TABLE education (id TEXT)"),
            test_sql!("INSERT INTO education VALUES ('Starfleet Academy'), ('Tactical')"),
            test_sql!("CREATE TABLE education_bookkeeping (id TEXT)"),
            test_sql!("INSERT INTO education_bookkeeping VALUES ('a')"),
            test_sql!("CREATE TABLE skills (id TEXT)"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        let found = tables_not_read(&pool, &["shares"]).await.unwrap();
        assert_eq!(found, [("education".to_string(), 2)]);
        let row = tables_not_read_row("li", &found).unwrap();
        assert_eq!(row.scope_key, "unrendered_tables:all");
        assert_eq!(row.severity, Severity::Warning);
        assert_eq!(
            row.sample,
            "2 rows in 1 table are stored, but no page shows them and search cannot find them: \
             education"
        );
        assert!(is_its_row(&row));
        assert!(tables_not_read_row("li", &[]).is_none());
        pool.close().await;
    }
}
