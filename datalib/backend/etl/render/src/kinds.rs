//! The kinds of row and data node more than one source writes with no
//! closer crate to share (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

/// A folder on disk or in a drive: PDF's and Google Drive's alike.
pub const FOLDER: Kind = Kind::new("Folder");

/// Something a step could not fully do, under the node it is about
/// (`crate::problem`).
pub const PROBLEM: Kind = Kind::new("Problem");
