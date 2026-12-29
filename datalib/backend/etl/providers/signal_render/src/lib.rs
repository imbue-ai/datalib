//! The render half of the `signal` provider: raw store -> nodes. The
//! download half is [`datalib_etl_signal`].

pub mod ids;
pub mod kinds;
pub mod organize;
pub mod processor;
mod raw;
mod render;
