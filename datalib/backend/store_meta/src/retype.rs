//! Brings a table to the columns its DDL declares by copying its rows
//! into a new table made from that DDL. It is how a store whose declared
//! types change (`VARCHAR(64)` to `TEXT`) keeps every row: SQLite cannot
//! change a column's declared type in place.

use anyhow::{Context, Result};
use datalib_sql::{sql, sql_id, Sql};
use sqlx::SqliteConnection;

/// Moves `table` aside, creates it again from `create_sql` and copies
/// every stored column of every row into it, then drops the old table
/// and, with it, its indexes, which the caller creates again. A stored
/// column the DDL does not declare fails the copy; a declared column the
/// store lacks takes its default. In a doltlite store the rows' content
/// is unchanged, so the copy changes no row in the commit's diff.
pub async fn copy_into_declared(
    conn: &mut SqliteConnection,
    create_sql: &str,
    table: &str,
) -> Result<()> {
    let columns: Vec<String> = sql!(
        "store_meta.list_stored_columns",
        "SELECT name FROM pragma_table_xinfo(?) WHERE hidden = 0 ORDER BY cid"
    )
    .query_scalar()
    .bind(table)
    .fetch_all(&mut *conn)
    .await
    .with_context(|| format!("list the columns of {table}"))?;
    let aside = format!("{table}__datalib_copy");
    let list = columns
        .iter()
        .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    // Audited: `table` and `create_sql` are the caller's own static DDL,
    // and every column name is quoted.
    let steps = [
        (
            sql_id!("store_meta.copy_move_table_aside"),
            format!("ALTER TABLE {table} RENAME TO {aside}"),
        ),
        (
            sql_id!("store_meta.copy_create_declared_table"),
            create_sql.to_string(),
        ),
        (
            sql_id!("store_meta.copy_rows_into_declared_table"),
            format!("INSERT INTO {table} ({list}) SELECT {list} FROM {aside}"),
        ),
        (
            sql_id!("store_meta.copy_drop_table_aside"),
            format!("DROP TABLE {aside}"),
        ),
    ];
    for (id, text) in steps {
        Sql::dynamic(id, text)
            .query()
            .execute(&mut *conn)
            .await
            .with_context(|| format!("copy {table} into the shape its DDL declares"))?;
    }
    Ok(())
}
