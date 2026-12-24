//! The render half of the `calendar` provider. Each service's reader
//! (`google`, `ics`, `calendly`) turns one raw row into
//! [`datalib_etl_render::event::Event`]s; `organize` makes them nodes,
//! and `occurrences` lists a series' dates.

mod calendly;
mod google;
mod html;
mod ics;
mod ids;
pub mod occurrences;
pub mod organize;
pub mod processor;
