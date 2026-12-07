//! The render half of the `facebook` provider: raw store -> markdown
//! and `datalib_nodes`. The ingest half is [`datalib_etl_facebook`].

pub mod activity;
pub mod albums;
pub mod common;
pub mod edits;
pub mod friends;
pub mod ids;
pub mod kinds;
pub mod messenger;
pub mod posts;
pub mod processor;
