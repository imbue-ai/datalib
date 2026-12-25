//! The render half of the `granola` provider: one document per meeting,
//! its summary, your notes and its transcript, and their `datalib_nodes`.
//! The download half is [`datalib_etl_granola`]; what becomes what is
//! TRANSLATE.md.

pub mod ids;
pub mod kinds;
mod meeting;
pub mod organize;
pub mod processor;
mod render;
