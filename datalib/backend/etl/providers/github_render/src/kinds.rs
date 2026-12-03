//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};
pub const GITHUB_PR: Kind = Kind::new("GitHub PR");
pub const GITHUB_REPOSITORY: Kind = Kind::new("GitHub repository").found_by(NodeKey::Project);

pub const GITHUB_PR_COMMENT: Kind = Kind::new("GitHub PR Comment");
pub const GITHUB_REVIEW: Kind = Kind::new("GitHub Review");
pub const GITHUB_REVIEW_COMMENT: Kind = Kind::new("GitHub Review Comment");
