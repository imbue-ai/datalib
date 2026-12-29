//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

pub const EMAIL: Kind = Kind::new("Email");
pub const EMAIL_ACCOUNT: Kind = Kind::new("Email Account").found_by(NodeKey::Account);
pub const EMAIL_REACTION: Kind = Kind::new("Email Reaction");
pub const EMAIL_THREAD: Kind = Kind::new("Email Thread");
pub const EMAIL_LABEL: Kind = Kind::new("Email Label");
pub const GOOGLE_TALK_MESSAGE: Kind = Kind::new("Google Talk Message");
