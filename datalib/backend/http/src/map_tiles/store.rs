//! `system/open_street_map_cache.sqlite`: each tile the places map drew, its bytes and
//! what upstream said about them, in plain SQLite that only this server
//! writes. Its tiles are what a map draws with no network, so a change to
//! its tables is a rung on `LADDER` that carries them forward; a store in
//! a shape no rung leads from is refused, never emptied.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_remote_fetch::Validators;
use datalib_sql::{sql, sql_id, Sql};
use datalib_store_meta::ladder::{AheadOfLadder, Migration};
use datalib_store_meta::{Shape, StoreKind, Versions};
use datalib_time::IsoOffsetTimestamp;
use jiff::Timestamp;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::Row;

use super::freshness::evictions;
use super::Tile;

const TABLE: &str = "CREATE TABLE IF NOT EXISTS map_tiles (\
     z INTEGER NOT NULL, \
     x INTEGER NOT NULL, \
     y INTEGER NOT NULL, \
     size_bytes INTEGER NOT NULL, \
     etag TEXT, \
     last_modified TEXT, \
     cache_control TEXT, \
     stale_at_utc TEXT NOT NULL, \
     used_at_utc TEXT NOT NULL, \
     tz_offset TEXT NOT NULL, \
     png BLOB NOT NULL, \
     PRIMARY KEY (z, x, y))";
/// What eviction walks, and what the size is summed over without reading
/// a single tile's bytes.
const BY_USE: &str =
    "CREATE INDEX IF NOT EXISTS map_tiles_by_use ON map_tiles (used_at_utc, size_bytes)";
/// Statements a request waits on behind another writer; there is none
/// but this server, so this is long only for a slow disk.
const BUSY: Duration = Duration::from_secs(10);
/// Tiles moved from an older build's files per transaction.
const IMPORT_BATCH: usize = 200;

/// How a store an older build wrote reaches `TABLE` and `BY_USE`. Each
/// rung runs over the store one below it and keeps every tile.
const LADDER: &[Migration] = &[];

fn shape() -> Shape {
    Shape {
        tables: datalib_store_meta::schema_hash([TABLE]),
        indexes: Some(datalib_store_meta::schema_hash([BY_USE])),
        versions: Versions {
            schema: datalib_store_meta::ladder::top(LADDER),
            shared: 0,
        },
    }
}

/// A tile as the store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub png: Vec<u8>,
    pub used_at: Timestamp,
    pub said: Said,
}

/// What upstream said about a kept tile: how to ask whether it changed,
/// its `Cache-Control`, and when it stops being current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub validators: Validators,
    pub cache_control: Option<String>,
    pub stale_at: Timestamp,
}

/// What the store holds, as the settings show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Held {
    pub tiles: u64,
    pub bytes: u64,
}

pub struct TileStore {
    pool: SqlitePool,
}

fn stamp(at: Timestamp) -> String {
    IsoOffsetTimestamp::utc(at).to_utc_and_offset().0
}

fn instant(stored: &str) -> Result<Timestamp> {
    datalib_time::parse_strict(stored)
        .map(|t| t.timestamp())
        .with_context(|| format!("a map tile's stamp {stored:?}"))
}

