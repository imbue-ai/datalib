//! The raw tables the functions read. What each holds is
//! `email/src/ingest/schema_raw.rs`.

use datalib_etl_email::first_message_id;
use datalib_etl_email::ingest::schema_raw::EMAILS_BY_MESSAGE_ID;
use datalib_etl_organize::{text, value, worked_out, Table};

pub static ACCOUNTS: Table = Table {
    name: "accounts",
    key: "id",
    columns: &[text("name"), text("email_address")],
};
/// A JMAP mailbox, a Gmail label, or the label an mbox's message names.
pub static MAILBOXES: Table = Table {
    name: "mailboxes",
    key: "id",
    columns: &[
        text("account_id"),
        text("name"),
        text("parent_id"),
        text("role"),
    ],
};
pub static EMAILS: Table = Table {
    name: "emails",
    key: "id",
    columns: &[
        text("account_id"),
        text("thread_id"),
        value(&EMAILS_BY_MESSAGE_ID),
        worked_out("message_id", first_message_id!("message_id")),
        worked_out("in_reply_to", first_message_id!("in_reply_to")),
        text("received_at"),
        text("sent_at"),
        text("subject"),
    ],
};
/// Which mailboxes an email is in, by the email.
pub static FILED: Table = Table {
    name: "email_mailboxes",
    key: "email_id",
    columns: &[text("mailbox_id")],
};
/// Its flags, by the email.
pub static KEYWORDS: Table = Table {
    name: "email_keywords",
    key: "email_id",
    columns: &[text("keyword")],
};
/// The `.eml` of an email, by the email: one each.
pub static EMLS: Table = Table {
    name: "email_blobs",
    key: "owner_id",
    columns: &[text("name"), text("blake3")],
};
/// Whether an email has been read, by the email.
pub static READ_MARKS: Table = Table {
    name: "read_marks",
    key: "id",
    columns: &[text("read")],
};
