//! `_datalib_meta`: one table in every store, saying which build wrote
//! it and what shape it is in.
//!
//! Three facts, in order of use: the build (`datalib_version`,
//! `git_hash`) is what a downgrade guard reads and a bug report needs;
//! the shape (`schema_hash`, blake3 over the DDL the owner opened with,
//! and `index_hash` over the indexes it keeps apart from it) is what
//! detects a change and cannot be forgotten, because it is derived, and
//! what every reader checks before it reads a row ([`shape::require`]);
//! the ladder positions order migrations: `schema_version` on
//! the owner's ladder, `0` until a store has one, and
//! `shared_schema_version` on the framework's ladder for the tables every
//! store shares (`problems`). The owner writes on every open,
//! upserting only the rows whose value moved, so `written_at_utc` is when
//! this build first wrote the store rather than when it last opened it.
//! README.md beside this crate has the check.

use anyhow::{Context, Result};
use datalib_sql::{sql, sql_id, Sql};
use sqlx::{Row, SqlitePool};
use strum::{EnumString, IntoStaticStr, VariantArray};

pub mod guard;
pub mod ladder;
pub mod retype;
pub mod shape;
pub use guard::{inspect_root, refuse_if_newer, NewerBuild};
pub use ladder::{Ladder, Migration};
pub use shape::{other_shape, require, require_recorded, step_of, OtherShape, Shape};

pub const TABLE: &str = "_datalib_meta";

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS _datalib_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    written_at_utc TEXT NOT NULL,
    tz_offset TEXT NULL
)";

/// What an older build stored in `git_hash` or `doltlite_version` when it
/// could not name one. Read back as `None`; this build writes no row.
const UNKNOWN: &str = "unknown";

/// Which of Datalib's stores a file is. Stored as the snake_case word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum StoreKind {
    /// A source's entities and sync bookkeeping (`<group>/ingest/entities`).
    Raw,
    /// A source's render store (`<group>/render_markdown`).
    Render,
    /// A source's time series (`<group>/render_time_series`).
    TimeSeries,
    /// A calendar source's occurrences in a window of time
    /// (`<group>/render_occurrences`).
    Occurrences,
    /// Every source's time series rows, pointing at their stores
    /// (`unified_time_series_index/time_series_index`).
    TimeSeriesIndex,
    /// The grid index (`unified_grid_and_search_index/unified_grid_and_search_index`).
    GridIndex,
    /// Each chunk's vector under the model that made it and the hash of
    /// its prompt, and where each embedded document's chunks fall
    /// (`unified_grid_and_search_index/search_index`). Plain SQLite.
    InferenceCache,
    /// `system/disk_stats.sqlite`: bytes under each tree of the root, and
    /// the free space on its disk, over time. Plain SQLite.
    DiskStats,
    /// `system/remote_media.doltlite_db`: what remote media a person
    /// let a document load, and the URLs the retired proxy kept.
    RemoteMedia,
    /// `system/open_street_map_cache.sqlite`: the OpenStreetMap tiles the
    /// places map drew. Plain SQLite.
    OpenStreetMapCache,
    /// `system/runs/runs.sqlite`: every run's step states, log and metrics.
    Runs,
    /// `system/supervisor.sqlite`: requests, steps turned off, and the loop's facts.
    Supervisor,
    /// `datalib_curated/datalib_contacts/contacts.doltlite_db`: contacts a person
    /// made and the handles they linked to them.
    Contacts,
    /// `datalib_curated/datalib_problem_mutes/mutes.doltlite_db`: the
    /// problem rows a person muted.
    ProblemMutes,
    /// `datalib_curated/datalib_home/home.doltlite_db`: the folders a
    /// person made in the Library tree and the links in them.
    Home,
    /// `datalib_curated/datalib_annotations/annotations.doltlite_db`: what a
    /// person or an agent said about things: labels, filings, stars,
    /// picks and comments.
    Annotations,
    /// `<step>/problems.sqlite`: the problems of a step that keeps no
    /// store of its own. Plain SQLite.
    StepProblems,
    /// `<step>/blobs.sqlite`: a step's attachment bytes, filed under their
    /// blake3, and the keys that name them. Plain SQLite.
    Blobs,
}

