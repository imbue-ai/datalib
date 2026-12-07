//! Reading `previews.db` and the preview files it names. Read-only, one
//! connection, closed before returning: Lightroom may have the catalog
//! open and writing.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_photo_schema::Pictures;
use datalib_sql::sql;
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};
use sqlx::Row;

use crate::{Level, Render};

/// One catalog's `previews.db`, open.
pub struct Previews {
    pool: SqlitePool,
    dir: std::path::PathBuf,
}

impl Previews {
    /// The previews of the catalog at `catalog`; `None` when it has none
    /// on this computer.
    pub async fn open(catalog: &Path) -> Result<Option<Previews>> {
        let Some(dir) = crate::previews_dir(catalog) else {
            return Ok(None);
        };
        let db = dir.join("previews.db");
        if !db.exists() {
            return Ok(None);
        }
        let opts = datalib_sqlite_open::file(&db)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(2));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .with_context(|| format!("open {}", db.display()))?;
        Ok(Some(Previews { pool, dir }))
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    /// The render `previews.db` says is current for the image whose
    /// `id_local` is `image_id_local`, or `None` when it has none.
    pub async fn render(&self, image_id_local: i64) -> Result<Option<Render>> {
        let entry = sql!(
            "lightroom_previews.find_cache_entry",
            "SELECT CAST(uuid AS TEXT) AS uuid, CAST(digest AS TEXT) AS digest, \
                    CAST(orientation AS TEXT) AS orientation \
               FROM ImageCacheEntry WHERE CAST(imageId AS INTEGER) = ?"
        )
        .query()
        .bind(image_id_local)
        .fetch_optional(&self.pool)
        .await
        .context("read ImageCacheEntry")?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        let (uuid, digest): (String, String) = (entry.get("uuid"), entry.get("digest"));
        let levels = sql!(
            "lightroom_previews.list_pyramid_levels",
            "SELECT CAST(level AS INTEGER) AS level, \
                    CAST(longDimension AS INTEGER) AS long_edge \
               FROM PyramidLevel WHERE uuid = ? AND digest = ? ORDER BY level"
        )
        .query()
        .bind(&uuid)
        .bind(&digest)
        .fetch_all(&self.pool)
        .await
        .context("read PyramidLevel")?
        .into_iter()
        .map(|r| Level {
            level: r.get("level"),
            long_edge: r.get("long_edge"),
        })
        .collect();
        Ok(Some(Render {
            dir: self.dir.clone(),
            uuid,
            digest,
            levels,
            orientation: entry.get("orientation"),
        }))
    }

    /// Every image's current render, by `id_local`, in one read.
    pub async fn every_render(&self) -> Result<HashMap<i64, Render>> {
        let rows = sql!(
            "lightroom_previews.list_every_render",
            "SELECT CAST(e.imageId AS INTEGER) AS image, CAST(e.uuid AS TEXT) AS uuid, \
                    CAST(e.digest AS TEXT) AS digest, \
                    CAST(e.orientation AS TEXT) AS orientation, \
                    CAST(p.level AS INTEGER) AS level, \
                    CAST(p.longDimension AS INTEGER) AS long_edge \
               FROM ImageCacheEntry e \
               LEFT JOIN PyramidLevel p ON p.uuid = e.uuid AND p.digest = e.digest \
              ORDER BY image, level"
        )
        .query()
        .fetch_all(&self.pool)
        .await
        .context("read ImageCacheEntry and PyramidLevel")?;
        let mut out: HashMap<i64, Render> = HashMap::new();
        for row in rows {
            let render = out.entry(row.get("image")).or_insert_with(|| Render {
                dir: self.dir.clone(),
                uuid: row.get("uuid"),
                digest: row.get("digest"),
                levels: Vec::new(),
                orientation: row.get("orientation"),
            });
            if let (Some(level), Some(long_edge)) = (row.get("level"), row.get("long_edge")) {
                render.levels.push(Level { level, long_edge });
            }
        }
        Ok(out)
    }
}

/// The render current for one photo's pictures: [`Previews::render`],
/// with the catalog opened and closed around it.
pub async fn current_render(pictures: &Pictures) -> Result<Option<Render>> {
    let Pictures::Lightroom {
        catalog: Some(catalog),
        image_id_local,
        ..
    } = pictures
    else {
        return Ok(None);
    };
    let Some(previews) = Previews::open(Path::new(catalog)).await? else {
        return Ok(None);
    };
    let render = previews.render(*image_id_local).await;
    previews.close().await;
    render
}

/// One size of a render: the loose JPEG of a newer catalog, else the
/// level inside an older catalog's `.lrprev`. `None` when neither holds
/// it.
pub async fn bytes(render: &Render, level: Level) -> Result<Option<Vec<u8>>> {
    if let Some(path) =
        crate::loose_file(&render.dir, &render.uuid, &render.digest, level.long_edge)
    {
        if let Ok(bytes) = tokio::fs::read(&path).await {
            return Ok(Some(bytes));
        }
    }
    let Some(path) = crate::lrprev_file(&render.dir, &render.uuid, &render.digest) else {
        return Ok(None);
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(crate::lrprev_level(&bytes, level.level).map(<[u8]>::to_vec)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}
