//! The kinds of row every photo source writes (`datalib_schema::kinds`).
//! The containers a library holds photos in are each source's own.

use datalib_schema::kinds::Kind;

pub const PHOTO: Kind = Kind::new("Photo");
pub const VIDEO: Kind = Kind::new("Video");
