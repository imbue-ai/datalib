//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};
pub const CODEX_PROJECT: Kind = Kind::new("Codex Project").found_by(NodeKey::Project);
pub const CODEX_REACTION: Kind = Kind::new("Codex Reaction");
pub const CODEX_THREAD: Kind = Kind::new("Codex Thread");
pub const SYSTEM: Kind = Kind::new("System");
