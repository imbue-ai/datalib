//! The `markdown` render side: each stored note as one document — its
//! path in the front matter, its properties shown as they were written,
//! and its text as its author wrote it, its links pointed at what they
//! name in the library.

pub mod headings;
pub mod ids;
pub mod links;
pub mod markers;
pub mod note;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;

use datalib_etl::doltlite_raw::{changed_keys, RowChange};
use datalib_etl_markdown::ingest::schema_raw::{
    MarkdownFileRow, MARKDOWN_ATTACHMENTS, MARKDOWN_FILES, MARKDOWN_SCAN_META,
};
use datalib_etl_markdown::ingest::{db_path_for, RawDb};
use datalib_etl_render::inputs::{Input, RawRange};

use links::Vault;

/// v1: one document per note.
/// v2: links inside a note point at the note's page or the image's key;
/// the `file://` link is on the grid row only; each heading starts a
/// section a link can name.
/// v3: a note under a folder named from the library's root links its file
/// as `datalib:file/<path>`.
/// v4: a note carries the images its links name (`row_images`).
/// v5: each folder a note is in is a node, and a note sits in its folder.
/// v6: each heading's section is a row in its note, and a link names a
/// note or a heading by its `datalib:node/…` name.
/// v7: a heading's `date::` and `[place](geo:…)` lines give
/// its row a date and a place.
/// v8: a heading's row sits under the nearest heading above it of a
/// higher level, not under its note, and keeps no `modified_at`; its
/// `date::` line is drawn as a date chip; a `#` heading that repeats the
/// note's title is not drawn.
/// v9: a note's `id:`, and a heading's `{#id}` or `^id`, key its row in
/// place of its path or its text, and a link finds them by their ids;
/// the id is not drawn.
pub const RENDER_VERSION: u32 = 9;

/// The render unit every folder is emitted under. It reads the notes'
/// paths whole, so a note added, moved or removed anywhere names it.
pub const FOLDERS_RENDER_UNIT: &str = "folders";
pub const FOLDERS_READ: &[&str] = &[MARKDOWN_FILES];

/// The notes at one commit, and which of them this run renders.
#[derive(Debug, Default)]
pub struct Loaded {
    /// The notes to render, in path order.
    pub notes: Vec<MarkdownFileRow>,
    /// The `markdown_scan_meta` row: its id, and the folder the notes'
    /// paths are under.
    pub scan: Option<(String, PathBuf)>,
    /// Paths this run was asked to render that no note holds any more:
    /// each goes to `declare_empty`, so its document is deleted.
    pub gone: Vec<String>,
    /// The commit read.
    pub head: Option<String>,
    /// Every note and image the commit holds, which a link resolves
    /// against.
    pub vault: Vault,
    /// The path of every note the commit holds, whatever this run renders.
    pub note_paths: Vec<String>,
}

/// One open of the store for the whole pass. `None` means the store
/// could not be read, which is not the same as a folder with no notes.
pub async fn load(raw_dir: &Path, source_id: &str, range: RawRange<'_>) -> Result<Option<Loaded>> {
    let db_path = db_path_for(raw_dir);
    if !db_path.exists() {
        return Ok(None);
    }
    let Some(db) = RawDb::open_reader(&db_path, range.pin).await? else {
        return Ok(None);
    };
    let blob_step = datalib_etl::blob_cas::step_of_store(&db_path);
    let loaded = read(&db, source_id, &blob_step, range).await;
    // Closed before returning, on the error path too: the next open of
    // this store is a second connection until this one is gone.
    db.close().await;
    loaded.map(Some)
}

async fn read(db: &RawDb, source_id: &str, blob_step: &str, range: RawRange<'_>) -> Result<Loaded> {
    let pin = db.pin().expect("open_reader returns a pinned handle");
    let (note_paths, image_paths) = db.paths().await?;
    let given = db
        .notes_with_ids()
        .await?
        .into_iter()
        .filter_map(|(path, text)| {
            let ids = ids::of_note(&text);
            (ids != ids::NoteIds::default()).then_some((path, ids))
        });
    let vault = Vault::new(
        source_id,
        blob_step,
        note_paths.iter().map(String::as_str),
        image_paths
            .iter()
            .map(|(path, blake3)| (path.as_str(), blake3.as_deref())),
    )
    .with_ids(given);
    // A render unit is a note's path, which is its row's key: the notes whose
    // rows changed, the notes whose links a file that came or went may now
    // resolve to, and the ones the render driver found stale (a new scan
    // root makes every note stale, since every note read its row).
    let forward = match range.cursor {
        Some(from) => changes(db, from, pin.commit()).await?,
        None => None,
    };
    let forward = match (forward, range.cursor) {
        (Some(by_table), Some(from)) => {
            let mut keys = forward_keys(db, by_table).await?;
            keys.extend(linking_to_changed_ids(db, from, pin.commit(), &vault).await?);
            Some(keys)
        }
        _ => None,
    };
    let render = range.narrow(forward.as_ref());
    let notes = db.notes(render.as_ref()).await?;
    let held: HashSet<&str> = notes.iter().map(|n| n.id.as_str()).collect();
    let mut gone: Vec<String> = render
        .iter()
        .flatten()
        .filter(|key| !held.contains(key.as_str()))
        .cloned()
        .collect();
    gone.sort();
    Ok(Loaded {
        scan: db.scan_root().await?,
        notes,
        gone,
        head: Some(pin.commit().to_string()),
        vault,
        note_paths,
    })
}

