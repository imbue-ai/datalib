//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const COMMENT: Kind = Kind::new("Comment");
pub const GITHUB_PR: Kind = Kind::new("GitHub PR");
pub const MESSAGE: Kind = Kind::new("Message");
pub const REACTION: Kind = Kind::new("Reaction");
pub const REVIEW_COMMENT: Kind = Kind::new("Review Comment");
