//! The render half of the `facebook` provider: raw store -> markdown
//! and `datalib_nodes`. The ingest half is [`datalib_etl_facebook`].

mod activity;
mod albums;
mod common;
mod edits;
mod facts;
mod friends;
pub mod ids;
pub mod kinds;
mod messenger;
pub mod organize;
mod owner;
mod pages;
mod places;
mod posts;
pub mod processor;
pub mod raw;
