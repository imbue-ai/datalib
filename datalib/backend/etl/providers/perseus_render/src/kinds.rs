//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const BOOK: Kind = Kind::new("Book");
pub const CHAPTER: Kind = Kind::new("Chapter");
pub const SECTION: Kind = Kind::new("Section");
/// Of a section in an edition that is aligned with another.
pub const SENTENCE: Kind = Kind::new("Sentence");
pub const EDITION: Kind = Kind::new("Edition");
pub const WORK: Kind = Kind::new("Work");
