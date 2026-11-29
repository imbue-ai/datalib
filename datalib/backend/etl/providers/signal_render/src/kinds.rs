//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const SIGNAL_CHAT: Kind = Kind::new("Signal Chat");
pub const SIGNAL_MESSAGE: Kind = Kind::new("Signal Message");
pub const SIGNAL_REACTION: Kind = Kind::new("Signal Reaction");
