//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const MESSAGES_CHAT: Kind = Kind::new("Messages Chat");
pub const MESSAGES_MESSAGE: Kind = Kind::new("Messages Message");
pub const MESSAGES_TAPBACK: Kind = Kind::new("Messages Tapback");
