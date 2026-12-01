//! The render half of the `beeper` provider: raw store -> markdown
//! and `grid_rows`. The download half is [`datalib_etl_beeper`].

pub mod kinds;
pub mod processor;
pub mod render;
