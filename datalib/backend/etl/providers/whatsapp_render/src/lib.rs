//! The render half of the `whatsapp` provider: raw store -> markdown
//! and `grid_rows`. The download half is [`datalib_etl_whatsapp`].

pub mod kinds;
pub mod processor;
pub mod render;
