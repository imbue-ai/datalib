//! Problems a person muted: "I have seen this, stop telling me". The
//! store's shape, and its reads and writes over a pool someone else
//! opened. Opening it to write is the `unified_grid_and_search_index`
//! applet's (`applets/src/unified_grid_and_search_index/mutes.rs`).
//! The design: `README.md` beside this file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl_macros::PortableTable;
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

    /// One muted problem, by its node's uuid
    /// (`datalib_id::problem_node_id`). A problem that changes into
    /// another is another node, and so unmuted.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, PortableTable)]
    #[portable_table(table = "mutes", primary_key = "node_uuid")]
    pub struct MuteRow {
        #[col(sql = "TEXT")]
        pub node_uuid: String,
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
pub const LADDER: &[Migration] = &[
    Migration {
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
    },
    Migration {
        version: 2,
        name: "a mute names its problem's node",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "problem_mutes.migrate.name_node_uuid",
                    "ALTER TABLE mutes RENAME COLUMN problem_uuid TO node_uuid"
                )
                .query()
                .execute(&mut *conn)
                .await
                .context("rename mutes.problem_uuid to node_uuid")?;
                let problems: Vec<String> = sql!(
                    "problem_mutes.migrate.list_muted_problems",
                    "SELECT node_uuid FROM mutes"
                )
                .query_scalar()
                .fetch_all(&mut *conn)
                .await
                .context("list the muted problems")?;
                for problem in problems {
                    sql!(
                        "problem_mutes.migrate.name_the_node",
                        "UPDATE mutes SET node_uuid = ? WHERE node_uuid = ?"
                    )
                    .query()
                    .bind(datalib_id::problem_node_id(&problem))
                    .bind(&problem)
                    .execute(&mut *conn)
                    .await
                    .with_context(|| format!("name the node of the muted problem {problem}"))?;
                }
                Ok(())
            })
        },
    },
];

/// The shape the writer's open gives the store,
/// `doltlite_raw::curated_shape(DDL, LADDER)`, which a test in the
/// applet holds this to; built here because this crate links no `etl`.
/// A curated store holds none of the shared tables, so it is at 0 on the
/// shared ladder.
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

/// Every mute, by its problem's node.
pub async fn read_all(pool: &SqlitePool) -> Result<HashMap<String, MuteRow>> {
    let rows = sql!(
        "problem_mutes.list_mutes",
        "SELECT node_uuid, decided_how, agent, muted_at_utc, tz_offset FROM mutes"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read the mutes")?;
    let mut out = HashMap::new();
    for r in rows {
        let how: String = r.try_get("decided_how")?;
        let row = MuteRow {
            node_uuid: r.try_get("node_uuid")?,
            decided_how: DecidedHow::parse(&how)
                .with_context(|| format!("mutes.decided_how: unknown spelling {how:?}"))?,
            agent: r.try_get("agent")?,
            muted_at_utc: r.try_get("muted_at_utc")?,
            tz_offset: r.try_get("tz_offset")?,
        };
        out.insert(row.node_uuid.clone(), row);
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
        "INSERT INTO mutes (node_uuid, decided_how, agent, muted_at_utc, tz_offset) \
         SELECT value, ?, ?, ?, ? FROM json_each(?) WHERE true \
         ON CONFLICT (node_uuid) DO NOTHING"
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
        "DELETE FROM mutes WHERE node_uuid IN (SELECT value FROM json_each(?))"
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
    let meta = datalib_store_meta::read(pool).await?;
    datalib_store_meta::require(path, None, meta.as_ref(), &shape())?;
    read_all(pool).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql_id, Sql};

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

    /// A root with no store has no mutes, and reading them makes none.
    #[tokio::test]
    async fn a_root_with_no_store_has_no_mutes_and_gets_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_published(dir.path()).await.unwrap().is_empty());
        assert!(!store_path(dir.path()).exists());
    }
}
