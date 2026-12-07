//! The render half of the `pdf` provider: raw store -> markdown
//! and `datalib_nodes`. The download half is [`datalib_etl_pdf`].

pub mod kinds;
pub mod processor;
pub mod render;
