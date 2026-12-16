//! The render half of the `notion` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_notion`].

pub mod kinds;
pub mod processor;
pub mod render;
