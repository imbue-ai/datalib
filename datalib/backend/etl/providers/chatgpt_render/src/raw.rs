//! The raw tables the render reads (docs/user/sources/chatgpt.md).

use datalib_etl::account;
use datalib_etl_chatgpt::ingest::schema_raw as raw;
use datalib_etl_organize::{json, text, Table};

/// The account the download is signed in as: one row.
pub static ACCOUNT: Table = Table::by_id(account::TABLE, &[json("payload")]);
/// A conversation with everything said in it.
pub static CONVERSATIONS: Table = Table::by_id(raw::CONVERSATIONS, &[json("payload")]);
/// Which blob each file is, by conversation and file.
pub static ATTACHMENTS: Table = Table::by_id(raw::ATTACHMENTS, &[text("blake3")]);
