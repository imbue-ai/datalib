//! What a source that renders no documents holds: the rows of one raw
//! table (`SourceType::item_table`), its Items count on the Manage screen.

use std::path::Path;

use anyhow::{Context, Result};
use datalib_sql::{sql, sql_id, Sql};

/// Rows in `table` of the source's raw store at its HEAD. `None` before
/// the first download commits, or when the store has no such table:
/// "never counted", not zero.
pub async fn count(data_root: &Path, raw_rel: &str, table: &'static str) -> Result<Option<i64>> {
    let store = datalib_etl::raw_layout::entities_db(&data_root.join(raw_rel));
    if !store.is_file() {
        return Ok(None);
    }
    let Some(reader) = datalib_etl::doltlite_raw::open_reader(&store, None).await? else {
        return Ok(None);
    };
    let pool = reader.pool().clone();
    let counted = async {
        let has: bool = sql!(
            "datalib_step.items.has_item_table",
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)"
        )
        .query_scalar()
        .bind(table)
        .fetch_one(&pool)
        .await
        .with_context(|| format!("look for {table} in {}", store.display()))?;
        if !has {
            return Ok(None);
        }
        // Audited: `table` is a `&'static str` from `SourceType::item_table`.
        let n: i64 = Sql::dynamic(
            sql_id!("datalib_step.items.count_item_rows"),
            format!("SELECT COUNT(*) FROM \"{}\"", table.replace('"', "\"\"")),
        )
        .query_scalar()
        .fetch_one(&pool)
        .await
        .with_context(|| format!("count {table} in {}", store.display()))?;
        anyhow::Ok(Some(n))
    }
    .await;
    pool.close().await;
    counted
}
