//! A folder of PDFs as nodes: each PDF with its pages, and the folders
//! its paths name.

use std::path::PathBuf;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl_doc_common::in_folders::{self, FOLDERS, IN_FOLDERS};
use datalib_etl_organize::{text, Function, Output, Reader, Source, Table, Units};
use datalib_etl_pdf::ingest::schema_raw::document_is_renderable;
use datalib_etl_render::folders;
use datalib_etl_render::processor::NodeName;
use datalib_schema::providers::Provider;

use crate::convert::{convert, RENDER_VERSION};
use crate::document::{Found, SOURCE_LABEL};
use crate::ids;

/// By the hash of its bytes.
pub static DOCUMENTS: Table = Table {
    name: "pdf_documents",
    key: "blake3",
    columns: &[
        text("page_count"),
        text("ocr_page_count"),
        text("has_encoding_issues"),
        text("pdf_type"),
        text("title"),
        text("author"),
        text("doc_created_at"),
        text("doc_modified_at"),
    ],
};
/// By where each file is under the source's root.
static PATHS: Table = Table {
    name: "pdf_paths",
    key: "id",
    columns: &[text("blake3")],
};
/// One row: the folder the config names.
static ROOT: Table = Table {
    name: "pdf_scan_meta",
    key: "id",
    columns: &[text("root")],
};

static FUNCTIONS: &[Function] = &[
    Function::new("path", Units::Rows(&PATHS)).writes(&IN_FOLDERS),
    Function::new("folder", FOLDERS),
    Function::new("document", Units::Rows(&DOCUMENTS)),
];

pub struct Pdf {
    pub source_id: String,
}

#[async_trait]
impl Source for Pdf {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&DOCUMENTS, &PATHS, &ROOT]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "path" => Ok(Output::rows(in_folders::above(unit))),
            "folder" => {
                let folder = |path: &str| ids::folder(&self.source_id, path);
                in_folders::node(&self.source_id, Provider::Pdf, SOURCE_LABEL, unit, &folder)
                    .map(Output::nodes)
            }
            "document" => self.document(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    /// One that could not be read has no bytes to name it by, so its
    /// problem is its folder's.
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        if table != PATHS.name {
            return Vec::new();
        }
        folders::above_file(record, &|path| ids::folder(&self.source_id, path))
    }
}

impl Pdf {
    async fn document(&self, blake3: &str, read: &Reader) -> Result<Output> {
        let Some(row) = read.get(&DOCUMENTS, blake3).await? else {
            return Ok(Output::default());
        };
        let count = |column| row.number(column).map(Option::unwrap_or_default);
        let garbled = row.get("has_encoding_issues") != Some("0");
        if !document_is_renderable(count("page_count")?, count("ocr_page_count")?, garbled) {
            return Ok(Output::default());
        }
        let paths = read.list(&PATHS, "blake3", blake3).await?;
        let roots = read.whole(&ROOT).await?;
        let Some(first) = paths.first() else {
            return Ok(Output::default());
        };
        let root = roots.first().and_then(|row| row.get("root"));
        let file = PathBuf::from(root.context("no scan says where the files are")?);
        let found = Found {
            source_id: &self.source_id,
            row: &row,
            file: file.join(first.key()),
            paths: paths.iter().map(|row| row.key()).collect(),
        };
        // Its bytes stay in the person's folder, and are asked for last.
        let bytes = read.bytes_on_disk(&found.file, blake3).await?;
        let read = bytes.map(|b| convert(&b, &found.file)).transpose()?;
        Ok(Output::nodes(found.nodes(read)?))
    }
}
