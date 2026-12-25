//! What this source adds to the mirrored `chat.db`, whose tables are
//! Apple's: the indexes the render reads a message by.

use datalib_etl::doltlite_raw::Migration;
use datalib_etl::raw_index::RawIndex;
use datalib_etl_sqlite_mirror::create_indexes;

pub const INDEXES: &[RawIndex] = &[
    // The table is keyed by the chat.
    RawIndex::new(
        "chat_message_join_by_message_id",
        "chat_message_join",
        "{message_id}",
    ),
    // What an inline reply calls the message it answers.
    RawIndex::new("message_by_guid", "message", "{guid}"),
    TAPBACKS_BY_TARGET,
];

/// The tapbacks, by the guid of the message each is on, which Messages
/// writes as `p:0/<guid>` for part 0 of a message, `bp:<guid>` for a
/// balloon, or the bare guid.
pub const TAPBACKS_BY_TARGET: RawIndex = RawIndex::new(
    "message_by_tapback_target",
    "message",
    "CASE WHEN {associated_message_type} BETWEEN 2000 AND 3999 THEN \
            CASE WHEN substr({associated_message_guid}, 1, 3) = 'bp:' \
            THEN substr({associated_message_guid}, 4) \
            ELSE substr({associated_message_guid}, instr({associated_message_guid}, '/') + 1) \
            END END",
);

pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "the index the render reads a message's chats by is made",
        apply: |conn| Box::pin(create_indexes(conn, INDEXES)),
    },
    Migration {
        version: 2,
        name: "the indexes the render finds a reply's message and a message's tapbacks by are made",
        apply: |conn| Box::pin(create_indexes(conn, INDEXES)),
    },
];
