//! `datalib-etl-photo-common` — the one place a `NormalizedPhoto` becomes
//! a document: its grid row, search terms and text, and the places of a
//! photo library it sits in, for every source of photos (Lightroom, Apple
//! Photos). A source's render crate reads its raw store into a
//! [`PhotoDoc`] and its containers into [`Places`]; what they become is
//! decided here (README.md).

pub mod document;
pub mod geo;
pub mod kinds;
pub mod pass;
pub mod places;
pub mod problems;
pub mod time;

pub use document::{build, document, terms, Built, PhotoDoc, PhotoSource, PATH_SEPARATOR};
pub use places::Places;
