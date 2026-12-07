//! The render half of the `claude` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_claude`].

pub mod kinds;
pub mod processor;
pub mod render;
