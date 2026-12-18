//! Where a photo sits: in its folder, under the catalog's Folders, read on
//! its own; and filed under each keyword and collection it has, each a
//! place under the keywords or collection sets above it, under the
//! catalog's Keywords or Collections. Those three are places of their own,
//! as Lightroom's Library panel lists them. Keywords and collections are
//! keyed by the catalog's `id_local`, and a folder by its `AgLibraryFolder`
//! `id_global`, which a rename or a move inside Lightroom keeps. A root
//! folder is keyed by its own `AgLibraryFolder` row, the one whose path is
//! empty, and not by its `AgLibraryRootFolder` row, which Lightroom
//! replaces when a catalog is pointed at a folder. A folder level or a
//! root the catalog has no `AgLibraryFolder` row for is keyed by its path.
//!
//! Every container is emitted once, from the catalog's own tables, as the
//! Library panel lists it: an empty folder, a keyword no photo has and an
//! empty collection too ([`containers`]). A person keyword names a person
//! rather than a subject, so it is a place under the catalog's People, and
//! a photo of that person is filed under it, as Lightroom's People view
//! shows. A smart collection sits among the collections and holds nothing
//! here: the catalog keeps its rules, not its members. A photo's row is
//! its own node ([`of`]).

use std::collections::BTreeMap;

use datalib_etl_photo_common::places::{place, Places as Nodes};
use datalib_id::{IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::node_filings::FilingRow;

use crate::read::{folder_levels, Containers, ImageRow};

pub const KIND_CATALOG: &str = "catalog";

/// The source mirrors one catalog, and the catalog keeps no id of its
/// own, so the source is its key.
pub fn catalog_uuid(source_id: &str) -> String {
    mint(source_id, KIND_CATALOG, source_id.to_string())
}

/// A keyword or collection, by its table and `id_local`.
pub fn filed_uuid(source_id: &str, table: &'static str, id_local: i64) -> String {
    mint(source_id, table, id_local.to_string())
}

fn mint(source_id: &str, kind: &'static str, key: String) -> String {
    Identity::mint(IdNamespace::Lightroom, source_id, None, kind, key, None).uuid
}

/// One of the catalog's three sections, by the key it is minted from.
pub fn section_uuid(source_id: &str, section: Section) -> String {
    mint(source_id, KIND_SECTION, section.key().to_string())
}

/// A folder the catalog has no row for, by its root folder's path and its
/// path from that root: a rename there is a new node.
pub fn folder_uuid(source_id: &str, root: &str, from_root: &str) -> String {
    mint(source_id, KIND_FOLDER, format!("{root}\u{0}{from_root}"))
}

pub const FOLDER_TABLE: &str = "AgLibraryFolder";

/// A root folder or a folder, by its `AgLibraryFolder` `id_global`.
pub fn folder_id_uuid(source_id: &str, id_global: &str) -> String {
    mint(source_id, FOLDER_TABLE, id_global.to_string())
}

/// A folder's node: by its catalog id where the catalog has one, which it
/// names as its upstream record; else by its path, naming none.
fn folder_node(source_id: &str, name: &str, id: Option<&str>, path: (&str, &str)) -> DataNodeRow {
    let node = |uuid: String| {
        place(
            uuid,
            source_id,
            crate::kinds::LIGHTROOM_FOLDER,
            Some(name.to_string()),
        )
    };
    match id {
        Some(id) => node(folder_id_uuid(source_id, id)).upstream(FOLDER_TABLE, id, None),
        None => node(folder_uuid(source_id, path.0, path.1)),
    }
}

const KIND_SECTION: &str = "section";
const KIND_FOLDER: &str = "folder";

/// The places a catalog lists what it holds under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Folders,
    Keywords,
    People,
    Collections,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Section::Folders => "folders",
            Section::Keywords => "keywords",
            Section::People => "people",
            Section::Collections => "collections",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Section::Folders => "Folders",
            Section::Keywords => "Keywords",
            Section::People => "People",
            Section::Collections => "Collections",
        }
    }
}

fn kind_of(table: &str) -> datalib_schema::kinds::Kind {
    match table {
        "AgLibraryKeyword" => crate::kinds::LIGHTROOM_KEYWORD,
        "AgLibraryPublishedCollection" => crate::kinds::LIGHTROOM_PUBLISHED_COLLECTION,
        _ => crate::kinds::LIGHTROOM_COLLECTION,
    }
}

fn section_of(table: &str) -> Section {
    match table {
        "AgLibraryKeyword" => Section::Keywords,
        _ => Section::Collections,
    }
}

