//! What each node says, from the raw rows it was given.

pub mod comments;
pub(crate) mod enhanced;
pub mod people;
// The step asks for this path's `RENDER_VERSION`.
#[allow(clippy::module_inception)]
pub mod render;
pub mod tree;
