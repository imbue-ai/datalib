//! The render half of the ETL framework: the per-source render store,
//! the document-index load, and the run context a render processor is
//! handed.
//!
//! It sits above [`datalib_etl`] rather than inside it because this is
//! the only side that knows `datalib_schema` — the `datalib_nodes` /
//! `edges` / `node_renders` tables the UI reads. A downloader links
//! `datalib_etl` and stops there, so moving a `datalib_nodes` column does
//! not rebuild the code that fetches from Slack.

pub mod blocks;
pub mod diff;
pub mod document_key;
pub mod emitted_page;
pub mod folders;
pub mod front_matter;
pub mod grid_index;
pub mod html;
pub mod indexed_markdown;
pub mod inputs;
pub mod item;
pub mod kinds;
pub mod layout;
pub mod message;
mod names;
pub mod not_read;
pub mod order_key;
pub mod pages;
pub mod parts;
pub mod photo;
pub mod problem;
pub mod processor;
pub mod search_terms;
pub mod section;
pub mod sources;
pub mod title;
pub mod words;

/// Bump when what this crate writes into every source's documents
/// changes — a shared writer (`title`, `message`, `html`,
/// `front_matter`), what `names` cleans, or how a document's key is made
/// (`document_key`) — so every source renders again. It is in every
/// source's render params; a provider's own change bumps its own version.
pub const SHARED_RULES_VERSION: u32 = 4;
