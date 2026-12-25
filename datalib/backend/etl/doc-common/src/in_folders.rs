//! The folders of a source that reads a tree of files, which only its
//! files' paths say: a function that reads each path alone writes
//! [`above`] it to [`IN_FOLDERS`], and one run once for each
//! [`FOLDERS`] makes the folder's [`node`].

use anyhow::Result;
use datalib_etl_organize::{text, NodeParts, Row, Table, Units};
use datalib_etl_render::folders;
use datalib_id::{composite_key, Identity};
use datalib_schema::providers::Provider;

/// A row for each folder a file is in, at any depth.
pub static IN_FOLDERS: Table = Table {
    name: "organize_in_folders",
    key: "id",
    columns: &[text("folder").indexed()],
};
pub const FOLDERS: Units = Units::Values(&IN_FOLDERS, "folder");

/// The rows of the file at `path`, relative to the source's root.
pub fn above(path: &str) -> impl Iterator<Item = Row> + '_ {
    path.match_indices('/').map(move |(at, _)| {
        let folder = &path[..at];
        let row = IN_FOLDERS.row(composite_key(&[path, folder]));
        row.set("folder", folder.to_string())
    })
}

/// `id` mints a folder's id from its path, as [`folders`] says.
pub fn node(
    source_id: &str,
    provider: Provider,
    source_label: &str,
    folder: &str,
    id: &impl Fn(&str) -> Identity,
) -> Result<Vec<NodeParts>> {
    folders::nodes(source_id, &[folder.to_string()], id)
        .iter()
        .map(|node| NodeParts::place(node, provider, source_label))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_in_each_folder_on_the_way_to_it() {
        let of = |path| {
            above(path)
                .map(|row| row.get("folder").unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of("Missions/Borg/wolf359.pdf"),
            ["Missions", "Missions/Borg"]
        );
        assert!(of("wolf359.pdf").is_empty());
    }
}
