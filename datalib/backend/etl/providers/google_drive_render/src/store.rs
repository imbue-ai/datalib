//! What a render reads from the `google_drive` raw store at its pin.
//! Every run reads each file's id, MIME type and parents (not its
//! payload), which files have a capture, the account, and the folders,
//! shared drives and file parents. The Docs and Sheets it renders it reads
//! a page at a time ([`load_page`]): their listing entries, newest
//! captures, parts and comments, each by key. A file's native JSON and its
//! images are read one file at a time, as it renders.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read as _;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw as dr;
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

use crate::render::Rendered;
use crate::tree::{places_of, Folder, Places};
use datalib_sql::{sql, sql_id, Sql};

pub const DOC_MIME: &str = "application/vnd.google-apps.document";
pub const SHEET_MIME: &str = "application/vnd.google-apps.spreadsheet";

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
/// do not render (`unrendered_files:all`). No raw table has this name.
pub const UNRENDERED: &str = "unrendered_files";

#[derive(Debug, Default)]
pub struct Listing {
    /// The Docs and Sheets to render that have a capture, in id order.
    pub documents: Vec<String>,
    /// Every other file this run looked at: a deck, a listing entry with
    /// no payload, a Doc or Sheet not captured yet. None of them is a
    /// document.
    pub others: Vec<String>,
    /// How many files of each kind the store lists that do not render, in
    /// scope or not, by the last word of the MIME type.
    pub unrendered: BTreeMap<String, usize>,
    /// Every file id the store has a `files` row for, in scope or not.
    pub listed: HashSet<String>,
    /// The files to render; `None` renders every Doc and Sheet.
    pub render: Option<HashSet<String>>,
    pub places: Places,
    /// Every Doc and Sheet that renders, in scope or not, with the
    /// parents its listing entry names: what the folders a file is in are
    /// worked out from.
    pub all_documents: BTreeMap<String, Vec<String>>,
}

/// What a page of Docs and Sheets reads, by file id.
#[derive(Debug, Default)]
pub struct FilePage {
    pub entries: HashMap<String, Value>,
    pub captures: HashMap<String, Capture>,
    /// Each file's comments, as `(raw key, payload)`.
    pub comments: HashMap<String, Vec<(String, Value)>>,
}