/// A root folder is named for the last part of its path, as Lightroom
/// shows it, whichever separator the catalog's machine used.
fn root_name(root: &str) -> &str {
    root.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(root)
}

pub struct Tree {
    /// The photo's own node, which its row is.
    pub own: DataNodeRow,
    pub filings: Vec<FilingRow>,
}

/// The catalog and its sections, and where each section's children sit.
struct Top {
    in_catalog: Lineage,
}

impl Top {
    fn new(nodes: &mut Nodes, source_id: &str, catalog_name: Option<&str>) -> Self {
        let catalog = place(
            catalog_uuid(source_id),
            source_id,
            crate::kinds::LIGHTROOM_CATALOG,
            catalog_name.map(String::from),
        );
        Top {
            in_catalog: nodes.put(catalog, &Lineage::top()),
        }
    }

    fn section(&self, nodes: &mut Nodes, source_id: &str, s: Section) -> Lineage {
        let node = place(
            section_uuid(source_id, s),
            source_id,
            crate::kinds::LIGHTROOM_SECTION,
            Some(s.name().to_string()),
        );
        nodes.put(node, &self.in_catalog)
    }
}

/// Where a folder of `root` sits, its levels from the root put on the way:
/// `levels` are each level's name, path from the root and catalog id.
fn folder_chain<'a>(
    nodes: &mut Nodes,
    source_id: &str,
    in_folders: &Lineage,
    root: (&str, Option<&str>),
    levels: impl Iterator<Item = (&'a str, String, Option<&'a str>)>,
) -> Lineage {
    let (absolute, root_id) = root;
    let root_node = folder_node(source_id, root_name(absolute), root_id, (absolute, ""));
    let mut at = nodes.put(root_node, in_folders);
    for (part, from_root, id) in levels {
        let node = folder_node(source_id, part, id, (absolute, &from_root));
        at = nodes.put(node, &at);
    }
    at
}

/// Where a keyword or collection sits, the ones above it put on the way.
fn filed_chain(
    nodes: &mut Nodes,
    source_id: &str,
    top: &Top,
    table: &'static str,
    path: &[(i64, String)],
) -> Lineage {
    let mut at = top.section(nodes, source_id, section_of(table));
    for (id, name) in path {
        let node = place(
            filed_uuid(source_id, table, *id),
            source_id,
            kind_of(table),
            Some(name.clone()),
        )
        .upstream(table, id.to_string(), None);
        at = nodes.put(node, &at);
    }
    at
}

/// A person keyword, a place directly under the catalog's People.
fn person(nodes: &mut Nodes, source_id: &str, top: &Top, id: i64, name: &str) -> String {
    let at = top.section(nodes, source_id, Section::People);
    let node = place(
        filed_uuid(source_id, KEYWORD_TABLE, id),
        source_id,
        crate::kinds::LIGHTROOM_PERSON,
        Some(name.to_string()),
    )
    .upstream(KEYWORD_TABLE, id.to_string(), None);
    let uuid = node.uuid.clone();
    nodes.put(node, &at);
    uuid
}

const KEYWORD_TABLE: &str = "AgLibraryKeyword";

/// Every container of the catalog, once: the catalog, its four sections,
/// each root folder and folder, each keyword, each person and each
/// collection and set, smart ones too, with or without a photo in it.
pub fn containers(
    source_id: &str,
    containers: &Containers,
    catalog_name: Option<&str>,
) -> Vec<DataNodeRow> {
    let mut nodes = Nodes::default();
    let top = Top::new(&mut nodes, source_id, catalog_name);
    let in_folders = top.section(&mut nodes, source_id, Section::Folders);
    for s in [Section::Keywords, Section::People, Section::Collections] {
        top.section(&mut nodes, source_id, s);
    }
    let by_path: BTreeMap<(i64, &str), &str> = containers
        .folders
        .iter()
        .map(|f| ((f.root, f.path.as_str()), f.id_global.as_str()))
        .collect();
    for root in &containers.roots {
        let root_at = (root.absolute.as_str(), root.folder_id.as_deref());
        folder_chain(
            &mut nodes,
            source_id,
            &in_folders,
            root_at,
            std::iter::empty(),
        );
        for folder in containers
            .folders
            .iter()
            .filter(|f| f.root == root.id_local)
        {
            let levels = folder_levels(Some(&folder.path)).map(|(part, from_root)| {
                let id = by_path.get(&(root.id_local, from_root.as_str())).copied();
                (part, from_root, id)
            });
            folder_chain(&mut nodes, source_id, &in_folders, root_at, levels);
        }
    }
    for (id, keyword) in &containers.keywords {
        let Some(name) = &keyword.name else {
            continue;
        };
        if keyword.person {
            person(&mut nodes, source_id, &top, *id, name);
        } else {
            let path = containers.keyword_path(*id);
            filed_chain(&mut nodes, source_id, &top, KEYWORD_TABLE, &path);
        }
    }
    for (table, tree) in &containers.collections {
        for (id, collection) in tree {
            let path = containers.collection_path(table, *id);
            if path.is_empty() {
                continue;
            }
            filed_chain(&mut nodes, source_id, &top, table, &path);
            if collection.smart {
                if let Some(node) = nodes.get_mut(&filed_uuid(source_id, table, *id)) {
                    node.kind = crate::kinds::LIGHTROOM_SMART_COLLECTION.into();
                }
            }
        }
    }
    nodes.into_nodes()
}

