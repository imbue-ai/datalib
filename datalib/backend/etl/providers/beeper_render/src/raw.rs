//! The tables of `index.db` this reads, as the mirror keeps them, by the
//! column each is read by. A room, a person and an event are named by their
//! Matrix ids.

use datalib_etl_beeper::ingest::EVENTS_BY_REACTED_TO;
use datalib_etl_organize::{json, text, value, Table};

pub static THREADS: Table = Table {
    name: "threads",
    key: "threadID",
    columns: &[text("accountID"), json("thread")],
};

/// Everyone in each room: a row for each room a person is in.
pub static PARTICIPANTS: Table = Table {
    name: "participants",
    key: "id",
    columns: &[
        text("room_id"),
        text("full_name"),
        text("nickname"),
        text("img_url"),
        text("is_self"),
    ],
};

/// The numbers and addresses Beeper lists for a person.
pub static IDENTIFIERS: Table = Table {
    name: "participant_identifiers",
    key: "participant_id",
    columns: &[text("identifier"), text("identifier_type")],
};

/// Messages, and the reactions some bridges send as messages.
pub static EVENTS: Table = Table {
    name: "mx_room_messages",
    key: "eventID",
    columns: &[
        text("roomID"),
        text("senderContactID"),
        text("timestamp"),
        text("type"),
        text("hsOrder"),
        text("inReplyToID"),
        text("text_content"),
        value("reacts_to", &EVENTS_BY_REACTED_TO),
        json("message"),
    ],
};

/// The other bridges' reactions, by the message each is on.
pub static REACTIONS: Table = Table {
    name: "mx_reactions",
    key: "eventID",
    columns: &[
        text("reactionID"),
        text("roomID"),
        text("senderID"),
        text("description"),
        text("timestamp"),
    ],
};

/// The cached files the download copied.
pub static MEDIA_FILES: Table = Table {
    name: datalib_etl_beeper::ingest::MEDIA_FILES,
    key: "id",
    columns: &[text("blake3")],
};
