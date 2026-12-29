//! What a link inside a note names: another note, one of its headings, or
//! an image, all by their place in the folder. Two functions that read
//! each file alone write what a link can name it by ([`FILES`],
//! [`HEADING_IDS`]), and [`Vault`] is what those hold for one note's links.
//! How a link is resolved is in `TRANSLATE.md` §"Links".

use std::collections::{BTreeSet, HashMap};

use anyhow::Result;
use datalib_blob_store::ref_address;
use datalib_etl_markdown::ingest::schema_raw::MARKDOWN_ATTACHMENTS;
use datalib_etl_organize::{text, Reader, Row, Table};
use datalib_id::composite_key;
use datalib_uri::Name;

use crate::headings::{self, section_id, HeadingKey, NoteKey};
use crate::ids::NoteIds;
use crate::note::note_id;

/// Every note and image, by its path.
pub static FILES: Table = Table {
    name: "organize_files",
    key: "path",
    columns: &[
        // What a link calls it: its file's name in lower case, a note's
        // without its extension.
        text("called").indexed(),
        // The `id:` a note gives itself.
        text("note_id").indexed(),
        // `note` or `image`.
        text("kind"),
        // What an image's bytes are kept under.
        text("blake3"),
        // Of one kept after the person deleted it, when it was found gone.
        text("deleted_at"),
    ],
};

/// The headings of each note that have an id, each twice: by the id, and
/// by its text where it is the first with that text ([`by_id`], [`by_text`]).
pub static HEADING_IDS: Table = Table::by_id("organize_heading_ids", &[text("heading_id")]);

fn by_id(note: &str, id: &str) -> String {
    composite_key(&[note, "id", id])
}

fn by_text(note: &str, key: &str) -> String {
    composite_key(&[note, "text", key])
}

/// The row of the note at `path`, which gives `ids`.
pub fn note(path: &str, ids: &NoteIds) -> Row {
    let lower = path.to_ascii_lowercase();
    let name = file_name(&lower);
    FILES
        .row(path)
        .set("called", note_stem(name).unwrap_or(name).to_string())
        .set("note_id", ids.note.clone())
        .set("kind", "note".to_string())
}

/// The row of the image an attachment's row is of.
pub fn image(attachment: &Row) -> Row {
    let path = attachment.key();
    let row = FILES
        .row(path)
        .set("called", file_name(path).to_ascii_lowercase())
        .set("kind", "image".to_string());
    row.set("blake3", attachment.get("blake3").map(str::to_string))
}

/// `row`, of a file found gone at `deleted_at`.
pub fn kept(row: Row, deleted_at: Option<&str>) -> Row {
    row.set("deleted_at", deleted_at.map(str::to_string))
}

fn is_deleted(file: &Row) -> bool {
    file.get("deleted_at").is_some()
}

pub fn heading_ids(note: &str, ids: &NoteIds) -> Vec<Row> {
    let mut texts = BTreeSet::new();
    let mut rows = Vec::new();
    for heading in &ids.headings {
        let is_first = texts.insert(&heading.text_key);
        let Some(id) = &heading.id else { continue };
        let row = |key: String| HEADING_IDS.row(key).set("heading_id", id.clone());
        rows.push(row(by_id(note, id)));
        rows.extend(is_first.then(|| row(by_text(note, &heading.text_key))));
    }
    rows
}

/// Where a link goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub href: String,
    /// Of an image, what its bytes are kept under where they are; none of
    /// a note or a heading.
    pub image: Option<Option<String>>,
}

/// The files that go by a name one of a note's links ends in, those that
/// give the same `id:` as one of them, and the headings the links name.
#[derive(Default)]
pub struct Vault {
    pub source_id: String,
    /// The step whose blob store holds the images.
    pub files_in: String,
    called: HashMap<String, Vec<Row>>,
    giving: HashMap<String, Vec<Row>>,
    headings: HashMap<String, Vec<Row>>,
}

impl Vault {
    pub fn new(source_id: &str, files_in: &str) -> Self {
        Vault {
            source_id: source_id.to_string(),
            files_in: files_in.to_string(),
            ..Vault::default()
        }
    }

