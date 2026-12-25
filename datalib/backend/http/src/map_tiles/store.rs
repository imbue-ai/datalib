//! `system/open_street_map_cache.sqlite`: each tile the places map drew, its bytes and
//! what upstream said about them, in plain SQLite that only this server
//! writes. It is a cache: a file in another shape is emptied, not
//! migrated, and deleting it loses nothing that cannot be fetched again.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_remote_fetch::Validators;
use datalib_sql::{sql, sql_id, Sql};
use datalib_store_meta::{Shape, StoreKind};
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

fn shape() -> Shape {
    Shape {
        indexes: Some(datalib_store_meta::schema_hash([BY_USE])),
        ..Shape::of_tables(datalib_store_meta::schema_hash([TABLE]))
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

/// The store in this build's shape, under the write lock. One a newer
/// line of Datalib wrote is refused before anything is touched; one in
/// any other shape, or recording none, loses its tiles.
async fn keep_in_shape(pool: &SqlitePool, path: &Path) -> Result<()> {
    let shape = shape();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    if let Err(newer) = datalib_store_meta::refuse_if_newer(path, meta.as_ref()) {
        tx.rollback().await?;
        return Err(anyhow::Error::new(newer));
    }
    let had = meta.map(|m| m.shape());
    if had.as_ref() != Some(&shape) {
        if had.is_some() {
            tracing::info!(store = %path.display(), "map tiles kept in another shape; emptying it");
        }
        sql!(
            "map_tiles.drop_index_of_another_shape",
            "DROP INDEX IF EXISTS map_tiles_by_use"
        )
        .query()
        .execute(&mut *tx)
        .await?;
        sql!(
            "map_tiles.drop_table_of_another_shape",
            "DROP TABLE IF EXISTS map_tiles"
        )
        .query()
        .execute(&mut *tx)
        .await?;
    }
    for ddl in [TABLE, BY_USE] {
        Sql::ddl(sql_id!("map_tiles.create_on_open"), ddl)
            .query()
            .execute(&mut *tx)
            .await?;
    }
    datalib_store_meta::write_in(&mut tx, StoreKind::OpenStreetMapCache, &shape).await?;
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

    /// A store written in another shape is emptied rather than refused:
    /// what it held can be fetched again.
    #[tokio::test]
    async fn a_store_in_another_shape_is_emptied() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("open_street_map_cache.sqlite");
        let store = TileStore::open(&path).await.unwrap();
        let tile = Tile::new(0, 0, 0).unwrap();
        let now = at("2026-12-01T00:00:00Z");
        store
            .write(tile, b"png", &said_forever(), &now, Some(10_000))
            .await
            .unwrap();
        datalib_store_meta::write(
            &store.pool,
            StoreKind::OpenStreetMapCache,
            &Shape::of_tables("an older shape".into()),
        )
        .await
        .unwrap();
        store.pool.close().await;

        let store = TileStore::open(&path).await.unwrap();
        assert_eq!(store.held().await.unwrap(), Held { tiles: 0, bytes: 0 });
    }
}
