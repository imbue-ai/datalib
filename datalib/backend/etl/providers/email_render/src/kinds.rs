//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const EMAIL: Kind = Kind::new("Email");
pub const EMAIL_ACCOUNT: Kind = Kind::new("Email Account");
pub const EMAIL_REACTION: Kind = Kind::new("Email Reaction");
pub const EMAIL_THREAD: Kind = Kind::new("Email Thread");
pub const EMAIL_LABEL: Kind = Kind::new("Email Label");
