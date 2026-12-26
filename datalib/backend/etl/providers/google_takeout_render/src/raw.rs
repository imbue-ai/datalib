//! The tables of the export's store this reads, and a row of one.

use datalib_etl_organize::{json, text, Column, Reader, Row, Table};
use serde_json::Value;

const fn table(name: &'static str, columns: &'static [Column]) -> Table {
    Table {
        name,
        key: "id",
        columns,
    }
}

const PAYLOAD: Column = json("payload");
/// When it happened; null where the ingest could not read the date.
const AT: Column = text("occurred_at");
/// The export file it is from, which holds the whole of a list, a map or a
/// book.
const FILE: Column = text("file");

/// A space or a direct message, by its folder in the export.
pub static CHAT_GROUPS: Table = table("chat_groups", &[PAYLOAD]);
/// The account's own `user_info.json`.
pub static CHAT_USERS: Table = table("chat_users", &[PAYLOAD]);
/// By `<space>/<topic>/<message>`; `group_id` is its row of [`CHAT_GROUPS`].
pub static CHAT_MESSAGES: Table = table("chat_messages", &[PAYLOAD, text("group_id")]);
pub static VOICE_MESSAGES: Table = table("voice_messages", &[PAYLOAD]);
pub static GEMINI: Table = table("gemini_activity", &[PAYLOAD, AT]);
pub static WATCHES: Table = table("youtube_watch_history", &[PAYLOAD, AT]);
pub static SUBSCRIPTIONS: Table = table("youtube_subscriptions", &[PAYLOAD]);
pub static REVIEWS: Table = table("maps_reviews", &[PAYLOAD, AT]);
pub static STARRED_PLACES: Table = table("maps_saved_places", &[PAYLOAD, AT]);
pub static PHOTOS: Table = table("maps_photos", &[PAYLOAD, AT]);
pub static SAVED_LISTS: Table = table("maps_saved_lists", &[PAYLOAD, FILE]);
pub static PLACEMARKS: Table = table("my_maps_placemarks", &[PAYLOAD, FILE]);
pub static BOOK_ENTRIES: Table = table("play_books_annotations", &[PAYLOAD, FILE, AT]);
/// A record of a product with no table of its own.
pub static EXPORTS: Table = table("export_records", &[PAYLOAD, FILE, AT]);

/// Which blob each file is.
pub static CHAT_FILES: Table = table("chat_attachments", &[text("blake3")]);
pub static VOICE_FILES: Table = table("voice_attachments", &[text("blake3")]);
pub static GEMINI_FILES: Table = table("gemini_attachments", &[text("blake3")]);
pub static PHOTO_FILES: Table = table("maps_photo_files", &[text("blake3")]);
pub static KEEP_FILES: Table = table("keep_attachments", &[text("blake3")]);

/// Every table a row of which is something a person did or kept.
pub static ITEMS: [&Table; 12] = [
    &CHAT_MESSAGES,
    &VOICE_MESSAGES,
    &GEMINI,
    &WATCHES,
    &SUBSCRIPTIONS,
    &REVIEWS,
    &STARRED_PLACES,
    &PHOTOS,
    &SAVED_LISTS,
    &PLACEMARKS,
    &BOOK_ENTRIES,
    &EXPORTS,
];

pub static FILES: [&Table; 5] = [
    &CHAT_FILES,
    &VOICE_FILES,
    &GEMINI_FILES,
    &PHOTO_FILES,
    &KEEP_FILES,
];

/// A row and what it holds.
#[derive(Debug, Clone)]
pub struct Record {
    row: Row,
    pub payload: Value,
}

impl Record {
    /// None where the payload does not read, which is reported.
    pub fn of(row: Row, read: &Reader) -> Option<Self> {
        let payload = read.json(&row, "payload")?;
        Some(Record { row, payload })
    }

    pub fn id(&self) -> &str {
        self.row.key()
    }

    pub fn file(&self) -> &str {
        self.row.get("file").unwrap_or_default()
    }

    pub fn group(&self) -> &str {
        self.row.get("group_id").unwrap_or_default()
    }

    /// Its date as RFC 3339, or as the export wrote it where the ingest
    /// could not read it, so that the loss is reported.
    pub fn when(&self) -> Option<&str> {
        let read = self.row.get("occurred_at").filter(|s| !s.is_empty());
        read.or_else(|| crate::render::str_at(&self.payload, "/whenStr"))
    }

    #[cfg(test)]
    pub fn holding(row: Row, payload: Value) -> Self {
        Record { row, payload }
    }
}
