//! A folder of GPX files as nodes: each recording with what is in it, and
//! the folders its files are in.

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl_doc_common::in_folders::{self, FOLDERS, IN_FOLDERS};
use datalib_etl_doc_common::in_place::ScanTables;
use datalib_etl_gpx::gpx;
use datalib_etl_organize::{text, Function, Output, Reader, Source, Table, Units};
use datalib_etl_render::folders;
use datalib_etl_render::problem::NodeName;
use datalib_schema::providers::Provider;

use crate::document::{Copy, Recording, SOURCE_LABEL};
use crate::ids;
use crate::track::Grain;

/// Bump when what this crate writes for a recording changes, so that those
/// already stored are made again.
pub const RENDER_VERSION: u32 = 4;

/// By the hash of its bytes.
pub static FILES: Table = Table {
    name: "gpx_files",
    key: "blake3",
    columns: &[text("recording")],
};
static SCAN: ScanTables = ScanTables::new("gpx_paths", "gpx_scan_meta", "gpx_deleted_files");

static FUNCTIONS: &[Function] = &[
    Function::new("path", Units::Rows(&SCAN.paths))
        .and(Units::Rows(&SCAN.deleted))
        .writes(&IN_FOLDERS),
    Function::new("folder", FOLDERS),
    Function::new("recording", Units::Values(&FILES, "recording")),
];

pub struct GpxTracks {
    pub source_id: String,
    pub grain: Grain,
}

#[async_trait]
impl Source for GpxTracks {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!(
            "cells at {} over {} ms",
            self.grain.resolution, self.grain.bucket_ms
        )
    }
    fn raw(&self) -> Vec<&'static Table> {
        std::iter::once(&FILES).chain(SCAN.all()).collect()
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "path" => Ok(Output::rows(in_folders::above(unit))),
            "folder" => {
                let folder = |path: &str| ids::folder(&self.source_id, path);
                in_folders::node(&self.source_id, Provider::Gpx, SOURCE_LABEL, unit, &folder)
                    .map(Output::nodes)
            }
            "recording" => self.recording(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    /// One that could not be read has no points to name it by, so its
    /// problem is its folder's.
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        if table != SCAN.paths.name {
            return Vec::new();
        }
        folders::above_file(record, &|path| ids::folder(&self.source_id, path))
    }
}

impl GpxTracks {
    async fn recording(&self, key: &str, read: &Reader) -> Result<Output> {
        let mut found = Vec::new();
        for file in read.list(&FILES, "recording", key).await? {
            found.extend(SCAN.find(file.key(), read).await?);
        }
        // A recording is deleted once no file has it, whatever else was
        // cleaned up beside the one that is left.
        if found.iter().any(|f| f.deleted_at.is_none()) {
            found.retain(|f| f.deleted_at.is_none());
        }
        found.sort_by(|a, b| a.paths.cmp(&b.paths));
        let mut copies = Vec::new();
        for found in found {
            let bytes = found.bytes(read).await?;
            let gpx = bytes.map(|bytes| gpx::parse(&bytes)).transpose()?;
            copies.push(Copy { found, gpx });
        }
        if copies.is_empty() {
            return Ok(Output::default());
        }
        let recording = Recording {
            source_id: &self.source_id,
            key,
            copies,
        };
        Ok(Output::nodes(recording.nodes(self.grain)?))
    }
}
