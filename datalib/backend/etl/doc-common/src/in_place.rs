//! The files of a folder indexed where it is, as its scan left them
//! (`datalib_etl_files::in_place`): where each one's bytes are, and which
//! the person has since deleted.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use datalib_etl_organize::{text, Column, Reader, Table};
use datalib_etl_render::blocks::{text as say, Block, Inline};

const PATH: &[Column] = &[text("blake3")];
const ROOT: &[Column] = &[text("root")];
const DELETED: &[Column] = &[text("blake3"), text("deleted_at_utc")];

/// The tables a scan writes.
pub struct ScanTables {
    /// By where each file is under the source's root.
    pub paths: Table,
    /// One row: the folder the config names.
    pub root: Table,
    /// Files the person deleted, by where each was.
    pub deleted: Table,
}

impl ScanTables {
    pub const fn new(paths: &'static str, root: &'static str, deleted: &'static str) -> Self {
        ScanTables {
            paths: Table::by_id(paths, PATH),
            root: Table::by_id(root, ROOT),
            deleted: Table::by_id(deleted, DELETED),
        }
    }

    pub fn all(&'static self) -> [&'static Table; 3] {
        [&self.paths, &self.root, &self.deleted]
    }

    /// Where the bytes `blake3` are, or were; `None` where no path has
    /// them, or no scan has finished.
    pub async fn find(&'static self, blake3: &str, read: &Reader) -> Result<Option<Found>> {
        let roots = read.whole(&self.root).await?;
        let Some(root) = roots.first().and_then(|row| row.get("root")) else {
            return Ok(None);
        };
        let live = read.list(&self.paths, "blake3", blake3).await?;
        let gone = match live.is_empty() {
            true => read.list(&self.deleted, "blake3", blake3).await?,
            false => Vec::new(),
        };
        let deleted_at = gone
            .iter()
            .filter_map(|row| row.get("deleted_at_utc"))
            .max();
        let paths = live.iter().chain(&gone).map(|row| row.key().to_string());
        let paths: Vec<String> = paths.collect();
        Ok((!paths.is_empty()).then(|| Found {
            blake3: blake3.to_string(),
            deleted_at: deleted_at.map(str::to_string),
            root: PathBuf::from(root),
            paths,
        }))
    }
}

/// One file's bytes, at every path that has them.
#[derive(Debug, Clone)]
pub struct Found {
    pub blake3: String,
    /// The least first; there is one. Where each was, for a deleted one.
    pub paths: Vec<String>,
    /// When a sync first found it gone from everywhere it was.
    pub deleted_at: Option<String>,
    pub root: PathBuf,
}

impl Found {
    /// The first of them on disk; `None` for one that is gone.
    pub fn file(&self) -> Option<PathBuf> {
        let is_there = self.deleted_at.is_none();
        is_there.then(|| self.root.join(&self.paths[0]))
    }

    /// Its bytes, from the person's folder, or for one they deleted, the
    /// copy the scan kept; `None` where the file now holds others.
    pub async fn bytes(&self, read: &Reader) -> Result<Option<Arc<Vec<u8>>>> {
        match self.file() {
            Some(file) => read.bytes_on_disk(&file, &self.blake3).await,
            None => read.bytes(&self.blake3).await,
        }
    }

    /// What its document says first, where the person deleted it.
    pub fn notice(&self) -> Option<Block> {
        self.deleted_at.as_deref().map(deleted_notice)
    }
}

/// What the document of a file first found gone at `at` says first.
pub fn deleted_notice(at: &str) -> Block {
    Block::Para(vec![Inline::Em(vec![
        say("This file was deleted from its folder. Datalib keeps this copy, and first found it gone "),
        Inline::Time(at.to_string()),
        say("."),
    ])])
}
