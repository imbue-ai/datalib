//! The render half of the `markdown` provider: each note as a document,
//! its headings as nodes in it, and the folders it is in (TRANSLATE.md).
//! The download half is [`datalib_etl_markdown`].

pub mod headings;
pub mod ids;
pub mod kinds;
pub mod links;
pub mod markers;
pub mod note;
pub mod organize;
pub mod processor;
pub mod vault;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are made again.
pub const RENDER_VERSION: u32 = 15;
