//! The render half of the `chatgpt` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_chatgpt`].

pub mod kinds;
pub mod processor;
pub mod render;
