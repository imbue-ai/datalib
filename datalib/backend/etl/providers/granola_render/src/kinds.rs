//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const GRANOLA_MEETING: Kind = Kind::new("Granola Meeting");
pub const GRANOLA_INVITATION: Kind = Kind::new("Granola Invitation");
pub const GRANOLA_SUMMARY: Kind = Kind::new("Granola Summary");
pub const GRANOLA_NOTES: Kind = Kind::new("Granola Notes");
pub const GRANOLA_TRANSCRIPT_LINE: Kind = Kind::new("Granola Transcript Line");
/// Granola has no reactions; chat-common's profile names a kind for them.
pub const GRANOLA_REACTION: Kind = Kind::new("Granola Reaction");
