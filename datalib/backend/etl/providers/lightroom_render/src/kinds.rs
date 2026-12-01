//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const LIGHTROOM_CATALOG: Kind = Kind::new("Lightroom catalog");
pub const LIGHTROOM_PHOTO: Kind = Kind::new("Lightroom photo");
pub const LIGHTROOM_SECTION: Kind = Kind::new("Lightroom section");
pub const PHOTO: Kind = Kind::new("Photo");

pub const LIGHTROOM_PERSON: Kind = Kind::new("Lightroom person");
pub const LIGHTROOM_SMART_COLLECTION: Kind = Kind::new("Lightroom smart collection");
pub const LIGHTROOM_FOLDER: Kind = Kind::new("Lightroom folder");
pub const LIGHTROOM_KEYWORD: Kind = Kind::new("Lightroom keyword");
pub const LIGHTROOM_PUBLISHED_COLLECTION: Kind = Kind::new("Lightroom published collection");
pub const LIGHTROOM_COLLECTION: Kind = Kind::new("Lightroom collection");
pub const VIDEO: Kind = Kind::new("Video");
