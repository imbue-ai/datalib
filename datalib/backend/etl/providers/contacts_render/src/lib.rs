//! The render half of the `contacts` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_contacts`].

pub mod kinds;
pub mod processor;
pub mod render;
