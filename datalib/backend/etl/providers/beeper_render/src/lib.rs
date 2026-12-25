//! The render half of the `beeper` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_beeper`].

pub mod ids;
pub mod kinds;
pub mod network;
pub mod organize;
mod people;
pub mod processor;
mod raw;
mod render;
