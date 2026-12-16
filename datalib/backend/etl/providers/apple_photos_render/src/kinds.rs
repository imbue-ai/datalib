//! The kinds of data node this crate writes (`datalib_schema::kinds`).
//! A photo's row is `photo-common`'s `Photo` or `Video`.

use datalib_schema::kinds::Kind;

pub const APPLE_PHOTOS_LIBRARY: Kind = Kind::new("Apple Photos Library");
pub const APPLE_PHOTOS_SECTION: Kind = Kind::new("Apple Photos Section");
pub const APPLE_PHOTOS_PHOTO: Kind = Kind::new("Apple Photos Photo");
pub const APPLE_PHOTOS_FOLDER: Kind = Kind::new("Apple Photos Folder");
pub const APPLE_PHOTOS_ALBUM: Kind = Kind::new("Apple Photos Album");
pub const APPLE_PHOTOS_SMART_ALBUM: Kind = Kind::new("Apple Photos Smart Album");
pub const APPLE_PHOTOS_KEYWORD: Kind = Kind::new("Apple Photos Keyword");
pub const APPLE_PHOTOS_PERSON: Kind = Kind::new("Apple Photos Person");