impl Listing {
    /// The one row saying what is stored and not searchable: every deck
    /// of a Drive would otherwise be one row each.
    pub fn unrendered_row(&self, source_id: &str, render_version: u32) -> Option<ProblemRow> {
        if self.unrendered.is_empty() {
            return None;
        }
        let kinds: Vec<String> = self
            .unrendered
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect();
        Some(ProblemRow::new(
            source_id,
            Stage::Render,
            Scope::Entity(&format!("{UNRENDERED}:all")),
            None,
            Outcome::Dropped,
            Problem::explained(
                Reason::DeliberateLoss,
                None,
                &format!(
                    "Not Google Docs or Sheets, so not searchable: {}",
                    kinds.join(", ")
                ),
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
        .find_map(account_of_me)
}

fn account_of_me(me: &Value) -> Option<Account> {
    Some(Account {
        handle: Handle::email(me.get("emailAddress").and_then(Value::as_str)?)?,
        name: me
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_string),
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
    let captured: HashSet<String> = sql!(
        "google_drive_render.list_captured_files",
        "SELECT DISTINCT file_id FROM captures INDEXED BY captures_by_file"
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .context("read which files have a capture")?
    .into_iter()
    .collect();
    for row in sql!(
        "google_drive_render.list_files_kinds",
        "SELECT id, json_extract(payload, '$.mimeType') AS mime, \
                json_extract(payload, '$.parents') AS parents \
           FROM files ORDER BY id"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("read files")?
    {
        let id: String = row.try_get("id")?;
        let mime: Option<String> = row.try_get("mime")?;
        let parents: Option<String> = row.try_get("parents")?;
        out.listed.insert(id.clone());
        let renders = Rendered::of_mime(mime.as_deref()).is_some();
        if renders && captured.contains(&id) {
            let parents = parents
                .and_then(|p| serde_json::from_str::<Vec<Value>>(&p).ok())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect();
            out.all_documents.insert(id.clone(), parents);
        }
        if !renders && mime.as_deref() != Some(FOLDER_MIME) {
            let kind = mime
                .as_deref()
                .unwrap_or("unknown")
                .rsplit('.')
                .next()
                .unwrap_or("unknown");
            *out.unrendered.entry(kind.to_string()).or_default() += 1;
        }
        if !out.renders(&id) {
            continue;
        }
        if renders && captured.contains(&id) {
            out.documents.push(id);
        } else {
            out.others.push(id);
        }
    }
    out.places = places(db).await?;
    Ok(out)
}

/// The signed-in account, as any listed file names it: the one with the
/// smallest address, should two files disagree. Each file's own choice
/// is its first owner marked `me`, then its last editor, then whoever
/// shared it.
pub async fn account(db: &RawDb) -> Result<Option<Account>> {
    let rows: Vec<(String, String)> = sql!(
        "google_drive_render.list_users_marked_me",
        "SELECT file, me FROM ( \
             SELECT f.id AS file, 0 AS place, CAST(u.key AS INTEGER) AS pos, json(u.value) AS me \
               FROM files f, json_each(f.payload, '$.owners') u \
              WHERE json_extract(u.value, '$.me') = 1 \
             UNION ALL \
             SELECT id, 1, 0, json(json_extract(payload, '$.lastModifyingUser')) FROM files \
              WHERE json_extract(payload, '$.lastModifyingUser.me') = 1 \
             UNION ALL \
             SELECT id, 2, 0, json(json_extract(payload, '$.sharingUser')) FROM files \
              WHERE json_extract(payload, '$.sharingUser.me') = 1) \
          ORDER BY file, place, pos"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("read the users files mark as me")?;
    let mut out: Option<Account> = None;
    let mut decided: Option<&str> = None;
    for (file, me) in &rows {
        if decided == Some(file.as_str()) {
            continue;
        }
        let Some(found) = serde_json::from_str::<Value>(me)
            .ok()
            .as_ref()
            .and_then(account_of_me)
        else {
            continue;
        };
        decided = Some(file);
        if out
            .as_ref()
            .is_none_or(|a| found.handle.as_str() < a.handle.as_str())
        {
            out = Some(found);
        }
    }
    Ok(out)
}

/// Each of `files`' listing entry, newest capture with its parts, and
/// comments, read by key: every key in those tables starts with the file
/// id, or the capture id, and `#`.
pub async fn load_page(db: &RawDb, files: &[String]) -> Result<FilePage> {
    let mut out = FilePage {
        entries: dr::load_payloads_with_id_in(db.pool(), FILES, files)
            .await?
            .into_iter()
            .collect(),
        ..FilePage::default()
    };
    let mut newest: HashMap<String, (i64, String)> = HashMap::new();
    for row in sql!(
        "google_drive_render.list_captures_of_files",
        "SELECT id, file_id, version FROM captures INDEXED BY captures_by_file \
          WHERE file_id IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(serde_json::to_string(files)?)
    .fetch_all(db.pool())
    .await
    .context("read a page's captures")?
    {
        let file: String = row.try_get("file_id")?;
        let id: String = row.try_get("id")?;
        let version: String = row.try_get("version")?;
        let version: i64 = version.parse().unwrap_or(i64::MIN);
        let slot = newest.entry(file).or_insert((version, id.clone()));
        if (version, &id) > (slot.0, &slot.1) {
            *slot = (version, id);
        }
    }
    let wanted: Vec<&String> = newest.values().map(|(_, id)| id).collect();
    let mut parts: HashMap<String, Vec<(String, String, Option<String>)>> = HashMap::new();
    // `CROSS JOIN` keeps the captures the outer loop, each a range of
    // `capture_parts`' key.
    for row in sql!(
        "google_drive_render.list_parts_of_captures",
        "SELECT p.id, p.owner_id, p.name, p.blake3 \
           FROM json_each(?1) c CROSS JOIN capture_parts p \
             ON p.id > c.value || '#' AND p.id < c.value || '$' \
          ORDER BY p.id"
    )
    .query()
    .bind(serde_json::to_string(&wanted)?)
    .fetch_all(db.pool())
    .await
    .context("read a page's capture_parts")?
    {
        let capture: String = row.try_get("owner_id")?;
        parts.entry(capture).or_default().push((
            row.try_get("id")?,
            row.try_get("name")?,
            row.try_get("blake3")?,
        ));
    }
    for (file, (_, id)) in newest {
        let parts = parts.remove(&id).unwrap_or_default();
        out.captures.insert(file, Capture { id, parts });
    }
    for (id, comment) in dr::load_payloads_under(db.pool(), COMMENTS, files).await? {
        out.comments
            .entry(file_of(&id).to_string())
            .or_default()
            .push((id, comment));
    }
    Ok(out)
}

/// Every folder, shared drive and file's parents, read whole: one rename
/// moves every file under it.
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
/// a problem to put on the file's document (its blob missing or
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
