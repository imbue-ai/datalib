//! Where a photo sits: in the library, which keeps no folders of files;
//! and filed under each album, keyword and person it has. The library
//! lists them under three places of its own, Albums, Keywords and People,
//! as Photos' sidebar does, with each album under the folders above it.
//! Every container is emitted once, from the library's own tables, empty
//! ones too ([`containers`]); a photo's row is its own node ([`of`]).
//! Albums, keywords and people are keyed by the uuid Photos mints for
//! each, which a rename keeps.

use datalib_etl_photo_common::places::{place, Places};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::node_filings::FilingRow;

use crate::kinds;
use crate::photo::{self, ENTITY_KIND};
use crate::read::{album_kind, Album, AssetRow, Library};

pub const KIND_LIBRARY: &str = "library";
const KIND_SECTION: &str = "section";
pub const KIND_ALBUM: &str = "album";
pub const KIND_KEYWORD: &str = "keyword";
pub const KIND_PERSON: &str = "person";

/// The source mirrors one library, which keeps no id of its own, so the
/// source is its key.
pub fn library_uuid(source_id: &str) -> String {
    photo::uuid(source_id, KIND_LIBRARY, source_id)
}

/// The places a library lists what it holds under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Albums,
    Keywords,
    People,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Section::Albums => "albums",
            Section::Keywords => "keywords",
            Section::People => "people",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Section::Albums => "Albums",
            Section::Keywords => "Keywords",
            Section::People => "People",
        }
    }
}

pub fn section_uuid(source_id: &str, section: Section) -> String {
    photo::uuid(source_id, KIND_SECTION, section.key())
}

/// The library's own node and where its sections sit.
fn library(places: &mut Places, source_id: &str, name: Option<&str>) -> Lineage {
    let node = place(
        library_uuid(source_id),
        source_id,
        kinds::APPLE_PHOTOS_LIBRARY,
        name.map(String::from),
    );
    places.put(node, &Lineage::top())
}

fn section(places: &mut Places, source_id: &str, at: &Lineage, s: Section) -> Lineage {
    let node = place(
        section_uuid(source_id, s),
        source_id,
        kinds::APPLE_PHOTOS_SECTION,
        Some(s.name().to_string()),
    );
    places.put(node, at)
}

/// The library's name: its bundle's, without `.photoslibrary`.
pub fn library_name(bundle: Option<&str>) -> Option<&str> {
    let file = bundle?.trim_end_matches('/').rsplit('/').next()?;
    Some(file.strip_suffix(".photoslibrary").unwrap_or(file)).filter(|n| !n.is_empty())
}

/// Every container of the library, once: the library, its three
/// sections, each folder and album, each keyword and each named person,
/// with or without a photo in it.
pub fn containers(source_id: &str, lib: &Library, name: Option<&str>) -> Vec<DataNodeRow> {
    let mut places = Places::default();
    let top = library(&mut places, source_id, name);
    let in_albums = section(&mut places, source_id, &top, Section::Albums);
    let in_keywords = section(&mut places, source_id, &top, Section::Keywords);
    let in_people = section(&mut places, source_id, &top, Section::People);
    for pk in lib.albums.keys() {
        places.chain(in_albums.clone(), album_chain(source_id, lib, *pk));
    }
    for keyword in lib.keywords.values() {
        let node = place(
            photo::uuid(source_id, KIND_KEYWORD, &keyword.uuid),
            source_id,
            kinds::APPLE_PHOTOS_KEYWORD,
            Some(keyword.title.clone()),
        )
        .upstream("ZKEYWORD", keyword.uuid.clone(), None);
        places.put(node, &in_keywords);
    }
    for person in lib.people.values() {
        let node = place(
            photo::uuid(source_id, KIND_PERSON, &person.uuid),
            source_id,
            kinds::APPLE_PHOTOS_PERSON,
            Some(person.name.clone()),
        )
        .upstream("ZPERSON", person.uuid.clone(), None);
        places.put(node, &in_people);
    }
    places.into_nodes()
}

