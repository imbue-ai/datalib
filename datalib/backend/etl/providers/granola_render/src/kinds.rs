//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const GRANOLA_MEETING: Kind = Kind::new("Granola meeting");
pub const GRANOLA_INVITATION: Kind = Kind::new("Granola invitation");
pub const GRANOLA_SUMMARY: Kind = Kind::new("Granola summary");
pub const GRANOLA_NOTES: Kind = Kind::new("Granola notes");
pub const GRANOLA_TRANSCRIPT_LINE: Kind = Kind::new("Granola transcript line");
/// Granola has no reactions; chat-common's profile names a kind for them.
pub const GRANOLA_REACTION: Kind = Kind::new("Granola reaction");
