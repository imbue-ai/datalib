//! The render half of the `claude_code` provider: one document per
//! transcript, a node in it for each thing a record says, and the project
//! over them. The ingest half is [`datalib_etl_claude_code`]; what becomes
//! what is TRANSLATE.md.

pub mod kinds;
pub mod organize;
pub mod processor;
mod raw;
mod render;
