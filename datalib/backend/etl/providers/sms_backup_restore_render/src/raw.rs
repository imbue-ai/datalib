//! The raw rows a render reads.

use datalib_etl_organize::{json, text, Table};

pub static MESSAGES: Table =
    Table::by_id("sms_messages", &[text("conversation_key"), json("payload")]);
pub static CALLS: Table = Table::by_id("sms_calls", &[text("conversation_key"), json("payload")]);
/// Which blob each file of a message is.
pub static ATTACHMENTS: Table = Table::by_id("sms_attachments", &[text("blake3")]);
/// Whether the account has read a message, by the message.
pub static READ_MARKS: Table = Table::by_id("read_marks", &[text("read")]);