impl TileStore {
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(datalib_runtime::plain_sqlite::uri(path))
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            // Eviction hands its pages back to the disk (`shrink_to`).
            .auto_vacuum(sqlx::sqlite::SqliteAutoVacuum::Incremental)
            .pragma(
                "journal_size_limit",
                datalib_runtime::plain_sqlite::WAL_SIZE_LIMIT_BYTES,
            )
            .busy_timeout(BUSY);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(BUSY)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", path.display()))?;
        if let Err(e) = keep_in_shape(&pool, path).await {
            pool.close().await;
            return Err(e);
        }
        Ok(TileStore { pool })
    }

    pub async fn read(&self, tile: Tile) -> Result<Option<Kept>> {
        let row = sql!(
            "map_tiles.read_tile",
            "SELECT png, stale_at_utc, used_at_utc, etag, last_modified, cache_control \
             FROM map_tiles INDEXED BY sqlite_autoindex_map_tiles_1 \
             WHERE z = ? AND x = ? AND y = ?"
        )
        .query()
        .bind(tile.z)
        .bind(tile.x)
        .bind(tile.y)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(Kept {
            png: row.try_get("png")?,
            used_at: instant(row.try_get("used_at_utc")?)?,
            said: Said {
                validators: Validators {
                    etag: row.try_get("etag")?,
                    last_modified: row.try_get("last_modified")?,
                },
                cache_control: row.try_get("cache_control")?,
                stale_at: instant(row.try_get("stale_at_utc")?)?,
            },
        }))
    }

    pub async fn touch(&self, tile: Tile, now: &IsoOffsetTimestamp) -> Result<()> {
        let (used_at, tz_offset) = now.to_utc_and_offset();
        sql!(
            "map_tiles.touch_tile",
            "UPDATE map_tiles INDEXED BY sqlite_autoindex_map_tiles_1 \
             SET used_at_utc = ?, tz_offset = ? WHERE z = ? AND x = ? AND y = ?"
        )
        .query()
        .bind(used_at)
        .bind(tz_offset)
        .bind(tile.z)
        .bind(tile.x)
        .bind(tile.y)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Keep `png` for `tile` as upstream `said`, then shed the least
    /// recently used tiles past `limit_bytes`, if there is a limit.
    pub async fn write(
        &self,
        tile: Tile,
        png: &[u8],
        said: &Said,
        now: &IsoOffsetTimestamp,
        limit_bytes: Option<u64>,
    ) -> Result<()> {
        let (used_at, tz_offset) = now.to_utc_and_offset();
        sql!(
            "map_tiles.write_tile",
            "INSERT INTO map_tiles \
               (z, x, y, size_bytes, etag, last_modified, cache_control, stale_at_utc, \
                used_at_utc, tz_offset, png) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (z, x, y) DO UPDATE SET \
               size_bytes = excluded.size_bytes, etag = excluded.etag, \
               last_modified = excluded.last_modified, cache_control = excluded.cache_control, \
               stale_at_utc = excluded.stale_at_utc, \
               used_at_utc = excluded.used_at_utc, tz_offset = excluded.tz_offset, \
               png = excluded.png"
        )
        .query()
        .bind(tile.z)
        .bind(tile.x)
        .bind(tile.y)
        .bind(png.len() as i64)
        .bind(&said.validators.etag)
        .bind(&said.validators.last_modified)
        .bind(&said.cache_control)
        .bind(stamp(said.stale_at))
        .bind(used_at)
        .bind(tz_offset)
        .bind(png)
        .execute(&self.pool)
        .await?;
        if let Some(limit) = limit_bytes {
            self.shrink_to(limit).await?;
        }
        Ok(())
    }

    /// Upstream answered 304: the kept copy stands, as it now `said`.
    pub async fn confirm(&self, tile: Tile, said: &Said, now: &IsoOffsetTimestamp) -> Result<()> {
        let (used_at, tz_offset) = now.to_utc_and_offset();
        sql!(
            "map_tiles.confirm_tile",
            "UPDATE map_tiles INDEXED BY sqlite_autoindex_map_tiles_1 \
             SET etag = ?, last_modified = ?, cache_control = ?, stale_at_utc = ?, \
                 used_at_utc = ?, tz_offset = ? \
             WHERE z = ? AND x = ? AND y = ?"
        )
        .query()
        .bind(&said.validators.etag)
        .bind(&said.validators.last_modified)
        .bind(&said.cache_control)
        .bind(stamp(said.stale_at))
        .bind(used_at)
        .bind(tz_offset)
        .bind(tile.z)
        .bind(tile.x)
        .bind(tile.y)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Upstream said not to keep this tile (`no-store`).
    pub async fn forget(&self, tile: Tile) -> Result<()> {
        sql!(
            "map_tiles.forget_tile",
            "DELETE FROM map_tiles INDEXED BY sqlite_autoindex_map_tiles_1 \
             WHERE z = ? AND x = ? AND y = ?"
        )
        .query()
        .bind(tile.z)
        .bind(tile.x)
        .bind(tile.y)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn held(&self) -> Result<Held> {
        let row = sql!(
            "map_tiles.count_held",
            "SELECT COUNT(*) AS tiles, COALESCE(SUM(size_bytes), 0) AS bytes \
             FROM map_tiles INDEXED BY map_tiles_by_use"
        )
        .query()
        .fetch_one(&self.pool)
        .await?;
        Ok(Held {
            tiles: row.try_get::<i64, _>("tiles")? as u64,
            bytes: row.try_get::<i64, _>("bytes")? as u64,
        })
    }

    /// Delete the least recently used tiles until what is held fits
    /// `limit_bytes` (`freshness::evictions`), and hand their pages back
    /// to the disk. The number of tiles deleted.
    pub async fn shrink_to(&self, limit_bytes: u64) -> Result<usize> {
        let held = self.held().await?;
        if held.bytes <= limit_bytes {
            return Ok(0);
        }
        let oldest_first: Vec<(i64, u64)> = sql!(
            "map_tiles.list_by_use",
            "SELECT rowid, size_bytes FROM map_tiles INDEXED BY map_tiles_by_use \
             ORDER BY used_at_utc"
        )
        .query()
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| Ok((r.try_get::<i64, _>(0)?, r.try_get::<i64, _>(1)? as u64)))
        .collect::<Result<_, sqlx::Error>>()?;
        let gone = evictions(&oldest_first, held.bytes, limit_bytes);
        sql!(
            "map_tiles.evict_tiles",
            "DELETE FROM map_tiles WHERE rowid IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(&gone).expect("integers serialize"))
        .execute(&self.pool)
        .await?;
        self.free_pages().await?;
        Ok(gone.len())
    }

    pub async fn empty(&self) -> Result<()> {
        sql!("map_tiles.empty", "DELETE FROM map_tiles")
            .query()
            .execute(&self.pool)
            .await?;
        self.free_pages().await
    }

    async fn free_pages(&self) -> Result<()> {
        sql!("map_tiles.free_pages", "PRAGMA incremental_vacuum")
            .query()
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Move the tiles an older build kept as `<z>/<x>/<y>.png` under `dir`
    /// into the store, as current as that build held them (a week from
    /// when each was written), then delete `dir`. A tile the store already
    /// holds keeps its row. The number of tiles moved.
    pub async fn bring_forward(&self, dir: &Path, limit_bytes: Option<u64>) -> Result<usize> {
        let found = {
            let dir = dir.to_path_buf();
            tokio::task::spawn_blocking(move || files_of(&dir)).await?
        };
        let mut moved = 0;
        for batch in found.chunks(IMPORT_BATCH) {
            let mut tx = self.pool.begin().await?;
            for (tile, path, written) in batch {
                let png = match tokio::fs::read(path).await {
                    Ok(png) => png,
                    Err(e) => {
                        tracing::warn!(path = %path.display(), error = %e, "read an older build's map tile");
                        continue;
                    }
                };
                let written = Timestamp::try_from(*written).unwrap_or(Timestamp::UNIX_EPOCH);
                let (used_at, tz_offset) = IsoOffsetTimestamp::utc(written).to_utc_and_offset();
                let stale_at = written
                    .checked_add(super::freshness::UNSAID_LIFETIME)
                    .unwrap_or(written);
                let done = sql!(
                    "map_tiles.bring_tile_forward",
                    "INSERT OR IGNORE INTO map_tiles \
                       (z, x, y, size_bytes, stale_at_utc, used_at_utc, tz_offset, png) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
                )
                .query()
                .bind(tile.z)
                .bind(tile.x)
                .bind(tile.y)
                .bind(png.len() as i64)
                .bind(stamp(stale_at))
                .bind(used_at)
                .bind(tz_offset)
                .bind(&png)
                .execute(&mut *tx)
                .await?;
                moved += done.rows_affected() as usize;
            }
            tx.commit().await?;
        }
        if let Some(limit) = limit_bytes {
            self.shrink_to(limit).await?;
        }
        tokio::fs::remove_dir_all(dir)
            .await
            .with_context(|| format!("delete {}", dir.display()))?;
        Ok(moved)
    }
}

/// Every `<z>/<x>/<y>.png` under `dir` that names a tile, and when it was
/// written; nothing when `dir` is absent.
fn files_of(dir: &Path) -> Vec<(Tile, std::path::PathBuf, std::time::SystemTime)> {
    let number = |p: &Path| p.file_name()?.to_str()?.parse::<u32>().ok();
    let mut out = Vec::new();
    let children = |d: &Path| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(d)
            .map(|it| it.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    for zd in children(dir) {
        let Some(z) = number(&zd) else { continue };
        for xd in children(&zd) {
            let Some(x) = number(&xd) else { continue };
            for file in children(&xd) {
                let y = file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".png"))
                    .and_then(|n| n.parse::<u32>().ok());
                let (Some(y), Ok(meta)) = (y, std::fs::metadata(&file)) else {
                    continue;
                };
                if let (Some(tile), Ok(written)) = (Tile::new(z, x, y), meta.modified()) {
                    out.push((tile, file, written));
                }
            }
        }
    }
    out
}

/// The store in this build's shape, under the write lock.
async fn keep_in_shape(pool: &SqlitePool, path: &Path) -> Result<()> {
    climb(pool, path, LADDER, &shape()).await
}

/// Bring the store to `shape` up `ladder`: a new file is made in it, one
/// lower on the ladder runs the rungs above it, in the one transaction
/// that records the shape. One a newer line of Datalib wrote, one above
/// the ladder's top, and one whose shape differs with no rung to run are
/// refused before anything is touched.
async fn climb(pool: &SqlitePool, path: &Path, ladder: &[Migration], shape: &Shape) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    if let Err(newer) = datalib_store_meta::refuse_if_newer(path, meta.as_ref()) {
        tx.rollback().await?;
        return Err(anyhow::Error::new(newer));
    }
    if let Some(had) = meta.map(|m| m.shape()) {
        let top = shape.versions.schema;
        if had.versions.schema > top {
            tx.rollback().await?;
            return Err(anyhow::Error::new(AheadOfLadder {
                stored: had.versions.schema,
                top,
            }));
        }
        let rungs = datalib_store_meta::ladder::pending(ladder, had.versions.schema)?;
        if rungs.is_empty() && had != *shape {
            tx.rollback().await?;
            anyhow::bail!(
                "{} is at version {top} of its ladder in another shape than this build's; \
                 a change to its tables or indexes needs a rung on map_tiles::store::LADDER",
                path.display()
            );
        }
        for rung in rungs {
            tracing::info!(store = %path.display(), version = rung.version, name = rung.name, "migrating the map tile store");
            (rung.apply)(&mut tx)
                .await
                .with_context(|| format!("map tile store rung {} ({})", rung.version, rung.name))?;
        }
    }
    for ddl in [TABLE, BY_USE] {
        Sql::ddl(sql_id!("map_tiles.create_on_open"), ddl)
            .query()
            .execute(&mut *tx)
            .await?;
    }
    datalib_store_meta::write_in(&mut tx, StoreKind::OpenStreetMapCache, shape).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> IsoOffsetTimestamp {
        IsoOffsetTimestamp::utc(s.parse().unwrap())
    }

    fn said_forever() -> Said {
        Said {
            validators: Validators::default(),
            cache_control: None,
            stale_at: Timestamp::MAX,
        }
    }

    /// Past its limit the store drops the tiles used longest ago, and a
    /// tile read since it was written counts as used then.
    #[tokio::test]
    async fn the_least_recently_used_tiles_go_first() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TileStore::open(&tmp.path().join("open_street_map_cache.sqlite"))
            .await
            .unwrap();
        let tiles: Vec<Tile> = (0..4).map(|x| Tile::new(2, x, 0).unwrap()).collect();
        let png = [0u8; 100];
        for (tile, when) in tiles.iter().zip(["01", "02", "03", "04"]) {
            let now = at(&format!("2026-12-{when}T00:00:00Z"));
            store
                .write(*tile, &png, &said_forever(), &now, Some(10_000))
                .await
                .unwrap();
        }
        store
            .touch(tiles[0], &at("2026-12-05T00:00:00Z"))
            .await
            .unwrap();

        assert_eq!(store.shrink_to(400).await.unwrap(), 0);
        // 400 held, limit 300: down to 270 takes two, the first written
        // being the last used.
        assert_eq!(store.shrink_to(300).await.unwrap(), 2);
        assert_eq!(
            store.held().await.unwrap(),
            Held {
                tiles: 2,
                bytes: 200
            }
        );
        assert!(store.read(tiles[0]).await.unwrap().is_some());
        assert!(store.read(tiles[1]).await.unwrap().is_none());
        assert!(store.read(tiles[2]).await.unwrap().is_none());
        assert!(store.read(tiles[3]).await.unwrap().is_some());
    }

    fn raw_pool(path: &Path) -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_lazy_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
    }

    async fn tiles_in(pool: &SqlitePool) -> i64 {
        datalib_sql::test_sql!("SELECT COUNT(*) FROM map_tiles")
            .query_scalar()
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A store one rung below this build's keeps every tile through the
    /// rung: this table before it had a `cache_control` column.
    #[tokio::test]
    async fn a_store_a_rung_below_keeps_its_tiles() {
        const OLDER_TABLE: &str = "CREATE TABLE IF NOT EXISTS map_tiles (\
             z INTEGER NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL, \
             size_bytes INTEGER NOT NULL, etag TEXT, last_modified TEXT, \
             stale_at_utc TEXT NOT NULL, used_at_utc TEXT NOT NULL, \
             tz_offset TEXT NOT NULL, png BLOB NOT NULL, PRIMARY KEY (z, x, y))";
        const ADD_CACHE_CONTROL: &[Migration] = &[Migration {
            version: 1,
            name: "keep each tile's Cache-Control",
            apply: |c| {
                Box::pin(async move {
                    datalib_sql::test_sql!("ALTER TABLE map_tiles ADD COLUMN cache_control TEXT")
                        .query()
                        .execute(&mut *c)
                        .await?;
                    Ok(())
                })
            },
        }];
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("open_street_map_cache.sqlite");
        let pool = raw_pool(&path);
        Sql::ddl(datalib_sql::test_sql_id!(), OLDER_TABLE)
            .query()
            .execute(&pool)
            .await
            .unwrap();
        datalib_sql::test_sql!(
            "INSERT INTO map_tiles VALUES (0, 0, 0, 3, NULL, NULL, \
             '2026-12-08T00:00:00+00:00', '2026-12-01T00:00:00+00:00', '+00:00', x'706e67')"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        let older = Shape {
            tables: datalib_store_meta::schema_hash([OLDER_TABLE]),
            ..shape()
        };
        datalib_store_meta::write(&pool, StoreKind::OpenStreetMapCache, &older)
            .await
            .unwrap();

        let this = Shape {
            versions: Versions {
                schema: 1,
                shared: 0,
            },
            ..shape()
        };
        climb(&pool, &path, ADD_CACHE_CONTROL, &this).await.unwrap();
        let (png, cache_control): (Vec<u8>, Option<String>) =
            datalib_sql::test_sql!("SELECT png, cache_control FROM map_tiles")
                .query_as()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((png.as_slice(), cache_control), (&b"png"[..], None));
        assert_eq!(
            datalib_store_meta::read(&pool)
                .await
                .unwrap()
                .unwrap()
                .shape(),
            this
        );
    }

    /// A store in a shape no rung leads from is refused, and its tiles
    /// stay: a map drawn offline needs them more than this build needs the
    /// file.
    #[tokio::test]
    async fn a_store_in_another_shape_with_no_rung_is_refused_and_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("open_street_map_cache.sqlite");
        let store = TileStore::open(&path).await.unwrap();
        let tile = Tile::new(0, 0, 0).unwrap();
        let now = at("2026-12-01T00:00:00Z");
        store
            .write(tile, b"png", &said_forever(), &now, None)
            .await
            .unwrap();
        datalib_store_meta::write(
            &store.pool,
            StoreKind::OpenStreetMapCache,
            &Shape {
                tables: "another shape".into(),
                ..shape()
            },
        )
        .await
        .unwrap();
        store.pool.close().await;

        let refused = TileStore::open(&path).await.err().expect("refused");
        assert!(
            format!("{refused:#}").contains("needs a rung"),
            "{refused:#}"
        );
        assert_eq!(tiles_in(&raw_pool(&path)).await, 1);
    }

    /// The store's DDL changes only with a rung that carries the tiles a
    /// store in the old DDL holds: add one to `LADDER`, then the hashes here.
    #[test]
    fn the_tables_change_only_with_a_rung() {
        assert_eq!(
            (
                datalib_store_meta::ladder::top(LADDER),
                datalib_store_meta::schema_hash([TABLE]),
                datalib_store_meta::schema_hash([BY_USE]),
            ),
            (
                0,
                "d0aca69bfe79e62ecffda4d72905a426ab43f11051794987b3cca1d9112b98a6".to_string(),
                "418d349f7b8c13c4ba6a05ccefb798c00f80e0a1c0cf96ae74d39be643129909".to_string(),
            )
        );
    }
}
