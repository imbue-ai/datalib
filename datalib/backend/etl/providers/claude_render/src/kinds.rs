//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const CLAUDE_REACTION: Kind = Kind::new("Claude Reaction");
pub const PROJECT: Kind = Kind::new("Project");
pub const PROJECT_KNOWLEDGE: Kind = Kind::new("Project Knowledge");
pub const PROJECT_DESCRIPTION: Kind = Kind::new("Project Description");
pub const PROJECT_INSTRUCTIONS: Kind = Kind::new("Project Instructions");
