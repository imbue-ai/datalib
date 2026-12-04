//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const SHARED_DRIVE: Kind = Kind::new("Shared Drive");

pub const GOOGLE_DOC: Kind = Kind::new("Google Doc");
pub const GOOGLE_DOC_COMMENT: Kind = Kind::new("Google Doc Comment");
