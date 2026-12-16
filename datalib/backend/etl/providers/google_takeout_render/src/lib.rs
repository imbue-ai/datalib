//! The render half of the `google_takeout` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_google_takeout`].

pub mod chat;
pub mod feeds;
pub mod gemini;
pub mod ids;
pub mod kinds;
pub mod maps;
pub mod pages;
pub mod processor;
pub mod render;
pub mod youtube;
