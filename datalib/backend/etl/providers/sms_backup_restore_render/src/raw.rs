//! The raw rows a render reads.

use datalib_etl_organize::{json, text, Table};

pub static MESSAGES: Table = Table {
    name: "sms_messages",
    key: "id",
    columns: &[text("conversation_key"), json("payload")],
};
pub static CALLS: Table = Table {
    name: "sms_calls",
    key: "id",
    columns: &[text("conversation_key"), json("payload")],
};
/// Which blob each file of a message is.
pub static ATTACHMENTS: Table = Table {
    name: "sms_attachments",
    key: "id",
    columns: &[text("blake3")],
};
/// Whether the account has read a message, by the message.
pub static READ_MARKS: Table = Table {
    name: "read_marks",
    key: "id",
    columns: &[text("read")],
};
