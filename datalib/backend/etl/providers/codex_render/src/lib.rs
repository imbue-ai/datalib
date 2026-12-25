//! The render half of the `codex` provider: one document per thread, a
//! node in it for each line that says something, and the project over
//! them. The ingest half is [`datalib_etl_codex`]; what becomes what is
//! TRANSLATE.md.

pub mod kinds;
pub mod organize;
pub mod processor;
mod raw;
mod render;
