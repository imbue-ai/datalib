//! YoLink render: the whole raw store collapses into **one** markdown
//! document — a summary of everything non-timeseries the store knows,
//! plus a chart per physical quantity, each device a series on its
//! quantity's chart, drawn from the time-series store.

pub mod parse;
// `render/render.rs` inside `render/` is the repo-wide stage layout, not
// an accident — see the same allow in the perseus provider.
#[allow(clippy::module_inception)]
pub mod render;
pub mod time_series;
pub mod units;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 13;
