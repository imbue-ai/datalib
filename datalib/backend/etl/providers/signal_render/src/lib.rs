//! The render half of the `signal` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_signal`].

pub mod kinds;
pub mod processor;
pub mod render;