    /// Of the links to `targets` in the note at `path`, which gives `ids`.
    pub async fn around(
        mut self,
        path: &str,
        ids: &NoteIds,
        targets: &BTreeSet<String>,
        read: &Reader,
    ) -> Result<Self> {
        let targets: Vec<Target> = targets.iter().filter_map(|t| Target::of(t)).collect();
        let called = targets.iter().flat_map(|t| t.names(path)).collect();
        self.called = rows_by(read, &FILES, "called", called).await?;

        let own = note(path, ids);
        let mut given: BTreeSet<String> = ids.note.iter().cloned().collect();
        let mut named = BTreeSet::new();
        for target in &targets {
            let Some(file) = self.file(target, &own) else {
                continue;
            };
            given.extend(file.get("note_id").map(str::to_string));
            let fragment = target.fragment.iter();
            named.extend(fragment.flat_map(|f| f.keys(file.key())));
        }
        self.giving = rows_by(read, &FILES, "note_id", given).await?;
        self.headings = rows_by(read, &HEADING_IDS, HEADING_IDS.key, named).await?;
        Ok(self)
    }

    /// Where `target` (`Note`, `Note#Heading`, `#Heading`) goes, written in
    /// the note whose row is `own`; `None` when it names nothing there is.
    pub fn link(&self, target: &str, own: &Row) -> Option<Link> {
        let target = Target::of(target)?;
        let file = self.file(&target, own)?;
        let path = file.key();
        if file.get("kind") == Some("image") {
            return Some(Link {
                href: ref_address(&self.files_in, MARKDOWN_ATTACHMENTS, path),
                image: Some(file.get("blake3").map(str::to_string)),
            });
        }
        let note = self.key_of(file);
        let fragment = target.fragment.as_ref();
        let named = match fragment.and_then(|f| self.heading(path, f)) {
            Some(heading) => section_id(&self.source_id, note, heading),
            None => note_id(&self.source_id, note),
        };
        Some(Link {
            href: Name::node(&named.uuid).write(),
            image: None,
        })
    }

    /// The first note, by path, that gives `id:`: the one it is the id of.
    /// A deleted one only where no other gives it.
    pub fn holder(&self, id: &str) -> Option<&str> {
        let giving = self.giving.get(id)?;
        let there = giving.iter().find(|file| !is_deleted(file));
        Some(there.or(giving.first())?.key())
    }

    /// What the note whose row is `file` is known by: the `id:` it gives,
    /// unless another holds that, else its path.
    pub fn key_of<'v>(&'v self, file: &'v Row) -> NoteKey<'v> {
        match file.get("note_id") {
            Some(id) if self.holder(id) == Some(file.key()) => NoteKey::Id(id),
            _ => NoteKey::Path(file.key()),
        }
    }

    fn file<'v>(&'v self, target: &Target, own: &'v Row) -> Option<&'v Row> {
        match target.path {
            None => Some(own),
            Some(_) => self.resolve(target, own.key()),
        }
    }

    /// The file under the note's folder, then under the top one, then one of
    /// that name (or ending in that path) anywhere: the nearest, then the
    /// one with the fewest folders above it, then the first by path. Each
    /// with or without `.md`, letters in either case. A deleted file only
    /// where none that is there will do.
    fn resolve(&self, target: &Target, from: &str) -> Option<&Row> {
        let among = |deleted| self.resolve_among(target, from, deleted);
        among(false).or_else(|| among(true))
    }

