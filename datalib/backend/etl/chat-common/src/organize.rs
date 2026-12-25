//! The tables a chat source organized by `datalib_etl_organize` writes
//! beside its nodes, the same in every one, so that a message is built
//! from its own raw row and what it looks up here. A source writes only
//! those its raw store cannot answer for itself.

use anyhow::Result;
use datalib_etl_organize::{text, Reader, Table};

/// What a message can be asked by another: one row for each message that
/// is shown.
pub static MESSAGES: Table = Table {
    name: "organize_messages",
    // The raw row that says it.
    key: "message",
    columns: &[
        // What another message of its source calls it, behind the
        // conversation they are in where that is unique to one.
        text("called").indexed(),
        // Its node.
        text("node_uuid"),
    ],
};

/// Who an id in a message is: one row for each person a raw row says.
pub static PEOPLE: Table = Table {
    name: "organize_people",
    // The id messages name them by.
    key: "person",
    columns: &[
        // What a contact is linked by; their card, which holds it too, says
        // what they are called.
        text("handle"),
        // What to show for one with no handle. NULL beside a handle, so that
        // renaming someone builds none of their messages again.
        text("name"),
    ],
};

/// Where a conversation is, apart from what it is called, so that renaming
/// it builds none of its messages again.
pub static CHATS: Table = Table {
    name: "organize_chats",
    // The raw store's id of the conversation.
    key: "chat",
    columns: &[
        // The raw store's id of the place it is in: a channel.
        text("place").indexed(),
        // The raw store's id of what that place is in: a server.
        text("place_in").indexed(),
    ],
};

/// The node of the one message `called` this; none where no message is, or
/// more than one, which leaves no way to tell which was meant.
pub async fn node_called(read: &Reader, called: &str) -> Result<Option<String>> {
    let found = read.list(&MESSAGES, "called", called).await?;
    let node = match found.as_slice() {
        [one] => one.get("node_uuid").map(String::from),
        _ => None,
    };
    Ok(node)
}
