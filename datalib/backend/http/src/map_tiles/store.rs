//! `tiles-v1.sqlite`, in the folder `datalib_runtime::cache::map_tiles_dir`
//! names: each OpenStreetMap tile a map drew, its bytes and what upstream
//! said about them, and the most to keep. Plain SQLite.
//!
//! **Several programs read and write the one file**: every library's server,
//! and any other map app of ours, each of a version of its own. So nothing
//! here goes by Datalib's version, as the stores in a library do: the
//! format's version is in the file's name and in `PRAGMA user_version`. A
//! change to the tables is a new file, `tiles-v2.sqlite`, which takes this
//! one's tiles and leaves it for the apps that still read it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_remote_fetch::Validators;
use datalib_sql::{sql, sql_id, Sql};
use datalib_time::IsoOffsetTimestamp;
use jiff::Timestamp;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::Row;

use super::freshness::evictions;
use super::Tile;

const FILE: &str = "tiles-v1.sqlite";
const FORMAT: i64 = 1;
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
/// One row once a person has chosen the most to keep; its `limit_bytes` is
/// NULL when they chose no limit.
const LIMIT: &str = "CREATE TABLE IF NOT EXISTS chosen_limit (\
     only INTEGER PRIMARY KEY CHECK (only = 1), \
     limit_bytes INTEGER)";
