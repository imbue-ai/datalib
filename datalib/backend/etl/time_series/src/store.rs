//! Opening a time-series store and the statements that read and write
//! it. A source's store (`<group>/render_time_series`) holds its rows
//! and their chunks; the index (`unified_time_series_index/
//! time_series_index`) holds every source's rows and where each source's
//! store is, and no points.

use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw::{self, StoreKind};
use datalib_sql::{sql, sql_id, Sql};
use datalib_time_series_schema::{
    TimeKind, TimeSeriesChunkRow, TimeSeriesRow, TimeSeriesSourceRow, ValueType,
};
use sqlx::{Row, SqliteConnection, SqliteExecutor, SqlitePool};

use crate::chunk::month_of;

pub use datalib_runtime::layout::TIME_SERIES_DB as DB;

fn ddl(kind: StoreKind) -> Vec<&'static str> {
    match kind {
        StoreKind::TimeSeriesIndex => datalib_time_series_schema::index_ddl(),
        _ => {
            let mut ddl = datalib_time_series_schema::store_ddl();
            ddl.push(datalib_problems::DDL[0].1);
            ddl.push(datalib_schema::organize_tables::raw_cursor::DDL[0].1);
            ddl
        }
    }
}

/// Open `db_path` as its one writer, creating the tables `kind` has.
/// The open records `kind`, the shape and the ladders' versions in
/// `_datalib_meta`; a store in an older shape is rebuilt empty. The
/// schema is committed before this returns.
pub async fn open(db_path: &Path, kind: StoreKind) -> Result<SqlitePool> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pool = doltlite_raw::open_derived(db_path, &ddl(kind), kind)
        .await
        .with_context(|| format!("open the time-series store at {}", db_path.display()))?;
    Ok(pool)
}

/// The shape `open` records in `_datalib_meta`: what a launch's prepare
/// pass compares to decide whether the store must be rebuilt, and what
/// every reader requires before it reads a row.
pub fn shape(kind: StoreKind) -> datalib_store_meta::Shape {
    doltlite_raw::derived_shape(&ddl(kind), &[])
}

/// A store of `kind` somebody else writes, read at `commit` (its newest
/// when `None`), and only in this build's [`shape`]: the one way to open
/// one for reading. `None` when it holds no commit yet; a store in
/// another shape is refused, naming the step that writes it.
pub async fn open_reader(
    db_path: &Path,
    commit: Option<&str>,
    kind: StoreKind,
) -> Result<Option<doltlite_raw::Reader>> {
    let Some(reader) = doltlite_raw::open_reader(db_path, commit).await? else {
        return Ok(None);
    };
    let checked = datalib_store_meta::read(reader.pool())
        .await
        .and_then(|meta| {
            let step = datalib_store_meta::step_of(db_path);
            datalib_store_meta::require(db_path, step.as_deref(), meta.as_ref(), &shape(kind))
        });
    if let Err(e) = checked {
        reader.close().await;
        return Err(e);
    }
    Ok(Some(reader))
}

const ROW_COLUMNS: &str = "time_series_id, source_id, about_uuid, about_name, name, \
     human_name, unit, value_type, time_kind, point_count, first_t, last_t";

/// Every time series a store holds, without its points.
pub async fn rows(db: impl SqliteExecutor<'_>) -> Result<Vec<TimeSeriesRow>> {
    let sql = Sql::dynamic(
        sql_id!("etl.time_series.list_series"),
        format!("SELECT {ROW_COLUMNS} FROM time_series ORDER BY time_series_id"),
    );
    // Safe: the column list is a constant.
    let rows = sql
        .query()
        .fetch_all(db)
        .await
        .context("read time_series")?;
    rows.iter().map(row_of).collect()
}

fn row_of(r: &sqlx::sqlite::SqliteRow) -> Result<TimeSeriesRow> {
    let time_kind: String = r.try_get("time_kind")?;
    let value_type: String = r.try_get("value_type")?;
    Ok(TimeSeriesRow {
        time_series_id: r.try_get("time_series_id")?,
        source_id: r.try_get("source_id")?,
        about_uuid: r.try_get("about_uuid")?,
        about_name: r.try_get("about_name")?,
        name: r.try_get("name")?,
        human_name: r.try_get("human_name")?,
        unit: r.try_get("unit")?,
        value_type: ValueType::parse(&value_type).with_context(|| {
            format!("a time series of values {value_type:?}, which this build does not know")
        })?,
        time_kind: TimeKind::parse(&time_kind).with_context(|| {
            format!("a time series of kind {time_kind:?}, which this build does not know")
        })?,
        point_count: r.try_get("point_count")?,
        first_t: r.try_get("first_t")?,
        last_t: r.try_get("last_t")?,
    })
}

