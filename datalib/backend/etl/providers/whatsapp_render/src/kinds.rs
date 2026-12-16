//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const WHATSAPP_CHAT: Kind = Kind::new("WhatsApp Chat");
pub const WHATSAPP_MESSAGE: Kind = Kind::new("WhatsApp Message");
pub const WHATSAPP_REACTION: Kind = Kind::new("WhatsApp Reaction");