/// What happened to each row of the notes and images since `from`, or
/// `None` when the store cannot say (everything renders).
async fn changes(
    db: &RawDb,
    from: &str,
    to: &str,
) -> Result<Option<HashMap<&'static str, Vec<(String, RowChange)>>>> {
    let mut out = HashMap::new();
    for table in [MARKDOWN_FILES, MARKDOWN_ATTACHMENTS] {
        match changed_keys(db.pool(), table, from, to).await {
            Ok(keys) => {
                out.insert(table, keys.into_iter().map(|k| (k.key, k.change)).collect());
            }
            Err(e) => {
                tracing::warn!(
                    table,
                    from,
                    error = %format!("{e:#}"),
                    "the cursor cannot be diffed; rendering everything"
                );
                return Ok(None);
            }
        }
    }
    Ok(Some(out))
}

/// The notes whose rows changed, and every note whose text holds the name
/// of a note or image that was added, removed or changed: a link to that
/// name may now resolve to another file, or to one where it found none,
/// and a note carries each image it names by its bytes' BLAKE3.
async fn forward_keys(
    db: &RawDb,
    by_table: HashMap<&'static str, Vec<(String, RowChange)>>,
) -> Result<HashSet<String>> {
    let mut forward = HashSet::new();
    let mut names = Vec::new();
    let mut modified_images = Vec::new();
    for (table, keys) in by_table {
        for (key, change) in keys {
            let modified = matches!(change, RowChange::Modified);
            if !modified {
                names.extend(link_spellings(name_in_key(&key)));
            }
            if table == MARKDOWN_FILES {
                forward.insert(key);
            } else if modified {
                modified_images.push(key);
            }
        }
    }
    for row in db.attachments(&modified_images).await? {
        names.extend(link_spellings(name_in_key(&row.id)));
        names.extend(link_spellings(name_in_key(&row.name)));
    }
    names.sort();
    names.dedup();
    forward.extend(db.notes_mentioning(&names).await?);
    Ok(forward)
}

/// The notes a link in may now resolve elsewhere because a note's ids
/// changed between `from` and `to`: every note whose text holds its
/// name, and every note that gives an `id:` it gave or gives, which may
/// have become or stopped being the note that id is the id of, with the
/// notes that hold their names.
async fn linking_to_changed_ids(
    db: &RawDb,
    from: &str,
    to: &str,
    vault: &Vault,
) -> Result<HashSet<String>> {
    let mut forward = HashSet::new();
    let mut names = Vec::new();
    for (path, before, after) in db.id_changes(from, to).await? {
        let before = ids::of_note(before.as_deref().unwrap_or(""));
        let after = ids::of_note(after.as_deref().unwrap_or(""));
        if before.linked_by() == after.linked_by() {
            continue;
        }
        names.extend(link_spellings(name_in_key(&path)));
        for given in [&before.note, &after.note].into_iter().flatten() {
            for other in vault.giving(given) {
                forward.insert(other.to_string());
                names.extend(link_spellings(name_in_key(other)));
            }
        }
    }
    names.sort();
    names.dedup();
    forward.extend(db.notes_mentioning(&names).await?);
    Ok(forward)
}

/// The file name a key ends in: a note's key is its path, an image's
/// `<folder>#<path>`.
fn name_in_key(key: &str) -> &str {
    let last = key.rsplit('/').next().unwrap_or(key);
    last.strip_prefix('#').unwrap_or(last)
}

/// How a link may spell the file named `name`, ASCII-lowercased: its name
/// without its extension, as written and with its spaces as `%20`.
fn link_spellings(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map_or(lower.as_str(), |(stem, _)| stem);
    if stem.is_empty() {
        return Vec::new();
    }
    let mut out = vec![stem.to_string()];
    if stem.contains(' ') {
        out.push(stem.replace(' ', "%20"));
    }
    out
}

/// What one note's document reads: its row, and the scan row its link
/// is rooted at.
pub fn inputs_of(note: &MarkdownFileRow, scan_id: Option<&str>) -> Vec<Input> {
    let mut inputs = vec![Input::new(MARKDOWN_FILES, &note.id)];
    if let Some(id) = scan_id {
        inputs.push(Input::new(MARKDOWN_SCAN_META, id));
    }
    inputs
}
