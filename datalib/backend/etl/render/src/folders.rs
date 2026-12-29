//! The folders of a source that reads a tree of files, as nodes of the
//! Library tree: each folder a place under the folder its path is in, and
//! a file in the folder its path says. `id` mints a folder's id from its
//! root-relative path (`Missions/Borg`), in the source's own namespace:
//! the folders are what the paths say, so the path is the key, and a
//! folder renamed on disk is a new one.

use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::node_filings::FilingRow;

use crate::problem::NodeName;

fn in_folder(dir: Option<&str>, id: &impl Fn(&str) -> Identity) -> Lineage {
    let uuid = dir.map(|d| id(d).uuid);
    Lineage {
        parent_uuid: uuid.clone(),
        place_uuid: uuid,
    }
}

/// Where the file at `path` sits: in its folder, or at the top when it
/// is at the root.
pub fn of_file(path: &str, id: &impl Fn(&str) -> Identity) -> Lineage {
    in_folder(path.rsplit_once('/').map(|(dir, _file)| dir), id)
}

/// The folders the file at `path` is in, nearest first, for a file that
/// may have no node of its own.
pub fn above_file(path: &str, id: &impl Fn(&str) -> Identity) -> Vec<NodeName> {
    std::iter::successors(path.rsplit_once('/'), |(dir, _)| dir.rsplit_once('/'))
        .map(|(dir, _)| id(dir).into())
        .collect()
}

/// The document `uuid`, which sits `at` the folder of its first path, filed
/// under the folder of each of its `others`, so that each lists it.
pub fn filings<'a>(
    uuid: &str,
    at: &Lineage,
    others: impl Iterator<Item = &'a str>,
    id: &impl Fn(&str) -> Identity,
) -> Vec<FilingRow> {
    let folders = others.filter_map(|path| of_file(path, id).parent_uuid);
    let folders: std::collections::BTreeSet<String> = folders
        .filter(|folder| at.parent_uuid.as_ref() != Some(folder))
        .collect();
    let filed = folders.iter();
    filed
        .map(|under| FilingRow::new(uuid, uuid, under))
        .collect()
}

/// The node of each of `paths`, which hold their parents
/// (`datalib_etl_files::folders::above`).
pub fn nodes(
    source_id: &str,
    paths: &[String],
    id: &impl Fn(&str) -> Identity,
) -> Vec<DataNodeRow> {
    paths
        .iter()
        .map(|path| {
            let own = id(path);
            let (parent, name) = match path.rsplit_once('/') {
                Some((parent, name)) => (Some(parent), name),
                None => (None, path.as_str()),
            };
            DataNodeRow::new(own.uuid, source_id, crate::kinds::FOLDER)
                .named(Some(name.to_string()))
                .upstream(own.entity_kind, own.natural_key, None)
                .place()
                .under(&in_folder(parent, id))
        })
        .collect()
}
