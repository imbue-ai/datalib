//! The files of a recording, read again from where the `gpx` source found
//! them: the person's folder, or for a file they have since deleted, the
//! copy the source kept.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{blake3_hex, open_cas_for_render};
use datalib_etl::doltlite_raw;
use datalib_sql::{sql, Sql};
use sqlx::SqlitePool;

use crate::Gpx;

/// One file of a recording, and what is in it.
pub struct Stored {
    /// Where it is, or was, under the source's folder.
    pub path: String,
    pub read: Read,
}

pub enum Read {
    Gpx(Box<Gpx>),
    /// The file holds other bytes than the last sync read.
    Changed,
    /// Why it could not be read.
    Failed(String),
}

const LIVE_SQL: Sql = sql!(
    "gpx.list_files_of_recording",
    "SELECT f.blake3, min(p.id) FROM gpx_files f INDEXED BY idx_gpx_files_recording \
     JOIN gpx_paths p INDEXED BY idx_gpx_paths_blake3 ON p.blake3 = f.blake3 \
     WHERE f.recording = ?1 GROUP BY f.blake3 ORDER BY 2"
);

const DELETED_SQL: Sql = sql!(
    "gpx.list_deleted_files_of_recording",
    "SELECT f.blake3, min(d.id) FROM gpx_files f INDEXED BY idx_gpx_files_recording \
     JOIN gpx_deleted_files d INDEXED BY idx_gpx_deleted_files_blake3 ON d.blake3 = f.blake3 \
     WHERE f.recording = ?1 GROUP BY f.blake3 ORDER BY 2"
);

const ROOT_SQL: Sql = sql!("gpx.read_scanned_root", "SELECT root FROM gpx_scan_meta");

/// Where one file's bytes are: its hash, and its path under the folder.
type Listed = (String, String);

struct Listing {
    root: PathBuf,
    files: Vec<Listed>,
    /// Every file is one the person deleted.
    deleted: bool,
}

/// The files that hold `recording`, from the raw store in `raw_dir` as last
/// committed; none where the store has none.
pub async fn files(raw_dir: &Path, recording: &str) -> Result<Vec<Stored>> {
    let store = doltlite_raw::db_path_for(raw_dir);
    let Some(reader) = doltlite_raw::open_reader(&store, None).await? else {
        return Ok(Vec::new());
    };
    let listing = list(reader.pool(), recording).await;
    reader.close().await;
    let Some(listing) = listing? else {
        return Ok(Vec::new());
    };
    if listing.deleted {
        return kept(&store, listing.files).await;
    }
    tokio::task::spawn_blocking(move || {
        let read = |(blake3, path): Listed| Stored {
            read: on_disk(&listing.root.join(&path), &blake3),
            path,
        };
        listing.files.into_iter().map(read).collect()
    })
    .await
    .context("read a recording's files")
}

async fn list(pool: &SqlitePool, recording: &str) -> Result<Option<Listing>> {
    let root: Option<String> = ROOT_SQL.query_scalar().fetch_optional(pool).await?;
    let Some(root) = root else {
        return Ok(None);
    };
    let live: Vec<Listed> = LIVE_SQL.query_as().bind(recording).fetch_all(pool).await?;
    // It is deleted once no file has it.
    let deleted = live.is_empty();
    let files = match deleted {
        false => live,
        true => {
            let gone = DELETED_SQL.query_as().bind(recording);
            gone.fetch_all(pool).await?
        }
    };
    Ok(Some(Listing {
        root: PathBuf::from(root),
        files,
        deleted,
    }))
}

fn on_disk(file: &Path, blake3: &str) -> Read {
    match std::fs::read(file) {
        Ok(bytes) if blake3_hex(&bytes) == blake3 => parsed(&bytes),
        Ok(_) => Read::Changed,
        Err(why) => Read::Failed(why.to_string()),
    }
}

async fn kept(store: &Path, files: Vec<Listed>) -> Result<Vec<Stored>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let cas = open_cas_for_render(store).await?;
    let cas = cas.with_context(|| {
        format!(
            "{} keeps deleted files, and has no blob store",
            store.display()
        )
    })?;
    let mut out = Vec::new();
    for (blake3, path) in files {
        let read = match cas.get(&blake3).await {
            Ok(Some(kept)) => parsed(&kept.bytes),
            Ok(None) => Read::Failed("Datalib kept no copy of it".to_string()),
            Err(why) => Read::Failed(format!("{why:#}")),
        };
        out.push(Stored { path, read });
    }
    cas.close().await;
    Ok(out)
}

fn parsed(bytes: &[u8]) -> Read {
    match crate::parse(bytes) {
        Ok(gpx) => Read::Gpx(Box::new(gpx)),
        Err(why) => Read::Failed(format!("{why:#}")),
    }
}