/// An album or folder and the folders above it, top first, as Photos
/// lists them. The untitled folder at the top of the list is the Albums
/// section itself, and an album with no folder sits there too. `None` for
/// an untitled album or folder, or one whose folders do not reach the top.
pub fn album_path(lib: &Library, album: i64) -> Option<Vec<&Album>> {
    let mut path = Vec::new();
    let mut at = Some(album);
    // A folder cannot hold itself, but the mirror is not ours to trust:
    // the walk stops after as many steps as there are albums.
    for _ in 0..=lib.albums.len() {
        let Some(pk) = at else {
            path.reverse();
            return Some(path);
        };
        let a = lib.albums.get(&pk)?;
        if a.kind == album_kind::TOP {
            path.reverse();
            return (!path.is_empty()).then_some(path);
        }
        a.title.as_ref()?;
        path.push(a);
        at = a.parent;
    }
    None
}

fn album_chain(source_id: &str, lib: &Library, album: i64) -> Vec<DataNodeRow> {
    let Some(path) = album_path(lib, album) else {
        return Vec::new();
    };
    path.into_iter()
        .map(|a| {
            let kind = match a.kind {
                album_kind::FOLDER => kinds::APPLE_PHOTOS_FOLDER,
                album_kind::SMART_ALBUM => kinds::APPLE_PHOTOS_SMART_ALBUM,
                _ => kinds::APPLE_PHOTOS_ALBUM,
            };
            place(
                photo::uuid(source_id, KIND_ALBUM, &a.uuid),
                source_id,
                kind,
                a.title.clone(),
            )
            .upstream("ZGENERICALBUM", a.uuid.clone(), None)
        })
        .collect()
}

pub struct Tree {
    /// The photo's own node, which its row is.
    pub own: DataNodeRow,
    pub filings: Vec<FilingRow>,
}

