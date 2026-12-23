//! A folder of notes as nodes: each note in its folder, its headings under
//! it as they nest, and each folder in the one above. A folder has no row
//! of its own, and a note may be known by an `id:` it gives, so the first
//! function writes both where the others can list by them.

use async_trait::async_trait;
use datalib_etl_markdown::ingest::schema_raw::MarkdownFileRow;
use datalib_etl_organize::{
    text, Node, Organize, Output, Reader, Row, Source, Table, Units, FILINGS, NODES,
};

use crate::render::links::Vault;
use crate::render::{ids, note};

static NOTES: Table = Table {
    name: "markdown_files",
    key: "id",
    columns: &[text("text")],
};
/// Each folder a note is in, at every depth.
static IN_FOLDER: Table = Table {
    name: "organize_in_folder",
    key: "id",
    columns: &[text("folder").indexed()],
};
/// The `id:` each note that has one gives.
static GIVEN_IDS: Table = Table {
    name: "organize_given_ids",
    key: "note",
    columns: &[text("given").indexed()],
};

pub fn source(source_id: &str) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![&NOTES],
        functions: vec![
            Box::new(Names),
            Box::new(Folders { source_id: id() }),
            Box::new(Notes { source_id: id() }),
        ],
        shared: vec![&NODES, &FILINGS],
        ..Source::of(source_id)
    }
}

struct Names;

#[async_trait]
impl Organize for Names {
    fn name(&self) -> &'static str {
        "names"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&NOTES)]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&IN_FOLDER, &GIVEN_IDS]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&NOTES, unit).await? else {
            return Ok(Output::default());
        };
        let folders = datalib_etl_files::folders::above([unit]);
        let mut out: Vec<Row> = folders
            .into_iter()
            .map(|f| IN_FOLDER.row(format!("{f}//{unit}")).set("folder", f))
            .collect();
        let given = ids::of_note(row.get("text").unwrap_or_default()).note;
        out.extend(given.map(|id| GIVEN_IDS.row(unit).set("given", id)));
        Ok(Output::rows(out))
    }
}

struct Folders {
    source_id: String,
}

#[async_trait]
impl Organize for Folders {
    fn name(&self) -> &'static str {
        "folder"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&IN_FOLDER, "folder")]
    }
    async fn build(&self, unit: &str, _: &Reader) -> anyhow::Result<Output> {
        let id = |p: &str| note::folder_id(&self.source_id, p);
        let nodes = datalib_etl_render::folders::nodes(&self.source_id, &[unit.to_string()], &id);
        Ok(Output::rows(nodes.iter().map(|n| Node::of(n).row())))
    }
}

struct Notes {
    source_id: String,
}

#[async_trait]
impl Organize for Notes {
    fn name(&self) -> &'static str {
        "note"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&NOTES)]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&NOTES, unit).await? else {
            return Ok(Output::default());
        };
        let text = row.get("text").unwrap_or_default().to_string();
        let own = ids::of_note(&text);
        // The first note by path to give an id is the one known by it.
        let mut ids = Vec::new();
        if let Some(given) = own.note.clone() {
            for other in read.list(&GIVEN_IDS, "given", &given).await? {
                let note = ids::NoteIds {
                    note: Some(given.clone()),
                    ..Default::default()
                };
                ids.push((other.key().to_string(), note));
            }
        }
        ids.retain(|(path, _)| path != unit);
        ids.push((unit.to_string(), own));
        let vault = Vault::new(&self.source_id, "", [unit], []).with_ids(ids);
        let file = MarkdownFileRow {
            id: unit.to_string(),
            blake3: String::new(),
            size_bytes: 0,
            modified_at: None,
            text,
        };
        let drawn = note::render_note(&self.source_id, &file, None, &vault);
        Ok(Output::rows(drawn.rows.iter().map(|r| {
            Node {
                is_document: r.is_document,
                raw: Some((NOTES.name, unit.to_string())),
                ..Node::of(&datalib_schema::data_nodes::DataNodeRow::of_row(r))
            }
            .row()
        })))
    }
}
