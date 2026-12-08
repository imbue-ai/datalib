//! Render half of the `apple_photos` provider: a mirrored library's photos
//! and videos as the `NormalizedPhoto`s `photo-common` makes each a
//! document from, and its albums, keywords and people as places. No
//! markdown is written (`apple_photos/INGEST.md` §"Rendering").

pub mod kinds;
pub mod photo;
pub mod processor;
pub mod read;
pub mod tree;