/// A photo's own node, in the library, and what it is filed under. The
/// containers are [`containers`]'s; this mints their uuids the same way,
/// to point at them.
pub fn of(source_id: &str, asset: &AssetRow, lib: &Library) -> Tree {
    let md = &photo::uuid(source_id, ENTITY_KIND, &asset.uuid);
    let in_library = Lineage::top().below(&place(
        library_uuid(source_id),
        source_id,
        kinds::APPLE_PHOTOS_LIBRARY,
        None,
    ));
    let own = DataNodeRow::new(md, md, source_id, kinds::APPLE_PHOTOS_PHOTO)
        .upstream(ENTITY_KIND, asset.uuid.clone(), None)
        .read_together()
        .under(&in_library);
    let albums = asset
        .albums
        .iter()
        .filter_map(|pk| album_path(lib, *pk)?.pop())
        .map(|a| photo::uuid(source_id, KIND_ALBUM, &a.uuid));
    let keywords = asset
        .keywords
        .iter()
        .filter_map(|pk| lib.keywords.get(pk))
        .map(|k| photo::uuid(source_id, KIND_KEYWORD, &k.uuid));
    let people = asset
        .people
        .iter()
        .filter_map(|pk| lib.people.get(pk))
        .map(|p| photo::uuid(source_id, KIND_PERSON, &p.uuid));
    let filings = albums
        .chain(keywords)
        .chain(people)
        .map(|under| FilingRow::new(md, md, under))
        .collect();
    Tree { own, filings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::{Keyword, Person};

    fn lib() -> Library {
        let album = |uuid: &str, kind, parent, title: Option<&str>| Album {
            uuid: uuid.into(),
            kind,
            title: title.map(String::from),
            parent,
        };
        Library {
            albums: [
                (50, album("TOP", album_kind::TOP, None, None)),
                (
                    51,
                    album("BRIDGE", album_kind::ALBUM, Some(50), Some("Bridge crew")),
                ),
                (
                    52,
                    album("TEN", album_kind::ALBUM, Some(53), Some("Ten Forward")),
                ),
                (
                    53,
                    album("OFF", album_kind::FOLDER, Some(50), Some("Off duty")),
                ),
                (
                    54,
                    album("AWAY", album_kind::FOLDER, Some(50), Some("Away missions")),
                ),
                (
                    56,
                    album(
                        "STARS",
                        album_kind::SMART_ALBUM,
                        Some(50),
                        Some("Favorites"),
                    ),
                ),
            ]
            .into(),
            keywords: [(
                401,
                Keyword {
                    uuid: "KW".into(),
                    title: "Bridge".into(),
                },
            )]
            .into(),
            people: [(
                81,
                Person {
                    uuid: "PICARD".into(),
                    name: "Jean-Luc Picard".into(),
                },
            )]
            .into(),
            ..Library::default()
        }
    }

    /// Every container the library lists is a node, a photo in it or
    /// not: the empty Away missions folder, a smart album; an album under
    /// the folder it is in; the untitled top folder is the Albums section.
    #[test]
    fn every_container_the_library_lists_is_a_node() {
        let nodes = containers("ap", &lib(), Some("Enterprise"));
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
                row("Apple Photos Album", "Bridge crew", Some("Albums")),
                row("Apple Photos Album", "Ten Forward", Some("Off duty")),
                row("Apple Photos Folder", "Away missions", Some("Albums")),
                row("Apple Photos Folder", "Off duty", Some("Albums")),
                row("Apple Photos Keyword", "Bridge", Some("Keywords")),
                row("Apple Photos Library", "Enterprise", None),
                row("Apple Photos Person", "Jean-Luc Picard", Some("People")),
                row("Apple Photos Section", "Albums", Some("Enterprise")),
                row("Apple Photos Section", "Keywords", Some("Enterprise")),
                row("Apple Photos Section", "People", Some("Enterprise")),
                row("Apple Photos Smart Album", "Favorites", Some("Albums")),
            ]
        );
        assert!(nodes.iter().all(|n| n.is_place && !n.read_together));
    }

    /// A photo's row is its own node in the library, filed under each
    /// album, keyword and person it has, each a container [`containers`]
    /// lists under the same uuid.
    #[test]
    fn a_photo_points_at_the_containers_the_library_lists() {
        let lib = lib();
        let asset = AssetRow {
            uuid: "IMG-1".into(),
            albums: vec![51, 52],
            keywords: vec![401],
            people: vec![81],
            ..AssetRow::default()
        };
        let t = of("ap", &asset, &lib);
        let md = photo::uuid("ap", ENTITY_KIND, "IMG-1");
        assert_eq!((&t.own.uuid, t.own.read_together), (&md, true));
        assert_eq!(t.own.place_uuid, Some(library_uuid("ap")));
        let listed: Vec<String> = containers("ap", &lib, None)
            .into_iter()
            .map(|n| n.uuid)
            .collect();
        assert_eq!(t.filings.len(), 4);
        for f in &t.filings {
            assert_eq!(f.owner_uuid, md);
            assert!(listed.contains(&f.under_uuid), "{} is listed", f.under_uuid);
        }
    }

    /// An album whose folders loop, or lead to one the library does not
    /// list, is left out rather than ending the render.
    #[test]
    fn an_album_whose_folders_do_not_reach_the_top_is_left_out() {
        let mut lib = lib();
        lib.albums.get_mut(&53).unwrap().parent = Some(52);
        assert_eq!(album_path(&lib, 52), None);
        lib.albums.get_mut(&53).unwrap().parent = Some(99);
        assert_eq!(album_path(&lib, 52), None);
        assert!(album_path(&lib, 51).is_some());
    }

    #[test]
    fn the_library_is_named_for_its_bundle() {
        assert_eq!(
            library_name(Some("/Users/picard/Pictures/Enterprise.photoslibrary/")),
            Some("Enterprise")
        );
        assert_eq!(library_name(None), None);
    }
}