impl StoreKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
    /// Whether a store of this kind holds a `problems` table, in the shape
    /// its `shared_schema_version` names.
    pub fn holds_problems(self) -> bool {
        matches!(
            self,
            StoreKind::Raw
                | StoreKind::Render
                | StoreKind::TimeSeries
                | StoreKind::Occurrences
                | StoreKind::GridIndex
                | StoreKind::StepProblems
        )
    }
    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
enum Key {
    DatalibVersion,
    GitHash,
    DoltliteVersion,
    SchemaHash,
    IndexHash,
    SchemaVersion,
    SharedSchemaVersion,
    StoreKind,
}

impl Key {
    fn as_str(self) -> &'static str {
        self.into()
    }
}

/// What a store's `_datalib_meta` says, read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub datalib_version: String,
    /// `None` when the build that wrote it could not name its commit.
    pub git_hash: Option<String>,
    /// `None` when the writer was not linked against doltlite (a stock
    /// SQLite test build, or the plain-SQLite run store).
    pub doltlite_version: Option<String>,
    pub schema_hash: String,
    /// `None` for a store that keeps every index in `schema_hash`.
    pub index_hash: Option<String>,
    pub schema_version: u32,
    pub shared_schema_version: u32,
    /// `None` for a kind this build does not know.
    pub store_kind: Option<StoreKind>,
    /// The latest of the rows' stamps: when this build first wrote the
    /// store, or when its shape last moved.
    pub written_at_utc: String,
    /// part → the hash of its tables, for a store whose owner keeps its
    /// tables in parts that each move alone ([`write_parts`]); empty for
    /// every other store.
    pub parts: std::collections::BTreeMap<String, String>,
}

/// What a part's hash is kept under: `schema_hash.<part>`.
const PART_PREFIX: &str = "schema_hash.";

