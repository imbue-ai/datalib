//! Where a Doc sits: in the folders above it, each a place, top first,
//! from My Drive or a shared drive down. A file can have several
//! parents, and a shortcut puts it in one more; it sits in the first of
//! its own, in the order the download sorted them, else in its first
//! shortcut's, and is filed under the others.
//!
//! Every folder and shared drive a rendered Doc is in, at any depth, is
//! emitted once ([`Places::containers`]); a Doc's document carries its own
//! node alone and points at them.

use std::collections::{BTreeMap, HashMap, HashSet};

use datalib_etl_google_drive::ingest::schema_raw::{DRIVES, FILE_PARENTS, FOLDERS};
use datalib_etl_render::inputs::Inputs;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::node_filings::FilingRow;
use serde_json::Value;

use crate::ids;

/// A folder as its listing entry names it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folder {
    pub name: Option<String>,
    /// The first of its `parents`; `None` at the top of what the account
    /// can see.
    pub parent: Option<String>,
}

impl Folder {
    pub fn of(entry: &Value) -> Self {
        Folder {
            name: entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string),
            parent: first_parent(entry),
        }
    }
}

/// The first of a listing entry's `parents`.
pub fn first_parent(entry: &Value) -> Option<String> {
    parents(entry).into_iter().next()
}

pub fn parents(entry: &Value) -> Vec<String> {
    entry
        .get("parents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// The folders a `file_parents` row puts its file in: its own `parents`,
/// then each of its `shortcuts`' parents, each folder once.
pub fn places_of(file_parents: &Value) -> Vec<String> {
    let mut out = parents(file_parents);
    let shortcuts = file_parents
        .get("shortcuts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for folder in shortcuts.flat_map(parents) {
        if !out.contains(&folder) {
            out.push(folder);
        }
    }
    out
}

/// Every folder and shared drive the store holds, by Drive's id.
#[derive(Debug, Default)]
pub struct Places {
    pub folders: HashMap<String, Folder>,
    /// A shared drive's name, by its id, which is its root folder's id.
    pub drives: HashMap<String, String>,
    /// The folders each file is in as of the newest listing, by file id,
    /// its shortcuts' after its own ([`places_of`]).
    pub file_parents: HashMap<String, Vec<String>>,
}

/// One container above a Doc.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place<'a> {
    Folder { id: &'a str, name: Option<&'a str> },
    Drive { id: &'a str, name: &'a str },
}

impl Place<'_> {
    fn node(&self, md: &str, source_id: &str) -> DataNodeRow {
        let (uuid, kind, entity_kind, id, name) = match *self {
            Place::Folder { id, name } => (
                ids::folder(source_id, id).uuid,
                datalib_etl_render::kinds::FOLDER,
                ids::KIND_FOLDER,
                id,
                name,
            ),
            Place::Drive { id, name } => (
                ids::drive(source_id, id).uuid,
                crate::kinds::SHARED_DRIVE,
                ids::KIND_DRIVE,
                id,
                Some(name),
            ),
        };
        DataNodeRow::new(md, uuid, source_id, kind)
            .named(name.map(str::to_string))
            .upstream(entity_kind, id, None)
            .place()
            .owning_itself()
    }
}

impl Places {
    /// The folders `file_id` is in as the newest listing says, else as
    /// its `files` row, read at its capture, says: a store from before
    /// the download listed them has no `file_parents`.
    pub fn parents_of(&self, file_id: &str, captured: &[String], inputs: &Inputs) -> Vec<String> {
        inputs.read(FILE_PARENTS, file_id);
        self.file_parents
            .get(file_id)
            .cloned()
            .unwrap_or_else(|| captured.to_vec())
    }

