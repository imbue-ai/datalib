//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};
pub const GITHUB_PR: Kind = Kind::new("GitHub PR");
pub const GITHUB_REPOSITORY: Kind = Kind::new("GitHub Repository").found_by(NodeKey::Project);

pub const GITHUB_PR_COMMENT: Kind = Kind::new("GitHub PR Comment");
pub const GITHUB_REVIEW: Kind = Kind::new("GitHub Review");
pub const GITHUB_REVIEW_COMMENT: Kind = Kind::new("GitHub Review Comment");
/// A part of a PR's document: its opening, its description, a list's
/// heading, a thread of inline comments.
pub const GITHUB_PR_PART: Kind = Kind::new("GitHub PR Part");
