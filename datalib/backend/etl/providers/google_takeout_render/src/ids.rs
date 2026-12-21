//! Google Takeout entity ids. A Chat message id is
//! `<space>/<topic>/<message>`, unique across Google Chat; every other
//! row's id is the one the ingest minted from the export, unique within
//! its table, and its kind says which table. All are provider-global.
//! The activity feeds datalib composes (Gemini, YouTube, Maps) are keyed
//! on their names.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::RecordStampPrecision;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::GoogleTakeout;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_PRODUCT: &str = "product";
pub const KIND_SPACE: &str = "space";
pub const KIND_MESSAGE: &str = "message";
pub const KIND_MESSAGE_VERSION: &str = "message_version";
pub const KIND_MESSAGE_REACTION: &str = "message_reaction";
pub const KIND_VOICE_CONVERSATION: &str = "voice_conversation";
pub const KIND_VOICE_MESSAGE: &str = "voice_message";
pub const KIND_FEED: &str = "feed";
pub const KIND_GEMINI_PROMPT: &str = "gemini_prompt";
pub const KIND_GEMINI_RESPONSE: &str = "gemini_response";
pub const KIND_YOUTUBE_WATCH: &str = "youtube_watch";
pub const KIND_YOUTUBE_SUBSCRIPTION: &str = "youtube_subscription";
pub const KIND_MAPS_REVIEW: &str = "maps_review";
pub const KIND_MAPS_SAVED_PLACE: &str = "maps_saved_place";
pub const KIND_MAPS_PHOTO: &str = "maps_photo";
pub const KIND_SAVED_LIST_ITEM: &str = "saved_list_item";
pub const KIND_MY_MAPS_PLACEMARK: &str = "my_maps_placemark";
pub const KIND_PLAY_BOOKS_ENTRY: &str = "play_books_entry";
pub const KIND_EXPORT_RECORD: &str = "export_record";
/// One of the things an `export_records` row holds: a task of a list, a
/// turn of a chat.
pub const KIND_EXPORT_RECORD_PART: &str = "export_record_part";
/// The note at the top of a page, keyed by the page.
pub const KIND_FEED_NOTE: &str = "feed_note";

const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);

/// One of Google's products, by the name its folder in the export has.
pub fn product(source_id: &str, name: &str) -> Identity {
    IDS.mint(source_id, KIND_PRODUCT, name.to_string(), None)
}

pub fn space(source_id: &str, space: &str) -> Identity {
    IDS.mint(source_id, KIND_SPACE, space.to_string(), None)
}

pub fn message(source_id: &str, message_id: &str, date_ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_MESSAGE, message_id.to_string(), date_ms)
}

/// The `n`th earlier version of a Chat message, oldest first.
pub fn message_version(
    source_id: &str,
    message_id: &str,
    n: usize,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_MESSAGE_VERSION,
        composite_key(&[message_id, &n.to_string()]),
        date_ms,
    )
}

/// One person's one emoji on a Chat message: the export gives it no time.
pub fn message_reaction(source_id: &str, message_id: &str, reactor: &str, emoji: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_MESSAGE_REACTION,
        composite_key(&[message_id, reactor, emoji]),
        None,
    )
}

/// `chat_id` carries its `voice:` prefix, as the render unit does.
pub fn voice_conversation(source_id: &str, chat_id: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_VOICE_CONVERSATION,
        chat_id.to_string(),
        None,
    )
}

pub fn voice_message(source_id: &str, row_id: &str, date_ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_VOICE_MESSAGE, row_id.to_string(), date_ms)
}

/// An activity feed datalib composes — `gemini`, `maps`, …
pub fn feed(source_id: &str, name: &str) -> Identity {
    IDS.mint(source_id, KIND_FEED, name.to_string(), None)
}

/// One item of a feed: `kind` names the raw table `row_id` is from.
pub fn feed_item(
    source_id: &str,
    kind: &'static str,
    row_id: &str,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(source_id, kind, row_id.to_string(), date_ms)
}

/// The part `part` names of the row `row_id`.
pub fn export_record_part(source_id: &str, row_id: &str, part: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_EXPORT_RECORD_PART,
        composite_key(&[row_id, part]),
        None,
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
            space("src", "s"),
            message("src", "s/t/m", MS),
            message_version("src", "s/t/m", 0, MS),
            message_reaction("src", "s/t/m", "data@enterprise.starfleet", "🖖"),
            voice_conversation("src", "voice:+1555"),
            voice_message("src", "r1", MS),
            feed("src", "gemini"),
            feed_item("src", KIND_GEMINI_PROMPT, "r1", MS),
            export_record_part("src", "r1", "t1"),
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
    fn messages_carry_their_stamp_to_the_second_and_chats_none() {
        assert_eq!(
            stamp_of(&message("src", "m", MS).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            stamp_of(&voice_message("src", "r", MS).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&space("src", "s").uuid), None);
        assert_eq!(stamp_of(&voice_conversation("src", "v").uuid), None);
    }

    #[test]
    fn a_prompt_and_its_response_do_not_alias() {
        assert_ne!(
            feed_item("src", KIND_GEMINI_PROMPT, "r", MS).uuid,
            feed_item("src", KIND_GEMINI_RESPONSE, "r", MS).uuid
        );
    }

    #[test]
    fn the_two_feeds_do_not_alias() {
        assert_ne!(space("src", "x").uuid, voice_conversation("src", "x").uuid);
        assert_ne!(
            message("src", "x", None).uuid,
            voice_message("src", "x", None).uuid
        );
    }
}
