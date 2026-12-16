//! The kinds of row and data node more than one source writes with no
//! closer crate to share (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

/// A folder on disk or in a drive: PDF's and Google Drive's alike.
pub const FOLDER: Kind = Kind::new("Folder");

/// A heading in a note or a page, and the part of it the heading opens:
/// Markdown's, Notion's and a Google Doc's alike.
pub const HEADING: Kind = Kind::new("Heading");

/// Something a step could not fully do, under the node it is about
/// (`crate::problem`).
pub const PROBLEM: Kind = Kind::new("Problem");

/// The rows the grid index makes from the config's entries
/// (`crate::grid_index::config_nodes`): an area of the Library, a group
/// that is a source, a comparison or an index, one of its steps, and a
/// source's data.
pub const AREA: Kind = Kind::new("Area");
pub const SOURCE: Kind = Kind::new("Source");
pub const COMPARISON: Kind = Kind::new("Comparison");
pub const INDEX: Kind = Kind::new("Index");
pub const STEP: Kind = Kind::new("Step");
pub const SOURCE_DATA: Kind = Kind::new("Source Data");

/// What a document shows above its first part, and a named part of a
/// document that is no record of the source's own, as nodes
/// (`crate::parts`).
pub const OPENING: Kind = Kind::new("Opening");
pub const PART: Kind = Kind::new("Part");
