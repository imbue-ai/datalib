//! The three trees a catalog files photos in: its keywords, its collections
//! and its publish services' collections. Each entry names the one it is
//! under in `parent`.

use std::collections::HashSet;

use datalib_etl_organize::{Known, Row, Table};
use datalib_etl_photo_common::rows::{id, is_set, said};
use datalib_etl_photo_common::Section;
use datalib_handle::Handle;
use datalib_schema::kinds::Kind;

use crate::kinds;
use crate::organize::{
    COLLECTIONS, COLLECTION_IMAGES, IN_COLLECTIONS, IN_KEYWORDS, KEYWORDS, KEYWORD_IMAGES,
    PUBLISHED, PUBLISHED_IMAGES,
};

pub struct Tree {
    pub table: &'static Table,
    /// Which photo is in which entry, by the photo, and the column naming
    /// the entry.
    pub photos: &'static Table,
    pub entry: &'static str,
    /// Where the catalog lists its top entries.
    pub section: Section,
    read: fn(&Row) -> Option<Entry>,
}

pub static KEYWORD_TREE: Tree = Tree {
    table: &KEYWORDS,
    photos: &KEYWORD_IMAGES,
    entry: "tag",
    section: IN_KEYWORDS,
    read: keyword,
};
pub static COLLECTION_TREE: Tree = Tree {
    table: &COLLECTIONS,
    photos: &COLLECTION_IMAGES,
    entry: "collection",
    section: IN_COLLECTIONS,
    read: |row| collection(row, kinds::LIGHTROOM_COLLECTION),
};
pub static PUBLISHED_TREE: Tree = Tree {
    table: &PUBLISHED,
    photos: &PUBLISHED_IMAGES,
    entry: "collection",
    section: IN_COLLECTIONS,
    read: |row| collection(row, kinds::LIGHTROOM_PUBLISHED_COLLECTION),
};

struct Entry {
    kind: Kind,
    name: Option<String>,
    handle: Option<Handle>,
}

/// An entry with a name.
#[derive(Debug, Clone)]
pub struct Listed {
    pub id: i64,
    pub kind: Kind,
    pub name: String,
    /// Whom a keyword names, where it is a person.
    pub handle: Option<Handle>,
}

impl Tree {
    /// The entry `at` and those above it, top first. One with no name, as
    /// the root of all keywords is, is passed over, and a loop ends them.
    /// None where `at` itself has no name or is hidden.
    pub fn path(&self, known: &Known, mut at: i64) -> Option<Vec<Listed>> {
        let (mut path, mut seen) = (Vec::new(), HashSet::new());
        while seen.insert(at) {
            let Some(row) = known.get(self.table, &at.to_string()) else {
                break;
            };
            let Some(entry) = (self.read)(row) else { break };
            match entry.name {
                Some(name) => path.push(Listed {
                    id: at,
                    kind: entry.kind,
                    name,
                    handle: entry.handle,
                }),
                None if path.is_empty() => break,
                None => {}
            }
            let Some(above) = id(row, "parent") else {
                break;
            };
            at = above;
        }
        path.reverse();
        (!path.is_empty()).then_some(path)
    }
}

/// A person keyword is whom it names, by the `id_global` it keeps through a
/// rename and in a copy of the catalog.
fn keyword(row: &Row) -> Option<Entry> {
    let person = row.get("keywordType") == Some("person");
    Some(Entry {
        kind: match person {
            true => kinds::LIGHTROOM_PERSON,
            false => kinds::LIGHTROOM_KEYWORD,
        },
        name: said(row, "name"),
        handle: row.get("id_global").and_then(Handle::lightroom_person),
    })
}

/// None for a collection Lightroom hides: any of its own but the quick
/// collection. A smart one keeps its rules, and holds nothing here.
fn collection(row: &Row, kind: Kind) -> Option<Entry> {
    let mut name = said(row, "name");
    if is_set(row, "systemOnly") {
        name.filter(|name| name == "quick collection")?;
        name = Some("Quick Collection".to_string());
    }
    let smart = row.get("creationId") == Some("com.adobe.ag.library.smart_collection");
    Some(Entry {
        kind: match smart {
            true => kinds::LIGHTROOM_SMART_COLLECTION,
            false => kind,
        },
        name,
        handle: None,
    })
}