/// blake3 over the DDL statements in order, hex. Two builds that would
/// open a store with the same statements agree on it; any change to
/// any statement moves it.
pub fn schema_hash<'a>(ddl: impl IntoIterator<Item = &'a str>) -> String {
    let mut hasher = blake3::Hasher::new();
    for stmt in ddl {
        hasher.update(stmt.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

/// Where a store stands on its two ladders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Versions {
    pub schema: u32,
    pub shared: u32,
}

/// Create the table if it is missing and bring every row up to what this
/// build would write: `shape` is the store as its owner just made it.
/// Returns whether any row changed, so an owner that commits can commit
/// exactly when there is something to commit. One transaction, taken for
/// writing first: written a row at a time, a store could be read with its
/// build but no `schema_version`, which reads as 0, and a process opening
/// it while another made it ran every rung of its ladder again.
pub async fn write(pool: &SqlitePool, kind: StoreKind, shape: &Shape) -> Result<bool> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("lock the store to write _datalib_meta")?;
    let changed = write_in(&mut tx, kind, shape).await?;
    tx.commit().await.context("commit _datalib_meta")?;
    Ok(changed)
}

/// [`write`] on one connection, inside the transaction the caller holds:
/// an owner that makes its tables in a transaction writes their shape in
/// it too, so no other process finds the tables without it.
pub async fn write_in(
    conn: &mut sqlx::SqliteConnection,
    kind: StoreKind,
    shape: &Shape,
) -> Result<bool> {
    // `DDL` stays plain text: a store's recorded shape is a hash over it.
    Sql::dynamic(sql_id!("store_meta.create_meta_table"), DDL)
        .query()
        .execute(&mut *conn)
        .await
        .context("create _datalib_meta")?;
    let doltlite_version = doltlite_version(&mut *conn).await;
    // A value the build cannot name has no row: an older build wrote
    // `unknown` there, which reads back as `None` too.
    let wanted: Vec<(Key, Option<String>)> = vec![
        (
            Key::DatalibVersion,
            Some(datalib_runtime::build_id::DATALIB_VERSION.to_string()),
        ),
        (Key::GitHash, datalib_runtime::build_id::git_hash()),
        (Key::DoltliteVersion, doltlite_version),
        (Key::SchemaHash, Some(shape.tables.clone())),
        (Key::SchemaVersion, Some(shape.versions.schema.to_string())),
        (
            Key::SharedSchemaVersion,
            Some(shape.versions.shared.to_string()),
        ),
        (Key::StoreKind, Some(kind.as_str().to_string())),
        (Key::IndexHash, shape.indexes.clone()),
    ];
    let current = rows(&mut *conn).await?;
    let (now, tz_offset) = datalib_time::IsoOffsetTimestamp::now_local().to_utc_and_offset();
    let mut changed = false;
    for (key, value) in &wanted {
        let held = current.get(key.as_str()).map(|(v, _)| v);
        if held == value.as_ref() {
            continue;
        }
        match value {
            Some(value) => {
                sql!(
                    "store_meta.upsert_meta_key",
                    "INSERT INTO _datalib_meta (key, value, written_at_utc, tz_offset) \
                     VALUES (?, ?, ?, ?) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
                     written_at_utc = excluded.written_at_utc, tz_offset = excluded.tz_offset"
                )
                .query()
                .bind(key.as_str())
                .bind(value)
                .bind(&now)
                .bind(&tz_offset)
                .execute(&mut *conn)
                .await
                .with_context(|| format!("write _datalib_meta.{}", key.as_str()))?;
            }
            None => {
                sql!(
                    "store_meta.delete_meta_key",
                    "DELETE FROM _datalib_meta WHERE key = ?"
                )
                .query()
                .bind(key.as_str())
                .execute(&mut *conn)
                .await
                .with_context(|| format!("clear _datalib_meta.{}", key.as_str()))?;
            }
        }
        changed = true;
    }
    Ok(changed)
}

/// What the store says about itself, or `None` for a store with no
/// `_datalib_meta` — one written before the table existed. Reads the
/// working set, which for a store an owner has opened is HEAD.
pub async fn read(pool: &SqlitePool) -> Result<Option<Meta>> {
    let mut conn = pool
        .acquire()
        .await
        .context("acquire to read _datalib_meta")?;
    read_in(&mut conn).await
}

/// [`read`] on one connection, inside whatever transaction it holds: a
/// reader that pins a snapshot checks the shape of that snapshot.
pub async fn read_in(conn: &mut sqlx::SqliteConnection) -> Result<Option<Meta>> {
    if !table_exists(&mut *conn).await? {
        return Ok(None);
    }
    let rows = rows(conn).await?;
    let get = |k: Key| rows.get(k.as_str()).map(|(v, _)| v.clone());
    let Some(datalib_version) = get(Key::DatalibVersion) else {
        return Ok(None);
    };
    let known = |v: Option<String>| v.filter(|s| s != UNKNOWN);
    let written_at_utc = rows
        .values()
        .map(|(_, at)| at.clone())
        .max()
        .unwrap_or_default();
    Ok(Some(Meta {
        datalib_version,
        git_hash: known(get(Key::GitHash)),
        doltlite_version: known(get(Key::DoltliteVersion)),
        schema_hash: get(Key::SchemaHash).unwrap_or_default(),
        index_hash: get(Key::IndexHash),
        schema_version: get(Key::SchemaVersion)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        shared_schema_version: get(Key::SharedSchemaVersion)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        store_kind: get(Key::StoreKind).and_then(|s| StoreKind::parse(&s)),
        written_at_utc,
        parts: rows
            .iter()
            .filter_map(|(k, (v, _))| Some((k.strip_prefix(PART_PREFIX)?.to_string(), v.clone())))
            .collect(),
    }))
}

/// Records the hash of each part of a store's tables, `(part, hash)`,
/// and deletes the row of any part not listed: what lets the owner of a
/// store whose tables fall into parts empty only the parts that moved.
/// Called after [`write`], which makes the table. Returns whether any row
/// changed.
pub async fn write_parts(pool: &SqlitePool, parts: &[(&str, String)]) -> Result<bool> {
    let current = rows(pool).await?;
    let (now, tz_offset) = datalib_time::IsoOffsetTimestamp::now_local().to_utc_and_offset();
    let mut changed = false;
    for (part, hash) in parts {
        let key = format!("{PART_PREFIX}{part}");
        if current.get(&key).map(|(v, _)| v) == Some(hash) {
            continue;
        }
        sql!(
            "store_meta.upsert_part_hash",
            "INSERT INTO _datalib_meta (key, value, written_at_utc, tz_offset) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
             written_at_utc = excluded.written_at_utc, tz_offset = excluded.tz_offset"
        )
        .query()
        .bind(&key)
        .bind(hash)
        .bind(&now)
        .bind(&tz_offset)
        .execute(pool)
        .await
        .with_context(|| format!("write _datalib_meta.{key}"))?;
        changed = true;
    }
    for key in current.keys().filter(|k| {
        k.strip_prefix(PART_PREFIX)
            .is_some_and(|part| !parts.iter().any(|(p, _)| *p == part))
    }) {
        sql!(
            "store_meta.delete_part_hash",
            "DELETE FROM _datalib_meta WHERE key = ?"
        )
        .query()
        .bind(key)
        .execute(pool)
        .await
        .with_context(|| format!("clear _datalib_meta.{key}"))?;
        changed = true;
    }
    Ok(changed)
}

async fn table_exists(conn: &mut sqlx::SqliteConnection) -> Result<bool> {
    let n: i64 = sql!(
        "store_meta.has_meta_table",
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?"
    )
    .query_scalar()
    .bind(TABLE)
    .fetch_one(conn)
    .await
    .context("probe _datalib_meta")?;
    Ok(n > 0)
}

/// key → (value, written_at_utc).
async fn rows<'c, E>(conn: E) -> Result<std::collections::BTreeMap<String, (String, String)>>
where
    E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
{
    let rows = sql!(
        "store_meta.list_meta_rows",
        "SELECT key, value, written_at_utc FROM _datalib_meta"
    )
    .query()
    .fetch_all(conn)
    .await
    .context("read _datalib_meta")?;
    rows.into_iter()
        .map(|r| {
            Ok((
                r.try_get::<String, _>("key")?,
                (
                    r.try_get::<String, _>("value")?,
                    r.try_get::<String, _>("written_at_utc")?,
                ),
            ))
        })
        .collect()
}

/// `dolt_version()` is a scalar function only doltlite has; stock SQLite
/// errors on it, and that is the answer. The error ends that statement
/// alone, not the transaction it is in.
async fn doltlite_version(conn: &mut sqlx::SqliteConnection) -> Option<String> {
    sql!("store_meta.read_doltlite_version", "SELECT dolt_version()")
        .query_scalar::<String>()
        .fetch_one(conn)
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    use datalib_sql::{test_sql, test_sql_id};
    async fn pool(path: &std::path::Path) -> SqlitePool {
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .unwrap()
            .create_if_missing(true);
        SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap()
    }

    /// strum and the stored spelling agree, both ways, for every kind.
    #[test]
    fn store_kind_round_trips_through_its_spelling() {
        for kind in StoreKind::VARIANTS {
            assert_eq!(StoreKind::parse(kind.as_str()), Some(*kind));
        }
        assert_eq!(StoreKind::GridIndex.as_str(), "grid_index");
        assert_eq!(StoreKind::parse("wormhole"), None);
    }

    /// The hash is a function of the statements and their order, and of
    /// nothing else.
    #[test]
    fn schema_hash_moves_with_any_statement() {
        let a = schema_hash(["CREATE TABLE t (x INT)", "CREATE INDEX i ON t (x)"]);
        let same = schema_hash(["CREATE TABLE t (x INT)", "CREATE INDEX i ON t (x)"]);
        let reordered = schema_hash(["CREATE INDEX i ON t (x)", "CREATE TABLE t (x INT)"]);
        let widened = schema_hash(["CREATE TABLE t (x INT, y INT)", "CREATE INDEX i ON t (x)"]);
        assert_eq!(a, same);
        assert_ne!(a, reordered);
        assert_ne!(a, widened);
        assert_eq!(a.len(), 64);
    }

    /// A store with no table reads as `None`, not as an error: every
    /// store written before this crate existed is that store.
    #[tokio::test]
    async fn a_store_without_the_table_reads_as_none() {
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        assert_eq!(read(&p).await.unwrap(), None);
    }

    /// The first write creates the rows; a second write by the same
    /// build with the same shape changes nothing and says so; a shape
    /// change rewrites only its row, and the stamps show which.
    #[tokio::test]
    async fn write_is_idempotent_and_a_shape_change_moves_only_its_row() {
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        let hash1 = schema_hash(["CREATE TABLE t (x INT)"]);

        assert!(write(&p, StoreKind::Raw, &Shape::of_tables(hash1.clone()))
            .await
            .unwrap());
        let first = read(&p).await.unwrap().expect("rows");
        assert_eq!(
            first.datalib_version,
            datalib_runtime::build_id::DATALIB_VERSION
        );
        assert_eq!(first.schema_hash, hash1);
        assert_eq!(first.schema_version, 0);
        assert_eq!(first.store_kind, Some(StoreKind::Raw));
        // A test binary is not linked with a doltlite that answers
        // `dolt_version()` through this plain pool on every host; both
        // answers are legal, and the row exists either way.
        let stored: String =
            test_sql!("SELECT value FROM _datalib_meta WHERE key = 'doltlite_version'")
                .query_scalar()
                .fetch_one(&p)
                .await
                .unwrap();
        assert!(!stored.is_empty());

        assert!(!write(&p, StoreKind::Raw, &Shape::of_tables(hash1.clone()))
            .await
            .unwrap());
        assert_eq!(read(&p).await.unwrap().unwrap(), first);

        // Stamps are microsecond UTC, so make the second write land later.
        let stamps_before: Vec<(String, String)> =
            test_sql!("SELECT key, written_at_utc FROM _datalib_meta ORDER BY key")
                .query_as()
                .fetch_all(&p)
                .await
                .unwrap();
        let hash2 = schema_hash(["CREATE TABLE t (x INT, y INT)"]);
        assert!(write(
            &p,
            StoreKind::Raw,
            &Shape {
                tables: hash2.clone(),
                indexes: None,
                versions: Versions {
                    schema: 1,
                    shared: 0
                },
            }
        )
        .await
        .unwrap());
        let after = read(&p).await.unwrap().unwrap();
        assert_eq!(after.schema_hash, hash2);
        assert_eq!(after.schema_version, 1);
        let stamps_after: Vec<(String, String)> =
            test_sql!("SELECT key, written_at_utc FROM _datalib_meta ORDER BY key")
                .query_as()
                .fetch_all(&p)
                .await
                .unwrap();
        for ((k, before), (_, now)) in stamps_before.iter().zip(&stamps_after) {
            if k == "schema_hash" || k == "schema_version" {
                assert!(now >= before, "{k}: rewritten row carries a fresh stamp");
            } else {
                assert_eq!(before, now, "{k}: an unchanged row keeps its stamp");
            }
        }
    }

    /// Every row of one write lands, or none does. Written a row at a
    /// time, a store could be read with its build but no `schema_version`,
    /// which reads as 0: a process opening the supervisor store while
    /// another made it ran every rung again, and failed with "duplicate
    /// column name". A trigger stands in for that reader without a race.
    #[tokio::test]
    async fn the_rows_land_together_or_not_at_all() {
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        Sql::dynamic(test_sql_id!(), DDL)
            .query()
            .execute(&p)
            .await
            .unwrap();
        test_sql!(
            "CREATE TRIGGER refuse_version BEFORE INSERT ON _datalib_meta \
             WHEN NEW.key = 'schema_version' \
             BEGIN SELECT RAISE(ABORT, 'this test refuses the version'); END"
        )
        .query()
        .execute(&p)
        .await
        .unwrap();
        let err = write(&p, StoreKind::Raw, &Shape::of_tables("t".into()))
            .await
            .expect_err("the version row was refused");
        assert!(
            format!("{err:#}").contains("refuses the version"),
            "{err:#}"
        );
        assert_eq!(read(&p).await.unwrap(), None, "no row of the write stands");
    }

    /// A store that keeps indexes apart records their hash and reads it
    /// back in its shape, and loses the row when its owner keeps none
    /// apart.
    #[tokio::test]
    async fn the_index_hash_is_part_of_the_shape_read_back() {
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        let with = Shape {
            tables: "t".into(),
            indexes: Some("i".into()),
            versions: Versions::default(),
        };
        write(&p, StoreKind::Render, &with).await.unwrap();
        assert_eq!(read(&p).await.unwrap().unwrap().shape(), with);
        let without = Shape {
            indexes: None,
            ..with
        };
        assert!(write(&p, StoreKind::Render, &without).await.unwrap());
        assert_eq!(read(&p).await.unwrap().unwrap().index_hash, None);
    }

    /// Each part's hash reads back under its own name, apart from the
    /// store's own shape; a part no longer listed has its row deleted, and
    /// a write that moves nothing says so.
    #[tokio::test]
    async fn a_parts_hash_reads_back_and_a_part_dropped_has_its_row_deleted() {
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        write(&p, StoreKind::GridIndex, &Shape::of_tables("whole".into()))
            .await
            .unwrap();
        assert!(read(&p).await.unwrap().unwrap().parts.is_empty());
        let both = [("grid", "g1".to_string()), ("keywords", "k1".to_string())];
        assert!(write_parts(&p, &both).await.unwrap());
        assert!(!write_parts(&p, &both).await.unwrap());
        let meta = read(&p).await.unwrap().unwrap();
        assert_eq!(meta.schema_hash, "whole");
        assert_eq!(
            meta.parts.into_iter().collect::<Vec<_>>(),
            [
                ("grid".into(), "g1".into()),
                ("keywords".into(), "k1".into())
            ]
        );
        assert!(write_parts(&p, &[("grid", "g2".to_string())])
            .await
            .unwrap());
        let meta = read(&p).await.unwrap().unwrap();
        assert_eq!(
            meta.parts.into_iter().collect::<Vec<_>>(),
            [("grid".into(), "g2".into())]
        );
    }

    /// A build that cannot name its commit writes no `git_hash` row, and
    /// clears the `unknown` an older build wrote there.
    #[tokio::test]
    async fn a_commit_the_build_cannot_name_has_no_row() {
        assert_eq!(
            datalib_runtime::build_id::git_hash(),
            None,
            "a test binary names no commit"
        );
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        let git_hash_rows = || async {
            test_sql!("SELECT COUNT(*) FROM _datalib_meta WHERE key = 'git_hash'")
                .query_scalar::<i64>()
                .fetch_one(&p)
                .await
                .unwrap()
        };
        write(&p, StoreKind::DiskStats, &Shape::of_tables("h".into()))
            .await
            .unwrap();
        assert_eq!(git_hash_rows().await, 0);
        test_sql!(
            "INSERT INTO _datalib_meta (key, value, written_at_utc) \
             VALUES ('git_hash', 'unknown', '2026-01-01T00:00:00Z')"
        )
        .query()
        .execute(&p)
        .await
        .unwrap();
        let changed = write(&p, StoreKind::DiskStats, &Shape::of_tables("h".into()))
            .await
            .unwrap();
        assert!(changed);
        assert_eq!(git_hash_rows().await, 0);
    }

    /// A kind or a hash written by a newer build reads as `None` /
    /// verbatim rather than as a guess.
    #[tokio::test]
    async fn a_newer_builds_spelling_is_none_not_a_guess() {
        let td = tempfile::tempdir().unwrap();
        let p = pool(&td.path().join("s.db")).await;
        write(&p, StoreKind::DiskStats, &Shape::of_tables("h".into()))
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'holodeck' WHERE key = 'store_kind'")
            .query()
            .execute(&p)
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'unknown' WHERE key = 'git_hash'")
            .query()
            .execute(&p)
            .await
            .unwrap();
        let m = read(&p).await.unwrap().unwrap();
        assert_eq!(m.store_kind, None);
        assert_eq!(m.git_hash, None);
    }
}
