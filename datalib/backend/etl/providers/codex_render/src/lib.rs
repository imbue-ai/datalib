//! The render half of the `codex` provider: raw store → markdown and
//! `datalib_nodes`, one document per thread. The ingest half is
//! [`datalib_etl_codex`].

pub mod kinds;
pub mod processor;
pub mod render;
