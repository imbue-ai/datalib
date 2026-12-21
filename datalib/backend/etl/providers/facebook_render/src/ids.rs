//! Facebook entity ids. Every export record is keyed by the id the
//! ingest minted for its row (`ingest::own_key`), and those are unique
//! across the export, so the scope is provider-global. The feeds datalib
//! composes (the comments and reactions timelines, the friends list)
//! are keyed on their names, and a page of one file on its table. A Messenger message is stamped at the
//! millisecond its file gives; everything else at the second.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::RecordStampPrecision;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Facebook;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_POST: &str = "post";
pub const KIND_POST_TEXT: &str = "post_text";
pub const KIND_ALBUM: &str = "album";
pub const KIND_ALBUM_DESCRIPTION: &str = "album_description";
pub const KIND_PHOTO: &str = "photo";
pub const KIND_FEED: &str = "feed";
pub const KIND_COMMENT: &str = "comment";
pub const KIND_POST_VERSION: &str = "post_version";
pub const KIND_COMMENT_VERSION: &str = "comment_version";
pub const KIND_REACTION: &str = "reaction";
pub const KIND_FRIEND: &str = "friend";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_INBOX: &str = "inbox";
pub const KIND_GROUP: &str = "group";
pub const KIND_PAGE: &str = "page";
pub const KIND_PAGE_RECORD: &str = "page_record";
pub const KIND_FOLDER: &str = "folder";
pub const KIND_CONVERSATION: &str = "conversation";
pub const KIND_MESSAGE: &str = "message";
pub const KIND_MESSAGE_REACTION: &str = "message_reaction";

pub const MESSENGER_STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Millis;

const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);
const MESSENGER_IDS: Minter = Minter::new(ID_NAMESPACE, MESSENGER_STAMP_PRECISION);

pub fn post(source_id: &str, row_id: &str) -> Identity {
    IDS.mint(source_id, KIND_POST, row_id.to_string(), None)
}

/// The one item a post's document holds.
pub fn post_text(source_id: &str, row_id: &str, date_ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_POST_TEXT, row_id.to_string(), date_ms)
}

pub fn album(source_id: &str, row_id: &str) -> Identity {
    IDS.mint(source_id, KIND_ALBUM, row_id.to_string(), None)
}

/// No stamp: the description is dated by the album's oldest photo, which
/// moves when an older one is added.
pub fn album_description(source_id: &str, row_id: &str) -> Identity {
    IDS.mint(source_id, KIND_ALBUM_DESCRIPTION, row_id.to_string(), None)
}

/// A photo of an album, by the ids of the two: `photo_id` is
/// `datalib_etl_facebook::ingest::albums::photo_id`'s.
pub fn photo(
    source_id: &str,
    album_row_id: &str,
    photo_id: &str,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_PHOTO,
        composite_key(&[album_row_id, photo_id]),
        date_ms,
    )
}

/// A timeline datalib composes — `comments`, `reactions`.
pub fn feed(source_id: &str, name: &str) -> Identity {
    IDS.mint(source_id, KIND_FEED, name.to_string(), None)
}

pub fn comment(source_id: &str, row_id: &str, date_ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_COMMENT, row_id.to_string(), date_ms)
}

/// A saved version of a post or a comment, by its edit record's row.
pub fn version(
    source_id: &str,
    kind: &'static str,
    row_id: &str,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(source_id, kind, row_id.to_string(), date_ms)
}

/// One reaction may arrive as two export rows, in shapes that differ from
/// export to export; the item is keyed on what they are folded by.
pub fn reaction(source_id: &str, kind: &str, date_ms: Option<i64>) -> Identity {
    let at = date_ms.map(|ms| ms.to_string()).unwrap_or_default();
    let key = composite_key(&[&at, kind]);
    IDS.mint(source_id, KIND_REACTION, key, date_ms)
}

