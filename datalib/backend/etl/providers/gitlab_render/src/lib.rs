//! The render half of the `gitlab` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_gitlab`].

pub mod kinds;
pub mod processor;
pub mod render;