pub async fn write_row(conn: &mut SqliteConnection, row: &TimeSeriesRow) -> Result<()> {
    let sql = Sql::dynamic(
        sql_id!("etl.time_series.upsert_series"),
        format!(
            "INSERT OR REPLACE INTO time_series ({ROW_COLUMNS}) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        ),
    );
    // Safe: the column list is a constant and every value is bound.
    sql.query()
        .bind(&row.time_series_id)
        .bind(&row.source_id)
        .bind(&row.about_uuid)
        .bind(&row.about_name)
        .bind(&row.name)
        .bind(&row.human_name)
        .bind(&row.unit)
        .bind(row.value_type.as_str())
        .bind(row.time_kind.as_str())
        .bind(row.point_count)
        .bind(row.first_t)
        .bind(row.last_t)
        .execute(conn)
        .await
        .with_context(|| format!("write time series {}", row.time_series_id))?;
    Ok(())
}

pub async fn remove_row(conn: &mut SqliteConnection, time_series_id: &str) -> Result<()> {
    sql!(
        "etl.time_series.delete_series",
        "DELETE FROM time_series WHERE time_series_id = ?"
    )
    .query()
    .bind(time_series_id)
    .execute(conn)
    .await
    .context("delete a time series")?;
    Ok(())
}

const CHUNK_COLUMNS: &str = "time_series_id, first_t, last_t, n, min, max, sum, encoding, points";

fn chunk_of(r: &sqlx::sqlite::SqliteRow) -> Result<TimeSeriesChunkRow> {
    Ok(TimeSeriesChunkRow {
        time_series_id: r.try_get("time_series_id")?,
        first_t: r.try_get("first_t")?,
        last_t: r.try_get("last_t")?,
        n: r.try_get("n")?,
        min: r.try_get("min")?,
        max: r.try_get("max")?,
        sum: r.try_get("sum")?,
        encoding: r.try_get("encoding")?,
        points: r.try_get("points")?,
    })
}

/// `time_series_id`'s chunks that overlap `[from, to]`, by time. One that
/// does starts in the month of `from` or later.
pub async fn chunks(
    conn: &mut SqliteConnection,
    time_series_id: &str,
    from: i64,
    to: i64,
) -> Result<Vec<TimeSeriesChunkRow>> {
    let sql = Sql::dynamic(
        sql_id!("etl.time_series.list_chunks_in_range"),
        format!(
            "SELECT {CHUNK_COLUMNS} FROM time_series_chunks \
         WHERE time_series_id = ? AND first_t BETWEEN ? AND ? AND last_t >= ? ORDER BY first_t"
        ),
    );
    // Safe: the column list is a constant and every value is bound.
    let rows = sql
        .query()
        .bind(time_series_id)
        .bind(month_of(from).0)
        .bind(to)
        .bind(from)
        .fetch_all(conn)
        .await
        .context("read a time series' chunks")?;
    rows.iter().map(chunk_of).collect()
}

/// How many points `time_series_id`'s chunks hold, the first `t` and the
/// last; none where it has no chunk.
pub async fn adds_up(
    conn: &mut SqliteConnection,
    time_series_id: &str,
) -> Result<Option<(i64, i64, i64)>> {
    let (points, first, last): (Option<i64>, Option<i64>, Option<i64>) = sql!(
        "etl.time_series.add_up_chunks",
        "SELECT sum(n), min(first_t), max(last_t) FROM time_series_chunks WHERE time_series_id = ?"
    )
    .query_as()
    .bind(time_series_id)
    .fetch_one(conn)
    .await
    .context("add up a time series' chunks")?;
    Ok(points.zip(first).zip(last).map(|((n, a), b)| (n, a, b)))
}

pub async fn write_chunk(conn: &mut SqliteConnection, c: &TimeSeriesChunkRow) -> Result<()> {
    let sql = Sql::dynamic(
        sql_id!("etl.time_series.upsert_chunk"),
        format!(
            "INSERT OR REPLACE INTO time_series_chunks ({CHUNK_COLUMNS}) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        ),
    );
    // Safe: the column list is a constant and every value is bound.
    sql.query()
        .bind(&c.time_series_id)
        .bind(c.first_t)
        .bind(c.last_t)
        .bind(c.n)
        .bind(c.min)
        .bind(c.max)
        .bind(c.sum)
        .bind(c.encoding)
        .bind(&c.points)
        .execute(conn)
        .await
        .context("write a time series' chunk")?;
    Ok(())
}

pub async fn remove_chunk(
    conn: &mut SqliteConnection,
    time_series_id: &str,
    first_t: i64,
) -> Result<()> {
    sql!(
        "etl.time_series.delete_chunk",
        "DELETE FROM time_series_chunks WHERE time_series_id = ? AND first_t = ?"
    )
    .query()
    .bind(time_series_id)
    .bind(first_t)
    .execute(conn)
    .await
    .context("delete a time series' chunk")?;
    Ok(())
}

/// Every row and chunk goes, for a run that makes them all.
pub async fn clear(conn: &mut SqliteConnection) -> Result<()> {
    for sql in [
        sql!(
            "etl.time_series.delete_every_series",
            "DELETE FROM time_series"
        ),
        sql!(
            "etl.time_series.delete_every_chunk",
            "DELETE FROM time_series_chunks"
        ),
    ] {
        sql.query()
            .execute(&mut *conn)
            .await
            .context("empty the time series")?;
    }
    Ok(())
}

/// The index's record of every source store it read.
pub async fn sources(pool: &SqlitePool) -> Result<Vec<TimeSeriesSourceRow>> {
    let rows = sql!(
        "etl.time_series.list_sources",
        "SELECT source_id, store, commit_hash FROM time_series_sources ORDER BY source_id"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read time_series_sources")?;
    rows.iter()
        .map(|r| {
            Ok(TimeSeriesSourceRow {
                source_id: r.try_get("source_id")?,
                store: r.try_get("store")?,
                commit_hash: r.try_get("commit_hash")?,
            })
        })
        .collect()
}

pub async fn write_source(conn: &mut SqliteConnection, s: &TimeSeriesSourceRow) -> Result<()> {
    sql!(
        "etl.time_series.upsert_source",
        "INSERT OR REPLACE INTO time_series_sources (source_id, store, commit_hash) \
         VALUES (?, ?, ?)"
    )
    .query()
    .bind(&s.source_id)
    .bind(&s.store)
    .bind(&s.commit_hash)
    .execute(conn)
    .await
    .with_context(|| format!("record where {}'s time series are", s.source_id))?;
    Ok(())
}

/// Delete a source: its row in `time_series_sources` and its rows.
pub async fn remove_source(conn: &mut SqliteConnection, source_id: &str) -> Result<()> {
    sql!(
        "etl.time_series.delete_series_of_source",
        "DELETE FROM time_series WHERE source_id = ?"
    )
    .query()
    .bind(source_id)
    .execute(&mut *conn)
    .await
    .context("delete a source's time series")?;
    sql!(
        "etl.time_series.delete_source",
        "DELETE FROM time_series_sources WHERE source_id = ?"
    )
    .query()
    .bind(source_id)
    .execute(&mut *conn)
    .await
    .context("delete a source from the index")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::test_sql;
    /// `open` wrote `_datalib_meta` again after the shared open had
    /// recorded the ladder's top, with version 0, so every later open
    /// ran the shared rung again: a live root logged `migrated` five
    /// times in one sync of one source.
    #[tokio::test]
    async fn a_reopened_store_does_not_migrate_again() {
        let td = tempfile::tempdir().unwrap();
        let path = td.path().join(DB);
        for _ in 0..3 {
            open(&path, StoreKind::TimeSeries)
                .await
                .unwrap()
                .close()
                .await;
        }
        let pool = open(&path, StoreKind::TimeSeries).await.unwrap();
        let migrations: i64 =
            test_sql!("SELECT COUNT(*) FROM dolt_log() WHERE message LIKE 'migrate shared%'")
                .query_scalar()
                .fetch_one(&pool)
                .await
                .unwrap();
        pool.close().await;
        assert_eq!(migrations, 0);
    }
}
