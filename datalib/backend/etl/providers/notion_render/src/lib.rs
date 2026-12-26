//! The render half of the `notion` provider: raw store -> nodes. The
//! download half is [`datalib_etl_notion`].

pub mod kinds;
pub mod organize;
pub mod processor;
pub mod render;