    /// The containers from the top down to folder `id`, each lookup
    /// declared as a read, one that found nothing too, so a folder that
    /// arrives later renders the Doc again.
    /// An id the store holds neither as a folder nor as a drive is a
    /// folder with no name, at the top.
    fn chain<'a>(&'a self, id: &'a str, inputs: &Inputs) -> Vec<Place<'a>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut at = Some(id);
        while let Some(id) = at.filter(|id| seen.insert(*id)) {
            inputs.read(FOLDERS, id);
            if let Some(folder) = self.folders.get(id) {
                out.push(Place::Folder {
                    id,
                    name: folder.name.as_deref(),
                });
                at = folder.parent.as_deref();
                continue;
            }
            inputs.read(DRIVES, id);
            out.push(match self.drives.get(id) {
                Some(name) => Place::Drive { id, name },
                None => Place::Folder { id, name: None },
            });
            at = None;
        }
        out.reverse();
        out
    }

    /// The folders and drives above `parents`, each under the one above
    /// it, into `nodes`; where something in each parent sits.
    fn place(
        &self,
        source_id: &str,
        parents: &[String],
        inputs: &Inputs,
        nodes: &mut BTreeMap<String, DataNodeRow>,
    ) -> Vec<Lineage> {
        parents
            .iter()
            .map(|parent| {
                let mut at = Lineage::top();
                for place in self.chain(parent, inputs) {
                    let node = place.node("", source_id).under(&at);
                    at = at.below(&node);
                    nodes.entry(node.uuid.clone()).or_insert(node);
                }
                at
            })
            .collect()
    }

    /// The filings of one Doc under every parent but the first, and where
    /// its own row sits. The folders themselves are [`Self::containers`]'s.
    pub fn tree(
        &self,
        source_id: &str,
        md: &str,
        parents: &[String],
        inputs: &Inputs,
    ) -> (Vec<FilingRow>, Lineage) {
        let mut filings = Vec::new();
        let mut file = Lineage::top();
        let at = self.place(source_id, parents, inputs, &mut BTreeMap::new());
        for (i, at) in at.into_iter().enumerate() {
            match (i, at.parent_uuid.as_deref()) {
                (0, _) => file = at,
                (_, Some(under)) => filings.push(FilingRow::new(md, md, under)),
                (_, None) => {}
            }
        }
        (filings, file)
    }

    /// Every folder and shared drive a rendered Doc is in, at any depth,
    /// each once: `docs` are every rendered Doc and the parents its
    /// captured entry names. A folder with no Doc under it is none of the
    /// source's, as one deleted upstream that still holds a kept Doc is.
    pub fn containers(
        &self,
        source_id: &str,
        docs: &BTreeMap<String, Vec<String>>,
    ) -> Vec<DataNodeRow> {
        let inputs = Inputs::default();
        let mut nodes = BTreeMap::new();
        for (file, captured) in docs {
            let parents = self.parents_of(file, captured, &inputs);
            self.place(source_id, &parents, &inputs, &mut nodes);
        }
        nodes.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn places() -> Places {
        let folder = |name: &str, parent: Option<&str>| Folder {
            name: Some(name.to_string()),
            parent: parent.map(str::to_string),
        };
        Places {
            folders: HashMap::from([
                ("root".into(), folder("My Drive", None)),
                ("logs".into(), folder("Captain's logs", Some("root"))),
                ("41000".into(), folder("Stardate 41000s", Some("logs"))),
                ("ready".into(), folder("Ready room", Some("root"))),
                ("eng".into(), folder("Engineering", Some("drive"))),
                ("loop".into(), folder("Loop", Some("loop"))),
            ]),
            drives: HashMap::from([("drive".into(), "Enterprise-D".into())]),
            file_parents: HashMap::new(),
        }
    }

    /// Each node's (kind, name, parent), in order.
    fn shape(nodes: &[DataNodeRow]) -> Vec<(&str, Option<&str>, Option<&str>)> {
        let mut out: Vec<_> = nodes
            .iter()
            .map(|n| (n.kind.as_str(), n.name.as_deref(), n.parent_uuid.as_deref()))
            .collect();
        out.sort();
        out
    }

    fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
        v.sort();
        v
    }

    /// The containers of one rendered Doc in `parents`.
    fn listed(p: &Places, parents: &[&str]) -> Vec<DataNodeRow> {
        let docs = BTreeMap::from([(
            "doc".to_string(),
            parents.iter().map(|s| s.to_string()).collect(),
        )]);
        p.containers("src", &docs)
    }

    /// The download listed no folders, so a Doc sat in a nameless folder
    /// of one level. It sits under its whole chain now, named, top first,
    /// and is filed under its second parent; each folder above either is
    /// listed once, and owns itself.
    #[test]
    fn a_doc_sits_under_its_first_parent_and_is_filed_under_the_rest() {
        let p = places();
        let inputs = Inputs::default();
        let (filings, file) = p.tree("src", "md", &["41000".into(), "ready".into()], &inputs);
        let nodes = listed(&p, &["41000", "ready"]);
        let f = |id| ids::folder("src", id).uuid;
        assert_eq!(
            shape(&nodes),
            sorted(vec![
                (
                    datalib_etl_render::kinds::FOLDER.label(),
                    Some("My Drive"),
                    None
                ),
                (
                    datalib_etl_render::kinds::FOLDER.label(),
                    Some("Captain's logs"),
                    Some(f("root").as_str())
                ),
                (
                    datalib_etl_render::kinds::FOLDER.label(),
                    Some("Stardate 41000s"),
                    Some(f("logs").as_str())
                ),
                (
                    datalib_etl_render::kinds::FOLDER.label(),
                    Some("Ready room"),
                    Some(f("root").as_str())
                ),
            ])
        );
        assert!(nodes.iter().all(|n| n.is_place && !n.read_together));
        assert!(nodes.iter().all(DataNodeRow::owns_itself));
        assert_eq!(
            file,
            Lineage {
                parent_uuid: Some(f("41000")),
                read_uuid: None,
                place_uuid: Some(f("41000")),
            }
        );
        let filed: Vec<(&str, &str)> = filings
            .iter()
            .map(|r| (r.node_uuid.as_str(), r.under_uuid.as_str()))
            .collect();
        assert_eq!(filed, vec![("md", f("ready").as_str())]);
        let read: Vec<String> = inputs
            .declared()
            .iter()
            .map(|i| format!("{}:{}", i.table, i.id))
            .collect();
        for id in ["41000", "logs", "root", "ready"] {
            assert!(read.contains(&format!("folders:{id}")), "{read:?}");
        }
    }

    /// A shared drive's top folders name the drive as their parent; the
    /// drive is the top place, by its name.
    #[test]
    fn a_shared_drive_is_named_at_the_top() {
        let nodes = listed(&places(), &["eng"]);
        let drive = ids::drive("src", "drive").uuid;
        assert_eq!(
            shape(&nodes),
            sorted(vec![
                (
                    crate::kinds::SHARED_DRIVE.label(),
                    Some("Enterprise-D"),
                    None
                ),
                (
                    datalib_etl_render::kinds::FOLDER.label(),
                    Some("Engineering"),
                    Some(drive.as_str())
                ),
            ])
        );
    }

    /// The folders two Docs share are listed once, and a folder no
    /// rendered Doc is in, at any depth, is not listed.
    #[test]
    fn each_folder_a_doc_is_in_is_listed_once() {
        let docs = BTreeMap::from([
            ("a".to_string(), vec!["41000".to_string()]),
            (
                "b".to_string(),
                vec!["ready".to_string(), "logs".to_string()],
            ),
        ]);
        let nodes = places().containers("src", &docs);
        let names: Vec<_> = sorted(nodes.iter().filter_map(|n| n.name.as_deref()).collect());
        assert_eq!(
            names,
            [
                "Captain's logs",
                "My Drive",
                "Ready room",
                "Stardate 41000s"
            ]
        );
    }

    /// A parent the store does not hold is a folder with no name at the
    /// top, and a loop in `parents` ends the chain instead of the render;
    /// a file with no parents sits at the top of the source.
    #[test]
    fn an_unknown_parent_or_a_loop_ends_the_chain() {
        let p = places();
        let inputs = Inputs::default();
        p.tree("src", "md", &["gone".into()], &inputs);
        assert_eq!(
            shape(&listed(&p, &["gone"])),
            vec![(datalib_etl_render::kinds::FOLDER.label(), None, None)]
        );
        let read: Vec<String> = inputs
            .declared()
            .iter()
            .map(|i| format!("{}:{}", i.table, i.id))
            .collect();
        assert!(read.contains(&"drives:gone".to_string()), "{read:?}");
        assert_eq!(
            shape(&listed(&p, &["loop"])),
            vec![(
                datalib_etl_render::kinds::FOLDER.label(),
                Some("Loop"),
                None
            )]
        );
        let (filings, file) = p.tree("src", "md", &[], &Inputs::default());
        assert!(listed(&p, &[]).is_empty() && filings.is_empty());
        assert_eq!(file, Lineage::top());
    }

    /// A file's `files` row is rewritten only when it is captured again,
    /// and a move does not call for that, so a moved Doc stayed in its
    /// old folder. The newest listing's parents win.
    #[test]
    fn a_moved_file_sits_where_the_newest_listing_puts_it() {
        let mut p = places();
        let captured = vec!["41000".to_string()];
        let inputs = Inputs::default();
        assert_eq!(p.parents_of("doc", &captured, &inputs), captured);
        assert!(inputs
            .declared()
            .iter()
            .any(|i| i.table == FILE_PARENTS && i.id == "doc"));
        p.file_parents.insert("doc".into(), vec!["ready".into()]);
        assert_eq!(
            p.parents_of("doc", &captured, &Inputs::default()),
            vec!["ready".to_string()]
        );
    }

    /// A Doc shared with the account sits in no folder it can see; the
    /// shortcut a person made to it in My Drive is where they find it. A
    /// Doc with folders of its own sits in the first of those, and is
    /// filed under each shortcut's folder too, each folder once.
    #[test]
    fn a_shortcut_puts_its_file_in_the_shortcuts_folder() {
        assert_eq!(
            places_of(&json!({"id": "doc", "shortcuts": [
                {"id": "s1", "parents": ["ready"]},
            ]})),
            ["ready"]
        );
        assert_eq!(
            places_of(&json!({"id": "doc", "parents": ["41000"], "shortcuts": [
                {"id": "s1", "parents": ["ready", "41000"]},
                {"id": "s2", "parents": ["logs"]},
                {"id": "s3"},
            ]})),
            ["41000", "ready", "logs"]
        );
    }

    #[test]
    fn a_folder_is_read_from_its_listing_entry() {
        assert_eq!(
            Folder::of(&json!({"id": "f", "name": "Logs", "parents": ["a", "b"]})),
            Folder {
                name: Some("Logs".into()),
                parent: Some("a".into()),
            }
        );
        assert_eq!(Folder::of(&json!({"id": "f"})), Folder::default());
    }
}
