//! `datalib-etl-lightroom-render` — a mirrored Lightroom catalog's photos
//! and videos as the `NormalizedPhoto`s `photo-common` makes each a node
//! from, and its folders, keywords, people and collections as places.

mod folders;
pub mod kinds;
pub mod organize;
mod photo;
pub mod processor;
mod trees;
mod xmp;
