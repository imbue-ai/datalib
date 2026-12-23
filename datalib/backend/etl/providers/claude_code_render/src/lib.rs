//! The render half of the `claude_code` provider: raw store → markdown
//! and `datalib_nodes`, one document per transcript. The ingest half is
//! [`datalib_etl_claude_code`].

pub mod kinds;
pub mod organize;
pub mod processor;
pub mod render;
