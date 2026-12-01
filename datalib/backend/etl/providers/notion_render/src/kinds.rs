//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const NOTION_COMMENT: Kind = Kind::new("Notion Comment");
pub const NOTION_COMMENT_THREAD: Kind = Kind::new("Notion Comment Thread");
pub const NOTION_DATABASE: Kind = Kind::new("Notion database");
pub const NOTION_PAGE: Kind = Kind::new("Notion Page");
