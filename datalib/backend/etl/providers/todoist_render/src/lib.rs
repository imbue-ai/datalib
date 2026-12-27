//! The render half of the `todoist` provider: one document per project,
//! its sections, tasks and comments, and their `datalib_nodes`. The download
//! half is [`datalib_etl_todoist`]; what becomes what is TRANSLATE.md.

pub mod ids;
pub mod kinds;
pub mod organize;
pub mod processor;
pub mod render;
