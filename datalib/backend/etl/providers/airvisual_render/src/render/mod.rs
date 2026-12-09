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

/// Bump when the rendered markdown layout or the grid
/// row shape changes enough that an existing page must be
/// re-rendered. Stamped onto the `node_renders` row AND into the render
/// cursor's `params`, so a bump invalidates the "HEAD unchanged → skip"
/// fast path too.
/// v2: ids moved to `datalib_id`'s v8 layout (none carries a stamp
///     here, but the layout changed under them).
/// v7: every stamp on a page is a `<time>`.
/// v8: a reading is at its real time, not the device's local clock read as
///     UTC.
/// v9: a device's box is a part of the page (`PAGE_PART`), drawn flat.
/// v10: a reading's time, which names no clock, is written `Z`.
/// v11: a device's row has no `author`; its name is its `channel`.
pub const RENDER_VERSION: u32 = 11;
