//! The render half of the `markdown` provider: raw store -> one document
//! and one node per note. The download half is
//! [`datalib_etl_markdown`].

pub mod kinds;
pub mod organize;
pub mod processor;
pub mod render;
