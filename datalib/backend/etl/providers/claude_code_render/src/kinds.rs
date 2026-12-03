//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};
pub const CLAUDE_CODE_PROJECT: Kind = Kind::new("Claude Code Project").found_by(NodeKey::Project);
pub const CLAUDE_CODE_REACTION: Kind = Kind::new("Claude Code Reaction");
pub const CLAUDE_CODE_SESSION: Kind = Kind::new("Claude Code Session");
pub const SYSTEM: Kind = Kind::new("system");
pub const AGENT_PROMPT: Kind = Kind::new("Agent Prompt");
