//! The render half of the `claude` provider: its conversations, Cowork
//! tasks and projects, and their `datalib_nodes`. The download half is
//! [`datalib_etl_claude`]; what becomes what is TRANSLATE.md.

mod content;
pub mod kinds;
pub mod organize;
pub mod processor;
mod raw;
mod render;
