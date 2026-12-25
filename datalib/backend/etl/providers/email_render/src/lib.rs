//! The render half of the `email` provider: raw store -> markdown and
//! `datalib_nodes`. The download half is [`datalib_etl_email`].

pub mod body;
mod eml;
mod google_talk;
pub mod kinds;
mod labels;
mod mentions;
pub mod organize;
mod padding;
pub mod processor;
mod raw;
pub mod render;

pub use datalib_etl_email::ingest::ids;
