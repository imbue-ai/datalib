//! Perseus TEI XML → `datalib_nodes`, and what each says as blocks.

pub mod align;
pub mod parse;
// `render/render.rs` inside `render/` is the layout several render crates
// share, not an accident: the directory is the render stage, and the
// file is the rendering step within it, beside `parse.rs`. Allowed
// here rather than repo-wide so an unintentional inception elsewhere
// still fails the build.
#[allow(clippy::module_inception)]
pub mod render;
mod tree;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 22;
