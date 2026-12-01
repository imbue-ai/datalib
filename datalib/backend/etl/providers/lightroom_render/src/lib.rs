//! Render half of the `lightroom` provider: a grid row per photo and
//! video in a mirrored catalog, and the `NormalizedPhoto` the photos
//! applet draws it from. No markdown is written.

pub mod kinds;
pub mod photo;
pub mod processor;
pub mod read;
pub mod tree;
pub mod xmp;
