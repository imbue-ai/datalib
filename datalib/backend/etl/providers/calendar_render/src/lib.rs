//! The render half of the `calendar` provider. Each service's reader
//! (`google`, `ics`, `calendly`) turns one raw row into
//! [`datalib_etl_calendar_common::Event`]s; `organize` makes them nodes,
//! and `occurrences` lists a series' dates.

pub mod calendly;
pub mod google;
pub mod html;
pub mod ics;
pub mod ids;
pub mod occurrences;
pub mod organize;
pub mod processor;
