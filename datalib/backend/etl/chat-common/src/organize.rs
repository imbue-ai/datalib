//! The tables a chat source organized by `datalib_etl_organize` writes
//! beside its nodes, the same in every one, so that a message is built
//! from its own raw row and what it looks up here. A source writes only
//! those its raw store cannot answer for itself.

use anyhow::Result;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow};
use datalib_etl_organize::{text, Known, Reader, Table};

use crate::types::NormalizedChatItem;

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

/// What was said of another message and not in one: one row for each
/// reaction that is a raw row of its own.
pub static REACTIONS: Table = Table {
    name: "organize_reactions",
    // The raw row that says it.
    key: "reaction",
    columns: &[
        // The message it is on, as `organize_messages` has it in `called`.
        text("on_message").indexed(),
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
        // Its node, where the raw store's id of it is not what names that.
        text("node_uuid"),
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

/// The bytes of what `items` carry, by file: `edges` says which blob each
/// file of `owner` is. One not fetched yet is left out, and one the blob
/// store has lost is said to be missing.
pub fn files_of<E: CasEdgeRow>(
    items: &[NormalizedChatItem],
    edges: &'static Table,
    owner: &str,
    files_in: &str,
    known: &Known,
) -> BlobBundle {
    let mut out = BlobBundle::default();
    let carried = items.iter().flat_map(|item| &item.attachments);
    for file in carried.filter_map(|a| a.ref_id.as_deref()) {
        let edge = known.get(edges, &E::pk_recipe(owner, file));
        let Some(hash) = edge.and_then(|e| e.get("blake3")) else {
            continue;
        };
        match known.blob(hash) {
            Some(blob) => out.add_stored(file, files_in, blob, None),
            None => out.mark_missing(file),
        }
    }
    out
}