/// How long a statement waits for another program's write.
const BUSY: Duration = Duration::from_secs(10);
/// Tiles moved from an older build's files per transaction.
const IMPORT_BATCH: usize = 200;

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
    /// The store in `dir`, made if it is not there.
    pub async fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let path = dir.join(FILE);
        let opts = SqliteConnectOptions::new()
            .filename(datalib_runtime::plain_sqlite::uri(&path))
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
        if let Err(e) = make_or_check(&pool, &path).await {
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
    /// recently used tiles past the limit, if there is one.
    pub async fn write(
        &self,
        tile: Tile,
        png: &[u8],
        said: &Said,
        now: &IsoOffsetTimestamp,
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
        self.shrink().await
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

    /// The most bytes of tiles to keep; `None` for no limit.
    pub async fn limit(&self) -> Result<Option<u64>> {
        Ok(self.chosen_limit().await?.flatten())
    }

    /// The outer `None` while no one has chosen.
    async fn chosen_limit(&self) -> Result<Option<Option<u64>>> {
        let limit: Option<Option<i64>> = sql!(
            "map_tiles.read_limit",
            "SELECT limit_bytes FROM chosen_limit"
        )
        .query_scalar()
        .fetch_optional(&self.pool)
        .await?;
        Ok(limit.map(|l| l.map(|l| l as u64)))
    }

    /// Keep at most `limit_bytes` from here on, for every program that uses
    /// this store, and shed what is past it now.
    pub async fn set_limit(&self, limit_bytes: Option<u64>) -> Result<()> {
        sql!(
            "map_tiles.write_limit",
            "INSERT INTO chosen_limit (only, limit_bytes) VALUES (1, ?) \
             ON CONFLICT (only) DO UPDATE SET limit_bytes = excluded.limit_bytes"
        )
        .query()
        .bind(limit_bytes.map(|l| l as i64))
        .execute(&self.pool)
        .await?;
        self.shrink().await
    }

    /// Delete the least recently used tiles until what is held fits the
    /// limit (`freshness::evictions`), and hand their pages back to the
    /// disk.
    async fn shrink(&self) -> Result<()> {
        let Some(limit_bytes) = self.limit().await? else {
            return Ok(());
        };
        if self.held().await?.bytes <= limit_bytes {
            return Ok(());
        }
        // One write transaction, so that no other program's tile takes a
        // rowid listed here.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let oldest_first: Vec<(i64, u64)> = sql!(
            "map_tiles.list_by_use",
            "SELECT rowid, size_bytes FROM map_tiles INDEXED BY map_tiles_by_use \
             ORDER BY used_at_utc"
        )
        .query()
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| Ok((r.try_get::<i64, _>(0)?, r.try_get::<i64, _>(1)? as u64)))
        .collect::<Result<_, sqlx::Error>>()?;
        let held = oldest_first.iter().map(|(_, size)| size).sum();
        let gone = evictions(&oldest_first, held, limit_bytes);
        sql!(
            "map_tiles.evict_tiles",
            "DELETE FROM map_tiles WHERE rowid IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(&gone).expect("integers serialize"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.free_pages().await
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

    /// Take the limit a library chose for itself, unless one has been
    /// chosen here.
    pub async fn take_limit(&self, limit_bytes: u64) -> Result<()> {
        if self.chosen_limit().await?.is_none() {
            self.set_limit(Some(limit_bytes)).await?;
        }
        Ok(())
    }

    /// Move the tiles an older build kept in the library's own `store` into
    /// this one, then delete it. A tile held here already keeps its row. The
    /// number of tiles moved.
    pub async fn take_store(&self, store: &Path) -> Result<usize> {
        let from = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(BUSY)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(datalib_runtime::plain_sqlite::uri(store))
                    .busy_timeout(BUSY),
            )
            .await
            .with_context(|| format!("open {}", store.display()))?;
        let moved = self.copy_from(&from).await;
        from.close().await;
        let moved = moved.with_context(|| format!("read {}", store.display()))?;
        self.shrink().await?;
        for suffix in ["-wal", "-shm", ""] {
            let mut file = store.as_os_str().to_owned();
            file.push(suffix);
            let file = PathBuf::from(file);
            match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("delete {}", file.display()))
                }
                _ => {}
            }
        }
        Ok(moved)
    }

    async fn copy_from(&self, from: &SqlitePool) -> Result<usize> {
        let mut moved = 0;
        let mut after = 0i64;
        loop {
            let rows = sql!(
                "map_tiles.list_older_tiles",
                "SELECT rowid, z, x, y, size_bytes, etag, last_modified, cache_control, \
                   stale_at_utc, used_at_utc, tz_offset, png \
                 FROM map_tiles WHERE rowid > ? ORDER BY rowid LIMIT ?"
            )
            .query()
            .bind(after)
            .bind(IMPORT_BATCH as i64)
            .fetch_all(from)
            .await?;
            let Some(last) = rows.last() else {
                return Ok(moved);
            };
            after = last.try_get("rowid")?;
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            for r in &rows {
                let done = sql!(
                    "map_tiles.take_older_tile",
                    "INSERT OR IGNORE INTO map_tiles \
                       (z, x, y, size_bytes, etag, last_modified, cache_control, \
                        stale_at_utc, used_at_utc, tz_offset, png) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
                )
                .query()
                .bind(r.try_get::<i64, _>("z")?)
                .bind(r.try_get::<i64, _>("x")?)
                .bind(r.try_get::<i64, _>("y")?)
                .bind(r.try_get::<i64, _>("size_bytes")?)
                .bind(r.try_get::<Option<String>, _>("etag")?)
                .bind(r.try_get::<Option<String>, _>("last_modified")?)
                .bind(r.try_get::<Option<String>, _>("cache_control")?)
                .bind(r.try_get::<String, _>("stale_at_utc")?)
                .bind(r.try_get::<String, _>("used_at_utc")?)
                .bind(r.try_get::<String, _>("tz_offset")?)
                .bind(r.try_get::<Vec<u8>, _>("png")?)
                .execute(&mut *tx)
                .await?;
                moved += done.rows_affected() as usize;
            }
            tx.commit().await?;
        }
    }

    /// Move the tiles an older build kept as `<z>/<x>/<y>.png` under `dir`
    /// into the store, as current as that build held them (a week from
    /// when each was written), then delete `dir`. A tile the store already
    /// holds keeps its row. The number of tiles moved.
    pub async fn take_files(&self, dir: &Path) -> Result<usize> {
        let found = {
            let dir = dir.to_path_buf();
            tokio::task::spawn_blocking(move || files_of(&dir)).await?
        };
        let mut moved = 0;
        for batch in found.chunks(IMPORT_BATCH) {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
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
        self.shrink().await?;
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

/// Make a new file's tables, or see that a file that has some is in this
/// format, under the write lock: another program may be making the same file.
async fn make_or_check(pool: &SqlitePool, path: &Path) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let format: i64 = sql!("map_tiles.read_format", "PRAGMA user_version")
        .query_scalar()
        .fetch_one(&mut *tx)
        .await?;
    if format == FORMAT {
        return Ok(tx.rollback().await?);
    }
    let tables: i64 = sql!(
        "map_tiles.count_tables",
        "SELECT COUNT(*) FROM sqlite_schema"
    )
    .query_scalar()
    .fetch_one(&mut *tx)
    .await?;
    anyhow::ensure!(
        format == 0 && tables == 0,
        "{} says it is in format {format}, and holds {tables} tables and indexes; \
         a map tile store of this name is in format {FORMAT}",
        path.display()
    );
    for ddl in [TABLE, BY_USE, LIMIT, "PRAGMA user_version = 1"] {
        Sql::ddl(sql_id!("map_tiles.create_on_open"), ddl)
            .query()
            .execute(&mut *tx)
            .await?;
    }
    Ok(tx.commit().await?)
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
        let store = TileStore::open(tmp.path()).await.unwrap();
        let tiles: Vec<Tile> = (0..4).map(|x| Tile::new(2, x, 0).unwrap()).collect();
        let png = [0u8; 100];
        for (tile, when) in tiles.iter().zip(["01", "02", "03", "04"]) {
            let now = at(&format!("2026-12-{when}T00:00:00Z"));
            store
                .write(*tile, &png, &said_forever(), &now)
                .await
                .unwrap();
        }
        store
            .touch(tiles[0], &at("2026-12-05T00:00:00Z"))
            .await
            .unwrap();

        store.set_limit(Some(400)).await.unwrap();
        assert_eq!(store.held().await.unwrap().tiles, 4);
        // 400 held, limit 300: down to 270 takes two, the first written
        // being the last used.
        store.set_limit(Some(300)).await.unwrap();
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

    /// Two programs open the store at once, before there is a file, and
    /// write to it at once: each finds the other's tiles, and one limit
    /// holds for both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_programs_share_one_store() {
        const EACH: u32 = 40;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("made/on/open");
        let (a, b) = tokio::join!(TileStore::open(&dir), TileStore::open(&dir));
        let (a, b) = (a.unwrap(), b.unwrap());
        let write = |store: TileStore, y: u32| async move {
            for x in 0..EACH {
                let now = at("2026-12-01T00:00:00Z");
                store
                    .write(
                        Tile::new(6, x, y).unwrap(),
                        &[0; 100],
                        &said_forever(),
                        &now,
                    )
                    .await
                    .unwrap();
            }
            store
        };
        let (a, b) = tokio::join!(tokio::spawn(write(a, 0)), tokio::spawn(write(b, 1)));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.held().await.unwrap().tiles, u64::from(2 * EACH));
        assert!(a.read(Tile::new(6, 7, 1).unwrap()).await.unwrap().is_some());

        a.set_limit(Some(1000)).await.unwrap();
        assert_eq!(b.limit().await.unwrap(), Some(1000));
        let b = write(b, 2).await;
        assert!(b.held().await.unwrap().bytes <= 1000);
    }

    /// A file of this name in another format is refused, and left as it is.
    #[tokio::test]
    async fn a_store_in_another_format_is_refused_and_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TileStore::open(tmp.path()).await.unwrap();
        let tile = Tile::new(0, 0, 0).unwrap();
        let now = at("2026-12-01T00:00:00Z");
        store
            .write(tile, b"png", &said_forever(), &now)
            .await
            .unwrap();
        datalib_sql::test_sql!("PRAGMA user_version = 7")
            .query()
            .execute(&store.pool)
            .await
            .unwrap();
        let refused = TileStore::open(tmp.path()).await.err().expect("refused");
        assert!(format!("{refused:#}").contains("format 7"), "{refused:#}");
        assert_eq!(store.held().await.unwrap().tiles, 1);
    }

    /// Other programs, of other versions, read this file: what is in it
    /// changes only with its name.
    #[test]
    fn the_tables_change_only_with_the_files_name() {
        assert_eq!(FILE, format!("tiles-v{FORMAT}.sqlite"));
        assert_eq!(
            datalib_store_meta::schema_hash([TABLE, BY_USE, LIMIT]),
            "f60a0d1f25d7e95fd4ae1db14ae2020ec837c6071089259e0ece0ecb4a307338"
        );
    }
}
