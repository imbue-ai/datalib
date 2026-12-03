//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

pub const CHATGPT_REACTION: Kind = Kind::new("ChatGPT Reaction");
pub const CHATGPT_PROJECT: Kind = Kind::new("ChatGPT Project").found_by(NodeKey::Project);
pub const CUSTOM_GPT: Kind = Kind::new("Custom GPT");
