//! Granola provider for [`datalib_etl`]: the download half, meeting notes
//! read off Granola's MCP server. Rendering lives in
//! [`datalib_etl_granola_render`]; INGEST.md says what one run does.

pub mod ingest;
pub mod probe;
pub mod processor;
pub mod synthesize;
