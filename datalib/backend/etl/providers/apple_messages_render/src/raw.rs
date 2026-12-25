//! The tables of `chat.db` this reads, as the mirror keeps them. Rows are
//! tied together the way Messages ties them, by rowid.

use anyhow::{Context, Result};
use datalib_etl_organize::{blob, text, Row, Table};

pub static CHATS: Table = Table {
    name: "chat",
    key: "ROWID",
    columns: &[
        text("guid"),
        text("chat_identifier"),
        text("display_name"),
        text("account_login"),
    ],
};

/// A phone number or an address.
pub static HANDLES: Table = Table {
    name: "handle",
    key: "ROWID",
    columns: &[text("id")],
};

/// Who is in each chat.
pub static MEMBERS: Table = Table {
    name: "chat_handle_join",
    key: "chat_id",
    columns: &[text("handle_id")],
};

/// Which chats each message is in: one, but where the database is damaged.
pub static IN_CHATS: Table = Table {
    name: "chat_message_join",
    key: "message_id",
    columns: &[text("chat_id")],
};

pub static MESSAGES: Table = Table {
    name: "message",
    key: "ROWID",
    columns: &[
        text("guid"),
        text("text"),
        blob("attributedBody"),
        text("date"),
        text("is_from_me"),
        text("is_read"),
        text("handle_id"),
        text("item_type"),
        text("other_handle"),
        text("group_action_type"),
        text("group_title"),
        text("associated_message_guid"),
        text("associated_message_type"),
        text("associated_message_emoji"),
        // Not in a database from before inline replies.
        text("thread_originator_guid").optional(),
    ],
};

pub static ATTACHED: Table = Table {
    name: "message_attachment_join",
    key: "message_id",
    columns: &[text("attachment_id")],
};

pub static FILES: Table = Table {
    name: "attachment",
    key: "ROWID",
    columns: &[
        text("filename"),
        text("mime_type"),
        text("transfer_name"),
        text("total_bytes"),
    ],
};

/// A `message` row.
pub struct Message {
    pub rowid: i64,
    pub guid: String,
    /// As the database has it, in whichever unit.
    pub date: Option<i64>,
    pub from_me: bool,
    pub unread: bool,
    /// Who sent it, by rowid.
    pub handle: Option<String>,
    pub text: Option<String>,
    pub body: Option<Vec<u8>>,
    pub event: Option<GroupEvent>,
    pub tapback: Option<Tapback>,
    /// The guid of the message whose inline replies it is among.
    pub thread_of: Option<String>,
}

/// Something done to the chat rather than said in it.
pub struct GroupEvent {
    pub item_type: i64,
    pub action: i64,
    pub title: Option<String>,
    /// Who it was done to, by rowid.
    pub other: Option<String>,
}

pub struct Tapback {
    /// The guid of the message it is on.
    pub on: String,
    pub kind: i64,
    pub emoji: Option<String>,
    pub withdrawn: bool,
}

fn number(row: &Row, column: &str) -> Result<Option<i64>> {
    let value = row.get(column).map(str::parse).transpose();
    value.with_context(|| format!("{column} is no number"))
}

impl Message {
    pub fn read(row: &Row) -> Result<Self> {
        let own = |column| row.get(column).map(String::from);
        let or_0 = |column| Ok::<_, anyhow::Error>(number(row, column)?.unwrap_or(0));
        // Messages writes 0 for nobody.
        let handle = |column| own(column).filter(|id| id != "0");
        let from_me = or_0("is_from_me")? != 0;
        let item_type = or_0("item_type")?;
        let tapback = or_0("associated_message_type")?;
        let on = own("associated_message_guid").unwrap_or_default();
        Ok(Message {
            rowid: row.key().parse().context("a rowid is a number")?,
            guid: own("guid").context("no guid")?,
            date: number(row, "date")?,
            from_me,
            unread: !from_me && number(row, "is_read")? == Some(0),
            handle: handle("handle_id"),
            text: own("text"),
            body: row.bytes("attributedBody"),
            event: (item_type != 0).then_some(GroupEvent {
                item_type,
                action: or_0("group_action_type")?,
                title: own("group_title"),
                other: handle("other_handle"),
            }),
            tapback: (2000..4000).contains(&tapback).then(|| Tapback {
                on: target_guid(&on).to_string(),
                kind: tapback % 1000,
                emoji: own("associated_message_emoji"),
                withdrawn: tapback >= 3000,
            }),
            thread_of: own("thread_originator_guid"),
        })
    }
}

/// `p:0/<guid>` for part 0 of a message, `bp:<guid>` for a balloon, or
/// the bare guid.
fn target_guid(s: &str) -> &str {
    s.rsplit_once('/')
        .map(|(_, g)| g)
        .or_else(|| s.strip_prefix("bp:"))
        .unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tapback_names_its_target_in_three_spellings() {
        for s in ["p:0/ABC", "bp:ABC", "ABC"] {
            assert_eq!(target_guid(s), "ABC");
        }
    }
}
