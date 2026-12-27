//! A folder of notes as nodes: each note with its headings, and the
//! folders it is in.

use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl_doc_common::in_folders::{self, FOLDERS, IN_FOLDERS};
use datalib_etl_files::file_checkpoint::INGESTED_FILES_TABLE;
use datalib_etl_markdown::ingest::schema_raw::{
    MARKDOWN_ATTACHMENTS, MARKDOWN_DELETED_FILES, MARKDOWN_FILES, MARKDOWN_SCAN_META,
};
use datalib_etl_markdown::ingest::CHECKPOINT_SCOPE;
use datalib_etl_organize::{text, Function, Output, Reader, Source, Table, Units};
use datalib_etl_render::folders;
use datalib_etl_render::problem::NodeName;
use datalib_schema::providers::Provider;

use crate::headings::NoteKey;
use crate::note::{folder_id, note_id, split_properties, Note, ENTITY_KIND_NOTE, SOURCE_LABEL};
use crate::vault::{self, Vault, FILES, HEADING_IDS};
use crate::{ids, links, RENDER_VERSION};

/// By its path under the source's root.
static NOTES: Table = Table::by_id(MARKDOWN_FILES, &[text("modified_at"), text("text")]);
/// By its path too, which has an index.
pub(crate) static IMAGES: Table = Table {
    name: MARKDOWN_ATTACHMENTS,
    key: "name",
    columns: &[text("blake3")],
};
/// One row: the folder the config names.
static ROOT: Table = Table::by_id(MARKDOWN_SCAN_META, &[text("root")]);
/// The notes and images whose file is gone, by path.
static DELETED: Table = Table::by_id(MARKDOWN_DELETED_FILES, &[text("deleted_at_utc")]);

static FUNCTIONS: &[Function] = &[
    Function::new("file", Units::Rows(&NOTES))
        .and(Units::Rows(&IMAGES))
        .and(Units::Rows(&DELETED))
        .writes(&FILES),
    Function::new("heading_ids", Units::Rows(&NOTES)).writes(&HEADING_IDS),
    Function::new("path", Units::Rows(&NOTES)).writes(&IN_FOLDERS),
    Function::new("folder", FOLDERS),
    Function::new("note", Units::Rows(&NOTES)).and(Units::Rows(&DELETED)),
];

pub struct Markdown {
    pub source_id: String,
    /// The step whose blob store holds the images.
    pub files_in: String,
}

#[async_trait]
impl Source for Markdown {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&NOTES, &IMAGES, &ROOT, &DELETED]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "path" => return Ok(Output::rows(in_folders::above(unit))),
            "folder" => {
                let folder = |path: &str| folder_id(&self.source_id, path);
                let provider = Provider::Markdown;
                return in_folders::node(&self.source_id, provider, SOURCE_LABEL, unit, &folder)
                    .map(Output::nodes);
            }
            _ => {}
        }
        let deleted = match name {
            "heading_ids" => None,
            _ => read.get(&DELETED, unit).await?,
        };
        let deleted_at = deleted.as_ref().and_then(|row| row.get("deleted_at_utc"));
        let Some(row) = read.get(&NOTES, unit).await? else {
            let image = match name {
                "file" => read.get(&IMAGES, unit).await?,
                _ => None,
            };
            let image = image.as_ref().map(vault::image);
            return Ok(Output::rows(image.map(|row| vault::kept(row, deleted_at))));
        };
        let text = row.get("text").unwrap_or_default();
        let ids = ids::of_note(text);
        match name {
            "file" => Ok(Output::rows([vault::kept(
                vault::note(unit, &ids),
                deleted_at,
            )])),
            "heading_ids" => Ok(Output::rows(vault::heading_ids(unit, &ids))),
            "note" => {
                let (_, body) = split_properties(text);
                let targets = links::targets(body);
                let vault = Vault::new(&self.source_id, &self.files_in);
                let vault = vault.around(unit, &ids, &targets, read).await?;
                let root = read.whole(&ROOT).await?;
                let note = Note {
                    path: unit,
                    text,
                    modified_at: row.get("modified_at"),
                    deleted_at,
                    root: root.first().and_then(|row| row.get("root")).map(Path::new),
                };
                Ok(Output::nodes(note.nodes(&ids, &vault)?))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }
    /// A path the download could not read, or read only in part, is under
    /// the scan's own tables rather than the store's.
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let path = match table {
            "files" => Some(record),
            INGESTED_FILES_TABLE => record
                .strip_prefix(CHECKPOINT_SCOPE)
                .and_then(|rest| rest.strip_prefix(':')),
            _ => None,
        };
        let Some(path) = path else {
            return Vec::new();
        };
        let mut names = vec![
            note_id(&self.source_id, NoteKey::Path(path)).into(),
            NodeName::Upstream(ENTITY_KIND_NOTE, path.to_string()),
        ];
        names.extend(folders::above_file(path, &|p| {
            folder_id(&self.source_id, p)
        }));
        names
    }
}
