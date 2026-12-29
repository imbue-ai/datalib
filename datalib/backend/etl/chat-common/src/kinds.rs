//! The kinds of row more than one chat source writes
//! (`datalib_schema::kinds`): what an AI chat's items are, whichever
//! assistant wrote them, so `kind:"LLM Response"` finds Claude's, ChatGPT's,
//! Claude Code's and Codex's alike; and Google Chat's, which a Takeout and
//! the API both write.

use datalib_schema::kinds::{Kind, NodeKey};

/// A conversation with an assistant, as Claude and ChatGPT both keep one.
pub const CHAT: Kind = Kind::new("Chat");
/// What the person typed.
pub const USER_INPUT: Kind = Kind::new("User Input");
/// What the model answered.
pub const LLM_RESPONSE: Kind = Kind::new("LLM Response");
/// What the model thought before answering.
pub const LLM_THINKING: Kind = Kind::new("LLM Thinking");
/// A tool the model called, or anything else the conversation holds.
pub const TOOL_CALL: Kind = Kind::new("Tool Call");
/// What a tool the model called gave back.
pub const TOOL_RESULT: Kind = Kind::new("Tool Result");
/// What the system wrote rather than a person, the model or a tool: a
/// system prompt, a harness's note that the context was compacted.
pub const SYSTEM: Kind = Kind::new("System");

/// A Google Chat group chat or direct message.
pub const GOOGLE_CHAT: Kind = Kind::new("Google Chat");
/// A named Google Chat space, which `channel:` finds by its name.
pub const GOOGLE_CHAT_SPACE: Kind = Kind::new("Google Chat Space").found_by(NodeKey::Channel);
pub const GOOGLE_CHAT_MESSAGE: Kind = Kind::new("Google Chat Message");
pub const GOOGLE_CHAT_REACTION: Kind = Kind::new("Google Chat Reaction");
