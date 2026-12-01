//! The render half of the `pdf` provider: raw store -> markdown
//! and `grid_rows`. The download half is [`datalib_etl_pdf`].

pub mod kinds;
pub mod processor;
pub mod render;
