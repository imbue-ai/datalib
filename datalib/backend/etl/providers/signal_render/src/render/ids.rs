//! Signal entity ids, minted from the raw store's keys
//! (`datalib_etl_signal::ingest::keys`): who a chat is with and who wrote
//! a message, never the numbers one backup gave them, so a phone switch
//! keeps every id. The backup carries no identifier for the account that
//! made it, so the ids are scoped to the configured source.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::RecordStampPrecision;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Signal;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_CHAT: &str = "chat";
pub const KIND_MESSAGE: &str = "message";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_RECIPIENT: &str = "recipient";

const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);

pub fn chat(source_id: &str, chat_id: &str) -> Identity {
    IDS.mint(source_id, KIND_CHAT, chat_id.to_string(), None)
}

/// The place every recipient's card is filed under, one per source.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, KIND_PEOPLE.to_string(), None)
}

/// A recipient's card, by the key it records: their first handle.
pub fn recipient(source_id: &str, handle: &str) -> Identity {
    IDS.mint(source_id, KIND_RECIPIENT, handle.to_string(), None)
}

/// `date_sent` is both part of the key and the item's stamp.
pub fn message(source_id: &str, chat_id: &str, author_id: &str, date_sent: i64) -> Identity {
    IDS.mint(
        source_id,
        KIND_MESSAGE,
        composite_key(&[chat_id, author_id, &date_sent.to_string()]),
        Some(date_sent),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::{entity_id_str, stamp_of};

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            chat("sig", "1"),
            message("sig", "1", "2", 1_700_000_000_999),
            people("sig"),
            recipient("sig", "tel:+15550101701"),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "sig",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    #[test]
    fn two_sources_and_two_kinds_separate() {
        assert_ne!(chat("a", "1").uuid, chat("b", "1").uuid);
        assert_ne!(chat("a", "1").uuid, message("a", "1", "1", 0).uuid);
    }

    #[test]
    fn a_message_carries_its_date_sent_to_the_second() {
        assert_eq!(
            stamp_of(&message("s", "1", "2", 1_700_000_000_999).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&chat("s", "1").uuid), None);
    }
}
