//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};
pub const FACEBOOK_PHOTO: Kind = Kind::new("Facebook Photo");
pub const FACEBOOK_REACTION: Kind = Kind::new("Facebook Reaction");
pub const FACEBOOK_POST_VERSION: Kind = Kind::new("Facebook Post Version");
pub const FACEBOOK_COMMENT_VERSION: Kind = Kind::new("Facebook Comment Version");
pub const FACEBOOK_COMMENTS: Kind = Kind::new("Facebook Comments");
pub const FACEBOOK_COMMENT: Kind = Kind::new("Facebook Comment");
pub const FACEBOOK_REACTIONS: Kind = Kind::new("Facebook Reactions");
pub const FACEBOOK_ALBUM: Kind = Kind::new("Facebook Album");
pub const FACEBOOK_ALBUM_MESSAGE: Kind = Kind::new("Facebook Album Message");
pub const FACEBOOK_CONVERSATION: Kind = Kind::new("Facebook Conversation");
pub const FACEBOOK_MESSAGE: Kind = Kind::new("Facebook Message");
pub const FACEBOOK_POST: Kind = Kind::new("Facebook Post");
pub const FACEBOOK_POST_MESSAGE: Kind = Kind::new("Facebook Post Message");
pub const FACEBOOK_INBOX: Kind = Kind::new("Facebook Inbox").found_by(NodeKey::Project);
pub const FACEBOOK_GROUP: Kind = Kind::new("Facebook Group").found_by(NodeKey::Project);
