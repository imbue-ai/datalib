//! A Google Drive's rows as nodes: each Doc, Sheet and deck as a document,
//! and each comment thread, folder and shared drive built alone.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_blob_store::ref_address;
use datalib_etl_contact_common::{account_directory, directory_parts, Account, AccountIds};
use datalib_etl_google_drive::ingest::schema_raw::{
    image_pointer, native_part, CAPTURES, CAPTURE_PARTS, COMMENTS, DATA_TABLES, DRIVES, FILES,
    FILES_BY_ACCOUNT, FILE_PARENTS, FOLDERS,
};
use datalib_etl_organize::{
    json, text, value, Column, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, Reason, Severity};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::comments::Thread;
use crate::ids;
use crate::render::{self, Page, Rendered, RENDER_VERSION, SOURCE_LABEL};

const PAYLOAD: &[Column] = &[json("payload")];

const fn record(name: &'static str, columns: &'static [Column]) -> Table {
    Table {
        name,
        key: "id",
        columns,
    }
}

/// Every table but [`FOLDER`] and [`DRIVE`] is keyed by the file's id,
/// alone or before a `#`.
static FILE: Table = record(FILES, &[json("payload"), value(&FILES_BY_ACCOUNT)]);
static CAPTURE: Table = record(CAPTURES, &[text("file_id"), text("version")]);
static PART: Table = record(
    CAPTURE_PARTS,
    &[text("owner_id"), text("name"), text("blake3")],
);
static COMMENT: Table = record(COMMENTS, &[text("file_id"), json("payload")]);
static FOLDER: Table = record(FOLDERS, PAYLOAD);
static DRIVE: Table = record(DRIVES, PAYLOAD);
/// The folders each file is in now; its own row has those it was in when
/// it was captured.
static PARENTS: Table = record(FILE_PARENTS, PAYLOAD);

/// Every folder and shared drive a document is in, at any depth. One that
/// holds none is no node: Drive keeps listing nothing for a folder that was
/// deleted, whose row stays.
static ABOVE: Table = Table {
    name: "organize_above",
    // The file's id, `#` and the folder's.
    key: "id",
    columns: &[text("folder_id").indexed()],
};

/// Each way the files spell the account.
static ACCOUNT: Table = Table {
    name: "organize_account",
    // Its address, a space, and its name.
    key: "id",
    columns: &[text("handle"), text("name")],
};

static FUNCTIONS: &[Function] = &[
    Function::new("account", Units::Values(&FILE, FILES_BY_ACCOUNT.name)).writes(&ACCOUNT),
    Function::new("above", Units::Rows(&FILE)).writes(&ABOVE),
    Function::new("folder", Units::Values(&ABOVE, "folder_id")),
    // A document with its headings or slides, all from the one file its
    // content is in.
    Function::new("file", Units::Rows(&FILE)),
    Function::new("thread", Units::Rows(&COMMENT)),
    // The account's card, and the place it is in.
    Function::new("card", Units::One("card")),
];

pub struct GoogleDrive {
    pub source_id: String,
    /// The step whose blob store holds the captures.
    pub files_in: String,
}

#[async_trait]
impl Source for GoogleDrive {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&FILE, &CAPTURE, &PART, &COMMENT, &FOLDER, &DRIVE, &PARENTS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "account" => account(unit),
            "above" => above(unit, read).await,
            "folder" => self.folder(unit, read).await,
            "file" => self.file(unit, read).await,
            "thread" => self.thread(unit, read).await,
            "card" => self.card(read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, id: &str) -> Vec<NodeName> {
        let file = id.split('#').next().unwrap_or(id);
        match table {
            FOLDERS => vec![ids::folder(&self.source_id, id).into()],
            DRIVES => vec![ids::drive(&self.source_id, id).into()],
            t if DATA_TABLES.contains(&t) => vec![ids::file(&self.source_id, file).into()],
            _ => Vec::new(),
        }
    }
}

async fn payload(table: &'static Table, id: &str, read: &Reader) -> anyhow::Result<Option<Value>> {
    let row = read.get(table, id).await?;
    Ok(row.and_then(|row| read.json(&row, "payload")))
}

/// A file that is a document: one of a kind that is read, with a capture.
struct Shown {
    row: Row,
    entry: Value,
    kind: Rendered,
    /// Its newest capture's id.
    capture: String,
}

