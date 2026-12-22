//! The render half of the `facebook` provider: raw store -> markdown
//! and `datalib_nodes`. The ingest half is [`datalib_etl_facebook`].

pub mod activity;
pub mod albums;
pub mod common;
pub mod edits;
mod facts;
pub mod friends;
pub mod ids;
pub mod kinds;
pub mod messenger;
pub mod pages;
pub mod posts;
pub mod processor;