/// A photo's own node, where it sits and what it is filed under. The
/// containers above it are [`containers`]'s; this mints their uuids the
/// same way, to point at them.
pub fn of(source_id: &str, image: &ImageRow, catalog_name: Option<&str>) -> Tree {
    let md = &crate::photo::uuid(source_id, &image.id_global);
    let mut nodes = Nodes::default();
    let top = Top::new(&mut nodes, source_id, catalog_name);
    let mut photo = top.in_catalog.clone();
    if let Some(root) = image.root_absolute.as_deref().filter(|r| !r.is_empty()) {
        let in_folders = top.section(&mut nodes, source_id, Section::Folders);
        let levels =
            folder_levels(image.folder.as_deref())
                .enumerate()
                .map(|(i, (part, from_root))| {
                    let id = image.folder_ids.get(i).and_then(|id| id.as_deref());
                    (part, from_root, id)
                });
        photo = folder_chain(
            &mut nodes,
            source_id,
            &in_folders,
            (root, image.root_folder_id.as_deref()),
            levels,
        );
    }
    let own = DataNodeRow::new(md, source_id, crate::kinds::LIGHTROOM_PHOTO)
        .upstream(crate::photo::ENTITY_KIND, image.id_global.clone(), None)
        .under(&photo);
    let mut filings = Vec::with_capacity(image.filed.len() + image.pictured.len());
    for f in &image.filed {
        let at = filed_chain(&mut nodes, source_id, &top, f.table, &f.path);
        if let Some(under) = &at.parent_uuid {
            filings.push(FilingRow::new(md, md, under));
        }
    }
    for id in &image.pictured {
        filings.push(FilingRow::new(
            md,
            md,
            filed_uuid(source_id, KEYWORD_TABLE, *id),
        ));
    }
    Tree { own, filings }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::read::{Collection, Filed, FolderRow, Keyword, RootFolder};

    const ROOT: &str = "/Users/picard/Pictures/";

    fn catalog() -> Containers {
        let keyword = |name: Option<&str>, parent: Option<i64>, person: bool| Keyword {
            name: name.map(String::from),
            parent,
            person,
            handle: None,
        };
        let collection = |name: &str, parent: Option<i64>| Collection {
            name: Some(name.to_string()),
            parent,
            smart: false,
        };
        Containers {
            roots: vec![RootFolder {
                id_local: 1,
                relative: None,
                folder_id: None,
                absolute: ROOT.into(),
            }],
            folders: vec![
                FolderRow {
                    root: 1,
                    path: "Enterprise/Bridge/".into(),
                    id_global: "F-BRIDGE".into(),
                },
                FolderRow {
                    root: 1,
                    path: "Enterprise/Holodeck/".into(),
                    id_global: "F-HOLODECK".into(),
                },
            ],
            keywords: HashMap::from([
                (200, keyword(None, None, false)),
                (1, keyword(Some("Places"), Some(200), false)),
                (2, keyword(Some("Risa"), Some(1), false)),
                (3, keyword(Some("Starbase"), Some(1), false)),
                (4, keyword(Some("Jean-Luc Picard"), Some(200), true)),
            ]),
            collections: vec![(
                "AgLibraryCollection",
                HashMap::from([
                    (10, collection("Away missions", None)),
                    (11, collection("Shore leave", Some(10))),
                    (12, collection("Risa", Some(10))),
                    (
                        13,
                        Collection {
                            smart: true,
                            ..collection("Five stars", Some(10))
                        },
                    ),
                ]),
            )],
        }
    }

    /// Every container the catalog lists is a node, a photo in it or not:
    /// the empty Holodeck folder, the Starbase keyword no photo has, the
    /// empty Shore leave collection, the Five stars smart collection. A
    /// folder level with no row of its own (Enterprise) is keyed by its
    /// path; a person keyword is a person, under People.
    #[test]
    fn every_container_the_catalog_lists_is_a_node() {
        let nodes = containers("lr", &catalog(), Some("Enterprise-D"));
        let name = |uuid: &Option<String>| {
            uuid.as_ref().and_then(|u| {
                nodes
                    .iter()
                    .find(|n| &n.uuid == u)
                    .and_then(|n| n.name.clone())
            })
        };
        let mut shape: Vec<(String, String, Option<String>)> = nodes
            .iter()
            .map(|n| {
                (
                    n.kind.clone(),
                    n.name.clone().unwrap(),
                    name(&n.parent_uuid),
                )
            })
            .collect();
        shape.sort();
        let row = |kind: &str, name: &str, parent: Option<&str>| {
            (kind.to_string(), name.to_string(), parent.map(String::from))
        };
        assert_eq!(
            shape,
            vec![
                row("Lightroom Catalog", "Enterprise-D", None),
                row("Lightroom Collection", "Away missions", Some("Collections")),
                row("Lightroom Collection", "Risa", Some("Away missions")),
                row("Lightroom Collection", "Shore leave", Some("Away missions")),
                row("Lightroom Folder", "Bridge", Some("Enterprise")),
                row("Lightroom Folder", "Enterprise", Some("Pictures")),
                row("Lightroom Folder", "Holodeck", Some("Enterprise")),
                row("Lightroom Folder", "Pictures", Some("Folders")),
                row("Lightroom Keyword", "Places", Some("Keywords")),
                row("Lightroom Keyword", "Risa", Some("Places")),
                row("Lightroom Keyword", "Starbase", Some("Places")),
                row("Lightroom Person", "Jean-Luc Picard", Some("People")),
                row("Lightroom Section", "Collections", Some("Enterprise-D")),
                row("Lightroom Section", "Folders", Some("Enterprise-D")),
                row("Lightroom Section", "Keywords", Some("Enterprise-D")),
                row("Lightroom Section", "People", Some("Enterprise-D")),
                row(
                    "Lightroom Smart Collection",
                    "Five stars",
                    Some("Away missions")
                ),
            ]
        );
        assert!(nodes.iter().all(|n| n.is_place));
        let enterprise = nodes
            .iter()
            .find(|n| n.name.as_deref() == Some("Enterprise"))
            .unwrap();
        assert_eq!(enterprise.uuid, folder_uuid("lr", ROOT, "Enterprise/"));
        assert_eq!(
            enterprise.upstream_id, None,
            "a path-keyed folder names no record"
        );
    }

    /// A photo's row is its own node, and every container
    /// it sits in or is filed under is one [`containers`] lists, under the
    /// same uuid: in its folder, and filed under its keyword, its
    /// collection and the person in it.
    #[test]
    fn a_photo_points_at_the_containers_the_catalog_lists() {
        let image = ImageRow {
            id_global: "IMG-1".into(),
            root_absolute: Some(ROOT.into()),
            folder: Some("Enterprise/Bridge/".into()),
            folder_ids: vec![None, Some("F-BRIDGE".into())],
            filed: vec![
                Filed {
                    table: "AgLibraryKeyword",
                    path: vec![(1, "Places".into()), (2, "Risa".into())],
                },
                Filed {
                    table: "AgLibraryCollection",
                    path: vec![(10, "Away missions".into()), (12, "Risa".into())],
                },
            ],
            pictured: vec![4],
            ..ImageRow::default()
        };
        let t = of("lr", &image, Some("Enterprise-D"));
        let photo = crate::photo::uuid("lr", "IMG-1");
        let bridge = folder_id_uuid("lr", "F-BRIDGE");
        assert_eq!(t.own.uuid, photo);
        assert_eq!(t.own.parent_uuid.as_deref(), Some(bridge.as_str()));
        assert_eq!(t.own.place_uuid.as_deref(), Some(bridge.as_str()));
        let unders: Vec<&str> = t.filings.iter().map(|f| f.under_uuid.as_str()).collect();
        let kw = filed_uuid("lr", "AgLibraryKeyword", 2);
        let col = filed_uuid("lr", "AgLibraryCollection", 12);
        let picard = filed_uuid("lr", "AgLibraryKeyword", 4);
        assert_eq!(unders, [kw.as_str(), col.as_str(), picard.as_str()]);
        assert!(t.filings.iter().all(|f| f.document_uuid == photo));

        let listed: Vec<String> = containers("lr", &catalog(), Some("Enterprise-D"))
            .into_iter()
            .map(|n| n.uuid)
            .collect();
        for uuid in [&bridge, &kw, &col, &picard] {
            assert!(listed.contains(uuid), "{uuid} is a listed container");
        }
    }

    /// A photo with no root folder sits in the catalog itself.
    #[test]
    fn a_photo_with_no_folder_sits_in_the_catalog() {
        let t = of("lr", &ImageRow::default(), None);
        assert_eq!(t.own.place_uuid, Some(catalog_uuid("lr")));
        assert!(t.filings.is_empty());
    }

    /// A folder renamed or moved inside Lightroom keeps its catalog id, and
    /// so its node; it is named as it is now.
    #[test]
    fn a_folder_is_keyed_by_its_catalog_id_and_keeps_it_through_a_rename() {
        let listing = |root: &str, path: &str| Containers {
            roots: vec![RootFolder {
                id_local: 1,
                relative: None,
                folder_id: Some("F-TOP".into()),
                absolute: root.into(),
            }],
            folders: vec![FolderRow {
                root: 1,
                path: path.into(),
                id_global: "F-RISA".into(),
            }],
            ..Containers::default()
        };
        let folder = |c: &Containers| {
            containers("lr", c, None)
                .into_iter()
                .find(|n| n.upstream_id.as_deref() == Some("F-RISA"))
                .unwrap()
        };
        let before = folder(&listing(ROOT, "Risa/"));
        let after = folder(&listing("/Volumes/Archive/Pictures/", "Risa shore leave/"));
        assert_eq!(before.uuid, after.uuid, "a rename and a move keep the node");
        assert_eq!(before.uuid, folder_id_uuid("lr", "F-RISA"));
        assert_eq!(after.name.as_deref(), Some("Risa shore leave"));
    }

    /// Pointing a catalog at a folder replaces its `AgLibraryRootFolder`
    /// row and keeps the root's own `AgLibraryFolder` row, as test catalogs
    /// 02 and 03 show; the root's node and its photos' place stay put.
    #[test]
    fn a_root_folder_keeps_its_node_when_lightroom_replaces_its_row() {
        let listing = |root_local: i64, absolute: &str| Containers {
            roots: vec![RootFolder {
                id_local: root_local,
                relative: None,
                folder_id: Some("F-TOP".into()),
                absolute: absolute.into(),
            }],
            folders: vec![FolderRow {
                root: root_local,
                path: String::new(),
                id_global: "F-TOP".into(),
            }],
            ..Containers::default()
        };
        let root = |c: &Containers| {
            containers("lr", c, None)
                .into_iter()
                .find(|n| n.upstream_id.as_deref() == Some("F-TOP"))
                .unwrap()
        };
        let before = root(&listing(1167, ROOT));
        let after = root(&listing(1231, "/Volumes/Archive/Pictures/"));
        assert_eq!(before.uuid, after.uuid, "a new root row keeps the node");
        assert_eq!(before.uuid, folder_id_uuid("lr", "F-TOP"));
        assert_eq!(after.name.as_deref(), Some("Pictures"));
        let photo = ImageRow {
            id_global: "IMG-1".into(),
            root_folder_id: Some("F-TOP".into()),
            root_absolute: Some(ROOT.into()),
            ..ImageRow::default()
        };
        assert_eq!(of("lr", &photo, None).own.parent_uuid, Some(before.uuid));
    }

    /// A root with no `AgLibraryFolder` row of its own is keyed by its path.
    #[test]
    fn a_root_folder_with_no_folder_row_is_keyed_by_its_path() {
        let root = containers("lr", &catalog(), None)
            .into_iter()
            .find(|n| n.name.as_deref() == Some("Pictures"))
            .unwrap();
        assert_eq!(root.uuid, folder_uuid("lr", ROOT, ""));
        assert_eq!(root.upstream_id, None);
    }

    #[test]
    fn a_root_folder_is_named_for_the_last_part_of_its_path() {
        assert_eq!(root_name("/Users/picard/Pictures/"), "Pictures");
        assert_eq!(root_name("C:\\Photos\\Risa\\"), "Risa");
        assert_eq!(root_name("/"), "/");
    }
}