    fn resolve_among(&self, target: &Target, from: &str, deleted: bool) -> Option<&Row> {
        let going_by = |path: &str| {
            let files = self.going_by(path);
            files.filter(move |file| is_deleted(file) == deleted)
        };
        let places = target.places(from);
        for place in places.iter().flatten() {
            for wanted in [place.clone(), format!("{place}.md")] {
                let is = |file: &&Row| file.key().eq_ignore_ascii_case(&wanted);
                if let Some(file) = going_by(place).find(is) {
                    return Some(file);
                }
            }
        }
        let wanted = places[1].as_deref()?;
        let spelled = ["", ".md", ".markdown"].map(|ext| format!("/{wanted}{ext}"));
        let spelled = spelled.map(|path| path.to_ascii_lowercase());
        let ends_in = |file: &&Row| {
            let path = format!("/{}", file.key()).to_ascii_lowercase();
            spelled.iter().any(|end| path.ends_with(end))
        };
        going_by(wanted).filter(ends_in).min_by_key(|file| {
            let path = file.key();
            let above = path.matches('/').count();
            (folder_of(path) != folder_of(from), above, path)
        })
    }

    fn going_by(&self, path: &str) -> impl Iterator<Item = &Row> {
        let rows = names_of(path).map(|name| self.called.get(&name));
        rows.flatten().flatten()
    }

    /// The heading of the note at `path` that `fragment` names: by its id or
    /// its text, a block (`#^id`) only by its id.
    fn heading<'v>(&'v self, path: &str, fragment: &'v Fragment) -> Option<HeadingKey<'v>> {
        let row = |key: String| self.headings.get(&key)?.first()?.get("heading_id");
        let found = fragment.keys(path).into_iter().find_map(row);
        match fragment {
            Fragment::Block(_) => found.map(HeadingKey::Id),
            Fragment::Heading { key, .. } => {
                let by_text = HeadingKey::Text { key, nth: 1 };
                Some(found.map_or(by_text, HeadingKey::Id))
            }
        }
    }
}

/// The rows of `table` for each of `values` its `column` may hold.
async fn rows_by(
    read: &Reader,
    table: &'static Table,
    column: &'static str,
    values: BTreeSet<String>,
) -> Result<HashMap<String, Vec<Row>>> {
    let rows = read.lists(table, column, values.iter().map(String::as_str));
    let rows = rows.await?;
    Ok(values.into_iter().zip(rows).collect())
}

/// What a link is written to.
struct Target<'t> {
    /// None where it is in the same note.
    path: Option<&'t str>,
    fragment: Option<Fragment>,
}

impl<'t> Target<'t> {
    fn of(written: &'t str) -> Option<Self> {
        let (path, fragment) = match written.split_once('#') {
            Some((path, fragment)) => (path, Fragment::of(fragment)),
            None => (written, None),
        };
        let path = Some(path.trim()).filter(|p| !p.is_empty());
        (path.is_some() || fragment.is_some()).then_some(Target { path, fragment })
    }

    /// Where it may be, first under the folder of the note at `from`, unless
    /// it says it is from the top, then from the top.
    fn places(&self, from: &str) -> [Option<String>; 2] {
        let Some(path) = self.path else {
            return [None, None];
        };
        match path.strip_prefix('/') {
            Some(rooted) => [None, normalize(rooted)],
            None => [
                normalize(&format!("{}/{path}", folder_of(from))),
                normalize(path),
            ],
        }
    }

    /// What [`FILES`] may call it.
    fn names(&self, from: &str) -> Vec<String> {
        let places = self.places(from).into_iter().flatten();
        places
            .flat_map(|place| names_of(&place).collect::<Vec<_>>())
            .collect()
    }
}

/// What a link's `#…` names: a heading, the last of Obsidian's
/// `Heading#Subheading`, or a block (`#^id`).
enum Fragment {
    /// As written, and its key.
    Heading {
        written: String,
        key: String,
    },
    Block(String),
}

impl Fragment {
    fn of(fragment: &str) -> Option<Self> {
        let last = fragment.rsplit('#').find(|h| !h.trim().is_empty())?.trim();
        if let Some(id) = last.strip_prefix('^') {
            return (!id.is_empty()).then(|| Self::Block(id.to_string()));
        }
        let (written, key) = (last.to_string(), headings::key(last));
        (!key.is_empty()).then_some(Self::Heading { written, key })
    }

    /// Where [`HEADING_IDS`] would have it, the first there is counting.
    fn keys(&self, note: &str) -> Vec<String> {
        match self {
            Self::Block(id) => vec![by_id(note, id)],
            Self::Heading { written, key } => vec![by_id(note, written), by_text(note, key)],
        }
    }
}

