//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const SMS_CONVERSATION: Kind = Kind::new("SMS Conversation");
pub const SMS_MESSAGE: Kind = Kind::new("SMS Message");
pub const SMS_REACTION: Kind = Kind::new("SMS Reaction");
