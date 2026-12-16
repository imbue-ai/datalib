//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

pub const TODOIST_SECTION: Kind = Kind::new("Todoist Section");

pub const TODOIST_PROJECT: Kind = Kind::new("Todoist Project").found_by(NodeKey::Project);
pub const TODOIST_TASK: Kind = Kind::new("Todoist Task");
pub const TODOIST_COMMENT: Kind = Kind::new("Todoist Comment");