/// What [`FILES`] calls the file at `path`, whose name may be written with
/// its extension or without: a note may be called `log.md` too.
fn names_of(path: &str) -> impl Iterator<Item = String> {
    let name = file_name(path).to_ascii_lowercase();
    let stem = note_stem(&name).map(str::to_string);
    std::iter::once(name).chain(stem)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// A note's file name without `.md` or `.markdown`.
fn note_stem(name: &str) -> Option<&str> {
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".markdown"))
}

/// `path` with `.` and `..` taken out; `None` if it climbs out of the top
/// folder.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ids::of_note;

    /// All there is of a folder of `notes`, by path and text, and `images`,
    /// by path and hash, as the source `notes`.
    pub(crate) fn vault(notes: &[(&str, &str)], images: &[(&str, Option<&str>)]) -> Vault {
        let mut vault = Vault {
            source_id: "notes".into(),
            files_in: "notes/ingest".into(),
            ..Vault::default()
        };
        let images = images.iter().map(|(path, blake3)| {
            let row = crate::organize::IMAGES.row(*path);
            image(&row.set("blake3", blake3.map(str::to_string)))
        });
        let rows = notes.iter().map(|(path, text)| note(path, &of_note(text)));
        let mut rows: Vec<Row> = rows.chain(images).collect();
        rows.sort_by(|a, b| a.key().cmp(b.key()));
        for row in rows {
            for (by, column) in [
                (&mut vault.called, "called"),
                (&mut vault.giving, "note_id"),
            ] {
                if let Some(value) = row.get(column) {
                    by.entry(value.to_string()).or_default().push(row.clone());
                }
            }
        }
        let headings = notes
            .iter()
            .flat_map(|(path, text)| heading_ids(path, &of_note(text)));
        vault.headings = headings
            .map(|row| (row.key().to_string(), vec![row]))
            .collect();
        vault
    }

    fn found(vault: &Vault, target: &str, from: &str) -> Option<String> {
        let target = Target::of(target)?;
        let row = vault.resolve(&target, from)?;
        Some(row.key().to_string())
    }

    fn crew() -> Vault {
        let notes = [
            "Captain's log.md",
            "Bridge/Warp core.md",
            "Crew/Data/Spot.md",
            "Crew/Riker/Log.md",
            "Crew/Troi/Log.md",
            "Ops/log.md.md",
        ];
        vault(
            &notes.map(|path| (path, "")),
            &[("Attachments/spot.png", None)],
        )
    }

    #[test]
    fn a_link_finds_its_file_beside_the_note_then_from_the_top_then_by_name() {
        for (target, wanted) in [
            ("../../Bridge/Warp core.md", Some("Bridge/Warp core.md")),
            ("Bridge/Warp core", Some("Bridge/Warp core.md")),
            ("/Captain's log.md", Some("Captain's log.md")),
            ("warp CORE", Some("Bridge/Warp core.md")),
            ("spot.png", Some("Attachments/spot.png")),
            ("Spot", Some("Crew/Data/Spot.md")),
            ("Troi/Log", Some("Crew/Troi/Log.md")),
            ("roi/Log", None),
            ("Deneb IV", None),
            ("../../../Bridge/Warp core.md", None),
        ] {
            let found = found(&crew(), target, "Crew/Data/Spot.md");
            assert_eq!(found.as_deref(), wanted, "{target}");
        }
    }

    /// The one beside the note wins, then the one nearest the top, then the
    /// first by path.
    #[test]
    fn a_name_two_files_share_goes_to_the_nearest() {
        let from = |note| found(&crew(), "Log", note).unwrap();
        assert_eq!(from("Crew/Troi/Notes.md"), "Crew/Troi/Log.md");
        assert_eq!(from("Captain's log.md"), "Crew/Riker/Log.md");
        let named = found(&crew(), "log.md", "Captain's log.md").unwrap();
        assert_eq!(named, "Ops/log.md.md", "the nearest the top");
    }
}
