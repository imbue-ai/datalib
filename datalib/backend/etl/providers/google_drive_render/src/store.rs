//! What a render reads from the `google_drive` raw store at its pin: the
//! listing entries, each file's newest capture and its parts, the
//! comments, and the folders, shared drives and file parents, all small
//! enough to read whole. A Doc's native JSON and its images are read one
//! file at a time, as it renders.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read as _;

use anyhow::{Context, Result};
use datalib_etl_contact_common::Account;
use datalib_etl_google_drive::ingest::api::FOLDER_MIME;
use datalib_etl_google_drive::ingest::schema_raw::{
    native_part, CAPTURES, CAPTURE_PARTS, COMMENTS, DRIVES, FILES, FILE_PARENTS, FOLDERS,
};
use datalib_etl_google_drive::ingest::RawDb;
use datalib_etl_render::inputs::{changed_rows, RawRange};
use datalib_handle::Handle;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Severity, Stage};
use serde_json::Value;
use sqlx::Row as _;

use crate::tree::{places_of, Folder, Places};
use datalib_sql::{sql, sql_id, Sql};

pub const DOC_MIME: &str = "application/vnd.google-apps.document";

/// Every table a file's document reads by its key; the forward scan
/// diffs each. Every key in them is the file id, or starts with it and
/// `#`.
const TABLES: [&str; 5] = [FILES, CAPTURES, CAPTURE_PARTS, COMMENTS, FILE_PARENTS];

/// A file's newest capture and the parts it holds bytes for or not.
#[derive(Debug, Clone)]
pub struct Capture {
    pub id: String,
    /// `(part row id, part name, blake3)`.
    pub parts: Vec<(String, String, Option<String>)>,
}

/// The table name in the scope of the one problem row about files that
/// are not Docs (`unrendered_files:all`). No raw table has this name.
pub const NOT_DOCS: &str = "unrendered_files";

#[derive(Debug, Default)]
pub struct Listing {
    /// Every Doc the store holds a listing entry for, by file id.
    pub docs: HashMap<String, Value>,
    pub captures: HashMap<String, Capture>,
    /// Each file's comments, as `(raw key, payload)`.
    pub comments: HashMap<String, Vec<(String, Value)>>,
    /// Every other file this run looked at: a Sheet, a deck, a listing
    /// entry with no payload. None of them is a document.
    pub others: Vec<String>,
    /// How many files of each kind the store lists that no page shows, in
    /// scope or not, by the last word of the MIME type.
    pub not_docs: BTreeMap<String, usize>,
    /// Every file id the store has a `files` row for, in scope or not.
    pub listed: HashSet<String>,
    /// The files to render; `None` renders every Doc.
    pub render: Option<HashSet<String>>,
    pub places: Places,
    /// Every Doc that renders, in scope or not, with the parents its
    /// listing entry names: what the folders a Doc is in are worked out
    /// from.
    pub rendered_docs: BTreeMap<String, Vec<String>>,
    /// The signed-in account, as any listed file names it: the one with
    /// the smallest address, should two files disagree.
    pub account: Option<Account>,
}

impl Listing {
    /// The one row saying what is stored and not searchable: every Sheet and
    /// deck of a Drive would otherwise be one row each.
    pub fn not_docs_row(&self, source_id: &str, render_version: u32) -> Option<ProblemRow> {
        if self.not_docs.is_empty() {
            return None;
        }
        let kinds: Vec<String> = self
            .not_docs
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect();
        Some(ProblemRow::new(
            source_id,
            Stage::Render,
            Scope::Entity(&format!("{NOT_DOCS}:all")),
            None,
            Outcome::Dropped,
            Problem::explained(
                Reason::DeliberateLoss,
                None,
                &format!("Not Google Docs, so not searchable: {}", kinds.join(", ")),
            )
            .severity(Severity::Info),
            Some(render_version),
        ))
    }

    fn renders(&self, file: &str) -> bool {
        self.render.as_ref().is_none_or(|r| r.contains(file))
    }
}

