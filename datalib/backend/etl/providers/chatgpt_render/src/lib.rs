//! The render half of the `chatgpt` provider: its conversations and their
//! `datalib_nodes`. The download half is [`datalib_etl_chatgpt`]; what
//! becomes what is TRANSLATE.md.

mod content;
pub mod kinds;
pub mod organize;
pub mod processor;
mod raw;
mod render;
mod sentinels;
