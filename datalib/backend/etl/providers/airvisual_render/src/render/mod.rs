//! AirVisual render: the whole raw store collapses into **one** markdown
//! document — a summary per device, plus a chart per physical quantity,
//! each device (and each measurement within the quantity) a series,
//! drawn from the time-series store.

pub mod parse;
// `render/render.rs` inside `render/` is the layout every provider's
// render crate shares, not an accident. Allowed here rather than
// repo-wide so a module named like its parent anywhere else still fails
// clippy's `module_inception`.
#[allow(clippy::module_inception)]
pub mod render;
pub mod time_series;
pub mod units;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 12;
