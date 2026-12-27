//! `datalib-etl-apple-photos-render` — a mirrored Apple Photos library's
//! photos and videos as the `NormalizedPhoto`s `photo-common` makes each a
//! node from, and its albums, keywords and people as places.

mod filed;
pub mod kinds;
pub mod organize;
mod photo;
pub mod processor;
