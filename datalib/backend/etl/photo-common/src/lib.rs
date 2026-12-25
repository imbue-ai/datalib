//! `datalib-etl-photo-common` — the one place a `NormalizedPhoto` becomes
//! a node, for every source of photos (Lightroom, Apple Photos): its row,
//! search terms and text, and the places of a photo library it sits in. A
//! source's render crate reads its raw rows into a [`PhotoDoc`]; what that
//! becomes is decided here (README.md).

pub mod document;
pub mod geo;
pub mod kinds;
pub mod places;
pub mod problems;
pub mod rows;
pub mod time;

pub use document::{terms, PhotoDoc, PATH_SEPARATOR};
pub use places::{PhotoSource, Section};
