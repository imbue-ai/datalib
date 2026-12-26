//! The tables this reads: msgstore's own, as the mirror keeps them, tied
//! together the way WhatsApp ties them, by row number; and the two the
//! download keeps beside them.

use datalib_etl_organize::{json, text, Table};

pub static CHATS: Table = Table {
    name: "chat",
    key: "_id",
    columns: &[
        text("jid_row_id"),
        // A group's name.
        text("subject"),
        // How far the account has read, by the `sort_id` of a message.
        text("last_read_message_sort_id").optional(),
    ],
};

/// Everyone and everything WhatsApp has an address for.
pub static JIDS: Table = Table {
    name: "jid",
    key: "_id",
    columns: &[text("raw_string"), text("user"), text("server")],
};

pub static MESSAGES: Table = Table {
    name: "message",
    key: "_id",
    columns: &[
        text("chat_row_id"),
        text("key_id"),
        text("from_me"),
        text("sender_jid_row_id"),
        text("timestamp"),
        text("message_type"),
        text("text_data"),
        text("sort_id"),
    ],
};

pub static MEDIA: Table = Table {
    name: "message_media",
    key: "message_row_id",
    columns: &[
        text("file_path"),
        text("mime_type"),
        text("file_size"),
        text("media_caption"),
        text("media_name"),
    ],
};

/// Which files the backup holds.
pub static MEDIA_FILES: Table = Table {
    name: "wa_media_files",
    key: "id",
    columns: &[text("blake3")],
};

/// What is put on a message: a reaction, where [`EMOJI`] has its row.
pub static ADD_ONS: Table = Table {
    name: "message_add_on",
    key: "_id",
    columns: &[
        text("parent_message_row_id"),
        text("chat_row_id"),
        text("key_id"),
        text("from_me"),
        text("sender_jid_row_id"),
        text("timestamp"),
    ],
};

pub static EMOJI: Table = Table {
    name: "message_add_on_reaction",
    key: "message_add_on_row_id",
    columns: &[text("reaction")],
};

/// Which call a message shows.
pub static CALL_OF: Table = Table {
    name: "message_call_log",
    key: "message_row_id",
    columns: &[text("call_log_row_id")],
};

pub static CALLS: Table = Table {
    name: "call_log",
    key: "_id",
    columns: &[
        text("jid_row_id"),
        text("video_call"),
        text("duration"),
        text("group_jid_row_id"),
    ],
};

pub static PLACES: Table = Table {
    name: "message_location",
    key: "message_row_id",
    columns: &[
        text("latitude"),
        text("longitude"),
        // Where a live location was when its sharing ended.
        text("live_location_final_latitude"),
        text("live_location_final_longitude"),
        text("place_name"),
        text("place_address"),
        text("url"),
    ],
};

/// The number a linked id stands for, where WhatsApp has learned it.
pub static NUMBERS: Table = Table {
    name: "jid_map",
    key: "lid_row_id",
    columns: &[text("jid_row_id")],
};

/// What WhatsApp calls a linked id.
pub static LINKED_NAMES: Table = Table {
    name: "lid_display_name",
    key: "lid_row_id",
    columns: &[text("display_name")],
};

/// The phone's address book (`wa.db`): every entry for a jid.
pub static BOOK: Table = Table {
    name: "wa_db_contacts",
    key: "jid",
    columns: &[json("rows")],
};
