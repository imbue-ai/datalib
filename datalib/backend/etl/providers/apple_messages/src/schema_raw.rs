//! What this source adds to the mirrored `chat.db`, whose tables are
//! Apple's: an index to read a message's chats by.

use datalib_etl::doltlite_raw::Migration;
use datalib_etl_sqlite_mirror::{create_indexes, MirrorIndex};

/// `chat_message_join` is keyed by the chat.
pub const INDEXES: &[MirrorIndex] = &[MirrorIndex {
    name: "chat_message_join_by_message_id",
    table: "chat_message_join",
    columns: &["message_id"],
    unique: false,
}];

pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "the index the render reads a message's chats by is made",
    apply: |conn| Box::pin(create_indexes(conn, INDEXES)),
}];
