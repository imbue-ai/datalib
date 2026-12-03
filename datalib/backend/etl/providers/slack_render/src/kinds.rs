//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

pub const SLACK_DMS: Kind = Kind::new("Slack DMs");
pub const SLACK_MESSAGE: Kind = Kind::new("Slack Message");
pub const SLACK_REACTION: Kind = Kind::new("Slack Reaction");
pub const SLACK_THREAD: Kind = Kind::new("Slack Thread");
pub const SLACK_WORKSPACE: Kind = Kind::new("Slack Workspace").found_by(NodeKey::Org);
pub const SLACK_DM: Kind = Kind::new("Slack DM");
pub const SLACK_CHANNEL: Kind = Kind::new("Slack Channel").found_by(NodeKey::Channel);