async fn shown(file: &str, read: &Reader) -> anyhow::Result<Option<Shown>> {
    let Some(row) = read.get(&FILE, file).await? else {
        return Ok(None);
    };
    let Some(entry) = read.json(&row, "payload") else {
        return Ok(None);
    };
    let mime = entry.get("mimeType").and_then(Value::as_str);
    let Some(kind) = Rendered::of_mime(mime) else {
        let why = format!("Not a Google Doc, Sheet or Slides deck, so not searchable: {mime:?}");
        let what = Problem::explained(Reason::DeliberateLoss, None, &why);
        read.report_row(&FILE, file, Severity::Warning, what);
        return Ok(None);
    };
    let captures = read.list(&CAPTURE, "file_id", file).await?;
    let version = |c: &Row| c.get("version").and_then(|v| v.parse::<i64>().ok());
    let newest = captures.iter().max_by_key(|c| (version(c), c.key()));
    Ok(newest.map(|capture| Shown {
        capture: capture.key().to_string(),
        row,
        entry,
        kind,
    }))
}

/// The folders `file` is in: its own, then those of each shortcut to it.
async fn folders_of(file: &str, entry: &Value, read: &Reader) -> anyhow::Result<Vec<String>> {
    let Some(now) = payload(&PARENTS, file, read).await? else {
        return Ok(parents(entry));
    };
    let mut out = parents(&now);
    let shortcuts = now.get("shortcuts").and_then(Value::as_array);
    for folder in shortcuts.into_iter().flatten().flat_map(parents) {
        if !out.contains(&folder) {
            out.push(folder);
        }
    }
    Ok(out)
}

fn parents(entry: &Value) -> Vec<String> {
    let parents = entry.get("parents").and_then(Value::as_array);
    let parents = parents.into_iter().flatten().filter_map(Value::as_str);
    parents.map(String::from).collect()
}

/// The folder or shared drive the folder `id` is in.
async fn folder_above(id: &str, read: &Reader) -> anyhow::Result<Option<String>> {
    let folder = payload(&FOLDER, id, read).await?;
    Ok(folder.and_then(|f| parents(&f).into_iter().next()))
}

async fn above(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let Some(file) = shown(unit, read).await? else {
        return Ok(Output::default());
    };
    let mut above = BTreeSet::new();
    let mut next = folders_of(unit, &file.entry, read).await?;
    while let Some(id) = next.pop() {
        if above.insert(id.clone()) {
            next.extend(folder_above(&id, read).await?);
        }
    }
    let row = |id: String| ABOVE.row(format!("{unit}#{id}")).set("folder_id", id);
    Ok(Output::rows(above.into_iter().map(row)))
}

fn account(unit: &str) -> anyhow::Result<Output> {
    let (address, name) = unit.split_once(' ').context("no space in the unit")?;
    let row = Handle::email(address).map(|handle| {
        let name = Some(name.to_string()).filter(|n| !n.is_empty());
        let row = ACCOUNT.row(unit).set("handle", handle.as_str().to_string());
        row.set("name", name)
    });
    Ok(Output::rows(row))
}

/// The account: the first of them, should two files disagree.
async fn signed_in(read: &Reader) -> anyhow::Result<Option<Account>> {
    let accounts = read.whole(&ACCOUNT).await?;
    let Some(row) = accounts.first() else {
        return Ok(None);
    };
    let handle = row.get("handle").and_then(Handle::rebuild);
    Ok(Some(Account {
        handle: handle.context("an account with no address")?,
        name: row.get("name").map(String::from),
    }))
}

impl GoogleDrive {
    /// The folder or shared drive `id`, at the top. One the store holds
    /// neither as is a folder with no name.
    async fn place(&self, id: &str, read: &Reader) -> anyhow::Result<DataNodeRow> {
        let name = |of: &Value| of.get("name").and_then(Value::as_str).map(String::from);
        let folder = payload(&FOLDER, id, read).await?;
        if folder.is_none() {
            let drive = payload(&DRIVE, id, read).await?;
            if let Some(name) = drive.as_ref().and_then(name) {
                return Ok(render::drive(&self.source_id, id, name));
            }
        }
        let name = folder.as_ref().and_then(name);
        Ok(render::folder(&self.source_id, id, name))
    }

