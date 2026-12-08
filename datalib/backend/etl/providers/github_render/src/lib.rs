//! The render half of the `github` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_github`].

pub mod kinds;
pub mod processor;
pub mod render;
