//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};
pub const GITLAB_INLINE_NOTE: Kind = Kind::new("GitLab Inline Note");
pub const GITLAB_MR: Kind = Kind::new("GitLab MR");
pub const GITLAB_PROJECT: Kind = Kind::new("GitLab Project").found_by(NodeKey::Project);
pub const GITLAB_DISCUSSION_NOTE: Kind = Kind::new("GitLab Discussion Note");
/// A part of an MR's document: its opening, its description, a list's
/// heading, a thread of inline notes.
pub const GITLAB_MR_PART: Kind = Kind::new("GitLab MR Part");