    /// In the folder or shared drive `id`.
    async fn inside(&self, id: Option<&str>, read: &Reader) -> anyhow::Result<Lineage> {
        Ok(match id {
            Some(id) => Lineage::top().below(&self.place(id, read).await?),
            None => Lineage::top(),
        })
    }

    async fn folder(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let above = folder_above(unit, read).await?;
        // One that is in itself, however deep, is at the top.
        let (mut seen, mut next) = (BTreeSet::new(), above.clone());
        while let Some(id) = next.filter(|id| seen.insert(id.clone())) {
            next = folder_above(&id, read).await?;
        }
        let above = above.filter(|_| !seen.contains(unit));
        let at = self.inside(above.as_deref(), read).await?;
        let node = self.place(unit, read).await?.under(&at);
        let node = NodeParts::place(&node, Provider::GoogleDrive, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }

    /// What `file` says, read once for its document and all its threads.
    async fn page(&self, file: &str, read: &Reader) -> anyhow::Result<Option<Arc<Page>>> {
        let Some(shown) = shown(file, read).await? else {
            return Ok(None);
        };
        let capture = &shown.capture;
        let parts = read.list(&PART, "owner_id", capture).await?;
        let mut images = HashMap::new();
        let mut native = Err(format!("capture {capture} has no native part"));
        for part in &parts {
            let name = part.get("name").unwrap_or_default();
            let held = part.get("blake3");
            if name == native_part(file) {
                native = held.ok_or(format!("capture {capture} stored no native bytes"));
            } else if let (Some(pointer), Some(_)) = (image_pointer(name, file), held) {
                let address = ref_address(&self.files_in, CAPTURE_PARTS, name);
                images.insert(pointer.to_string(), address);
            }
        }
        let bytes = match native {
            Ok(blake3) => {
                let bytes = read.bytes(blake3).await?;
                bytes.ok_or(format!("the blob store has lost {blake3}"))
            }
            Err(why) => Err(why),
        };
        let native = match &bytes {
            Ok(bytes) => Ok(bytes.as_slice()),
            Err(why) => Err(why.as_str()),
        };
        let make = || {
            Page::of(
                &self.source_id,
                file,
                shown.kind,
                &shown.entry,
                native,
                &images,
            )
        };
        Ok(Some(read.once(&shown.row, make)))
    }

    async fn file(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(shown) = shown(unit, read).await? else {
            return Ok(Output::default());
        };
        let folders = folders_of(unit, &shown.entry, read).await?;
        let at = self
            .inside(folders.first().map(String::as_str), read)
            .await?;
        let mut filings = Vec::new();
        let uuid = ids::file(&self.source_id, unit).uuid;
        for folder in folders.iter().skip(1) {
            let under = self.place(folder, read).await?.uuid;
            filings.push(FilingRow::new(&uuid, &uuid, &under));
        }
        let comments = read.list(&COMMENT, "file_id", unit).await?;
        let page = self.page(unit, read).await?.context("a file shown")?;
        let quotes = comments.iter().filter_map(|row| {
            let says = read.json(row, "payload")?;
            Some((row.key().to_string(), says))
        });
        let quotes: Vec<(String, Value)> = quotes.collect();
        Ok(Output::nodes(page.parts(&at, filings, &quotes)?))
    }

    async fn thread(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&COMMENT, unit).await?;
        let row = row.context("a unit that is no comment")?;
        let Some(says) = read.json(&row, "payload") else {
            return Ok(Output::default());
        };
        let me = signed_in(read).await?.map(|account| account.handle);
        let file = row.get("file_id").unwrap_or_default();
        let Some(page) = self.page(file, read).await? else {
            return Ok(Output::default());
        };
        let thread = Thread::of(&self.source_id, unit, &says, me.as_ref());
        Ok(Output::nodes(page.thread(&thread)?))
    }

    async fn card(&self, read: &Reader) -> anyhow::Result<Output> {
        let account = signed_in(read).await?;
        let source_id = &self.source_id;
        let (places, cards) = account_directory(account.as_ref(), source_id, |h| AccountIds {
            people: ids::people(source_id).uuid,
            card: ids::user(source_id, h.as_str()).uuid,
        });
        let profile = render::people_profile();
        let nodes = directory_parts(&profile, &places, &cards, source_id)?;
        Ok(Output::nodes(nodes))
    }
}
