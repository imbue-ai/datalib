//! The render half of the `whatsapp` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_whatsapp`].

mod body;
pub mod ids;
pub mod kinds;
pub mod organize;
mod people;
pub mod processor;
mod raw;
mod render;