/// A page datalib composes of one file of the export, by its table.
pub fn page(source_id: &str, table: &str) -> Identity {
    IDS.mint(source_id, KIND_PAGE, table.to_string(), None)
}

/// A record on such a page, by its time and name: the export gives it no
/// id. `nth` counts the ones alike in both.
pub fn page_record(
    source_id: &str,
    table: &str,
    name: &str,
    nth: usize,
    date_ms: Option<i64>,
) -> Identity {
    let at = date_ms.map(|ms| ms.to_string()).unwrap_or_default();
    let key = composite_key(&[table, &at, name, &nth.to_string()]);
    IDS.mint(source_id, KIND_PAGE_RECORD, key, date_ms)
}

/// A folder of the export, by its name there.
pub fn folder(source_id: &str, name: &str) -> Identity {
    IDS.mint(source_id, KIND_FOLDER, name.to_string(), None)
}

/// No stamp: "friends since" is the row's stamp, but it is the day of
/// the friendship at second precision as the export gives it — kept
/// out so a friend row does not move when the export re-states it.
pub fn friend(source_id: &str, row_id: &str) -> Identity {
    IDS.mint(source_id, KIND_FRIEND, row_id.to_string(), None)
}

/// The place every friend is filed under, one per source.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, KIND_PEOPLE.to_string(), None)
}

/// A Messenger inbox, by the folder the export files its conversations
/// in (`inbox`, `message_requests`).
pub fn inbox(source_id: &str, folder: &str) -> Identity {
    IDS.mint(source_id, KIND_INBOX, folder.to_string(), None)
}

/// A group, by its name: the export names a group post's group by name
/// alone.
pub fn group(source_id: &str, name: &str) -> Identity {
    IDS.mint(source_id, KIND_GROUP, name.to_string(), None)
}

/// A Messenger conversation, by the id its directory ends in.
pub fn conversation(source_id: &str, thread_id: &str) -> Identity {
    MESSENGER_IDS.mint(source_id, KIND_CONVERSATION, thread_id.to_string(), None)
}

/// A message, by the row id the ingest keyed it on.
pub fn message(source_id: &str, row_id: &str, date_ms: Option<i64>) -> Identity {
    MESSENGER_IDS.mint(source_id, KIND_MESSAGE, row_id.to_string(), date_ms)
}

/// A reaction has no id of its own; one person reacts to one message
/// once with each emoji.
pub fn message_reaction(
    source_id: &str,
    message_row_id: &str,
    actor: &str,
    emoji: &str,
    date_ms: Option<i64>,
) -> Identity {
    MESSENGER_IDS.mint(
        source_id,
        KIND_MESSAGE_REACTION,
        composite_key(&[message_row_id, actor, emoji]),
        date_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::{entity_id_str, stamp_of};

    const MS: Option<i64> = Some(1_700_000_000_999);

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            post("src", "r1"),
            post_text("src", "r1", MS),
            album("src", "r2"),
            album_description("src", "r2"),
            photo("src", "r2", "200", MS),
            feed("src", "comments"),
            comment("src", "r3", MS),
            reaction("src", "like", Some(1_700_000_000_999)),
            page("src", "logged_information_search_your_search_history"),
            page_record("src", "t", "Risa", 0, MS),
            folder("src", "logged_information"),
            friend("src", "r6"),
            version("src", KIND_POST_VERSION, "e1", MS),
            version("src", KIND_COMMENT_VERSION, "e2", MS),
            conversation("src", "1000000001"),
            message("src", "1000000001:12600000360000:0", MS),
            message_reaction("src", "1000000001:12600000360000:0", "Worf", "👍", MS),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "src",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    #[test]
    fn a_post_and_its_text_differ_over_one_row() {
        assert_ne!(post("src", "r").uuid, post_text("src", "r", None).uuid);
        assert_eq!(
            stamp_of(&post_text("src", "r", MS).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&post("src", "r").uuid), None);
    }
}
