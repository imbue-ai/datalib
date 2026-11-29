//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const LINKEDIN_SKILLS: Kind = Kind::new("LinkedIn Skills");
pub const LINKEDIN_SKILL: Kind = Kind::new("LinkedIn Skill");
pub const LINKEDIN_CHAT: Kind = Kind::new("LinkedIn Chat");
pub const LINKEDIN_MESSAGE: Kind = Kind::new("LinkedIn Message");
pub const LINKEDIN_POST: Kind = Kind::new("LinkedIn post");
pub const LINKEDIN_POST_MESSAGE: Kind = Kind::new("LinkedIn Post Message");
pub const LINKEDIN_POST_REACTION: Kind = Kind::new("LinkedIn Post Reaction");
pub const LINKEDIN_REACTION: Kind = Kind::new("LinkedIn Reaction");