/// The account, where a file's listing entry names it: an owner, the
/// last editor or whoever shared it, marked `me`.
pub fn account_of(entry: &Value) -> Option<Account> {
    let owners = entry.get("owners").and_then(Value::as_array);
    owners
        .into_iter()
        .flatten()
        .chain(entry.get("lastModifyingUser"))
        .chain(entry.get("sharingUser"))
        .filter(|u| u.get("me").and_then(Value::as_bool) == Some(true))
        .find_map(|me| {
            Some(Account {
                handle: Handle::email(me.get("emailAddress").and_then(Value::as_str)?)?,
                name: me
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
}

/// The file a raw key belongs to: every key is `{file}` or `{file}#…`.
pub fn file_of(key: &str) -> &str {
    key.split_once('#').map_or(key, |(file, _)| file)
}

pub async fn load(db: &RawDb, range: RawRange<'_>) -> Result<Listing> {
    let pin = db.pin().expect("open_reader returns a pinned handle");
    let changed = changed_rows(db.pool(), range, pin, &TABLES).await?;
    let forward = changed.map(|by_table| {
        by_table
            .values()
            .flatten()
            .map(|key| file_of(key).to_string())
            .collect::<HashSet<String>>()
    });
    let mut out = Listing {
        render: range.narrow(forward.as_ref()),
        ..Listing::default()
    };
    let mut doc_parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in sql!(
        "google_drive_render.list_files",
        "SELECT id, json(payload) AS payload FROM files"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("read files")?
    {
        let id: String = row.try_get("id")?;
        out.listed.insert(id.clone());
        let entry = row
            .try_get::<Option<String>, _>("payload")?
            .and_then(|p| serde_json::from_str::<Value>(&p).ok());
        if let Some(found) = entry.as_ref().and_then(account_of) {
            if out
                .account
                .as_ref()
                .is_none_or(|a| found.handle.as_str() < a.handle.as_str())
            {
                out.account = Some(found);
            }
        }
        let mime = entry
            .as_ref()
            .and_then(|e| e.get("mimeType"))
            .and_then(Value::as_str);
        if mime == Some(DOC_MIME) {
            let parents = entry.as_ref().map(crate::tree::parents).unwrap_or_default();
            doc_parents.insert(id.clone(), parents);
        }
        if mime != Some(DOC_MIME) && mime != Some(FOLDER_MIME) {
            let kind = mime
                .unwrap_or("unknown")
                .rsplit('.')
                .next()
                .unwrap_or("unknown");
            *out.not_docs.entry(kind.to_string()).or_default() += 1;
        }
        if !out.renders(&id) {
            continue;
        }
        match entry {
            Some(e) if e.get("mimeType").and_then(Value::as_str) == Some(DOC_MIME) => {
                out.docs.insert(id, e);
            }
            _ => out.others.push(id),
        }
    }

    let mut newest: HashMap<String, (i64, String)> = HashMap::new();
    for row in sql!(
        "google_drive_render.list_captures",
        "SELECT id, file_id, version FROM captures"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("read captures")?
    {
        let file: String = row.try_get("file_id")?;
        if let Some(parents) = doc_parents.remove(&file) {
            out.rendered_docs.insert(file.clone(), parents);
        }
        if !out.docs.contains_key(&file) {
            continue;
        }
        let id: String = row.try_get("id")?;
        let version: String = row.try_get("version")?;
        let version: i64 = version.parse().unwrap_or(i64::MIN);
        let slot = newest.entry(file).or_insert((version, id.clone()));
        if (version, &id) > (slot.0, &slot.1) {
            *slot = (version, id);
        }
    }
    let wanted: HashSet<String> = newest.values().map(|(_, id)| id.clone()).collect();
    let mut parts: HashMap<String, Vec<(String, String, Option<String>)>> = HashMap::new();
    for row in sql!(
        "google_drive_render.list_capture_parts",
        "SELECT id, capture_id, part, blake3 FROM capture_parts"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("read capture_parts")?
    {
        let capture: String = row.try_get("capture_id")?;
        if !wanted.contains(&capture) {
            continue;
        }
        parts.entry(capture).or_default().push((
            row.try_get("id")?,
            row.try_get("part")?,
            row.try_get("blake3")?,
        ));
    }
    for (file, (_, id)) in newest {
        let parts = parts.remove(&id).unwrap_or_default();
        out.captures.insert(file, Capture { id, parts });
    }

    for row in sql!(
        "google_drive_render.list_comments",
        "SELECT id, file_id, json(payload) AS payload FROM comments"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("read comments")?
    {
        let file: String = row.try_get("file_id")?;
        if !out.docs.contains_key(&file) {
            continue;
        }
        let id: String = row.try_get("id")?;
        let payload: Option<String> = row.try_get("payload")?;
        let Some(payload) = payload else { continue };
        let comment: Value = serde_json::from_str(&payload)
            .with_context(|| format!("comments row {id} is not JSON"))?;
        out.comments.entry(file).or_default().push((id, comment));
    }
    out.places = places(db).await?;
    Ok(out)
}

/// Every folder, shared drive and file's parents, read whole: one rename
/// moves every Doc under it.
async fn places(db: &RawDb) -> Result<Places> {
    let mut out = Places::default();
    for (table, sql) in [
        (FOLDERS, "SELECT id, json(payload) AS payload FROM folders"),
        (DRIVES, "SELECT id, json(payload) AS payload FROM drives"),
        (
            FILE_PARENTS,
            "SELECT id, json(payload) AS payload FROM file_parents",
        ),
    ] {
        for row in Sql::dynamic(
            sql_id!("google_drive_render.list_folders_drives_and_parents"),
            sql,
        )
        .query()
        .fetch_all(db.pool())
        .await
        .with_context(|| format!("read {table}"))?
        {
            let id: String = row.try_get("id")?;
            let payload: Option<String> = row.try_get("payload")?;
            let entry: Value = match payload {
                Some(p) => serde_json::from_str(&p)
                    .with_context(|| format!("{table} row {id} is not JSON"))?,
                None => Value::Null,
            };
            match table {
                FOLDERS => {
                    out.folders.insert(id, Folder::of(&entry));
                }
                DRIVES => {
                    if let Some(name) = entry.get("name").and_then(Value::as_str) {
                        out.drives.insert(id, name.to_string());
                    }
                }
                _ => {
                    out.file_parents.insert(id, places_of(&entry));
                }
            }
        }
    }
    Ok(out)
}

/// One capture's native JSON, unpacked, or what keeps it from being
/// read. The outer error is a failed read of the store; the inner one is
/// a problem to put on the Doc's document (its blob missing or
/// unreadable).
pub async fn native(
    db: &RawDb,
    file_id: &str,
    capture: &Capture,
) -> Result<Result<Value, Problem>> {
    let missing = |why: String| Ok(Err(Problem::field("native", Reason::BlobMissing, &why)));
    let part_native = native_part(file_id);
    let Some((_, _, blake3)) = capture
        .parts
        .iter()
        .find(|(_, part, _)| *part == part_native)
    else {
        return missing(format!("capture {} has no native part", capture.id));
    };
    let Some(blake3) = blake3.as_deref() else {
        return missing(format!("capture {} stored no native bytes", capture.id));
    };
    let Some(object) = db.cas().get(blake3).await? else {
        return missing(format!("the blob store has lost {blake3}"));
    };
    let unreadable = |why: String| Problem::field("native", Reason::Undeserializable, &why);
    let mut json = Vec::new();
    if let Err(e) = flate2::read::GzDecoder::new(&object.bytes[..]).read_to_end(&mut json) {
        return Ok(Err(unreadable(format!("{blake3} is not gzip: {e}"))));
    }
    Ok(serde_json::from_slice(&json).map_err(|e| unreadable(format!("{blake3} is not JSON: {e}"))))
}
