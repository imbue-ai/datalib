//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const LIGHTROOM_CATALOG: Kind = Kind::new("Lightroom Catalog");
pub const LIGHTROOM_PHOTO: Kind = Kind::new("Lightroom Photo");
pub const LIGHTROOM_SECTION: Kind = Kind::new("Lightroom Section");
pub const PHOTO: Kind = Kind::new("Photo");

pub const LIGHTROOM_PERSON: Kind = Kind::new("Lightroom Person");
pub const LIGHTROOM_SMART_COLLECTION: Kind = Kind::new("Lightroom Smart Collection");
pub const LIGHTROOM_FOLDER: Kind = Kind::new("Lightroom Folder");
pub const LIGHTROOM_KEYWORD: Kind = Kind::new("Lightroom Keyword");
pub const LIGHTROOM_PUBLISHED_COLLECTION: Kind = Kind::new("Lightroom Published Collection");
pub const LIGHTROOM_COLLECTION: Kind = Kind::new("Lightroom Collection");
pub const VIDEO: Kind = Kind::new("Video");
