//! The render half of the `slack` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_slack`].

pub mod kinds;
pub mod organize;
pub mod processor;
pub mod render;
