//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const SHARED_DRIVE: Kind = Kind::new("Shared Drive");

pub const GOOGLE_DOC: Kind = Kind::new("Google Doc");
pub const GOOGLE_DOC_COMMENT: Kind = Kind::new("Google Doc Comment");

pub const GOOGLE_SHEET: Kind = Kind::new("Google Sheet");
pub const GOOGLE_SHEET_COMMENT: Kind = Kind::new("Google Sheet Comment");

pub const GOOGLE_SLIDES: Kind = Kind::new("Google Slides");
/// One slide of a deck.
pub const SLIDE: Kind = Kind::new("Slide");
pub const GOOGLE_SLIDES_COMMENT: Kind = Kind::new("Google Slides Comment");
