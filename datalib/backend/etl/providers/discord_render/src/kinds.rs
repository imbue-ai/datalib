//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

pub const DISCORD_CHANNEL: Kind = Kind::new("Discord Channel").found_by(NodeKey::Channel);
pub const DISCORD_CHAT: Kind = Kind::new("Discord Chat");
pub const DISCORD_MESSAGE: Kind = Kind::new("Discord Message");
pub const DISCORD_REACTION: Kind = Kind::new("Discord Reaction");
pub const DISCORD_SERVER: Kind = Kind::new("Discord Server").found_by(NodeKey::Org);
