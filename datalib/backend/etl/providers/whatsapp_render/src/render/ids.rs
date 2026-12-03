//! WhatsApp entity ids. A chat's JID and a message's `(chat_jid,
//! key_id, from_me)` are unique within one account, and msgstore's
//! `chat.account_jid_row_id` is nullable (the fixture leaves it so), so
//! the account is not a scope this can rely on: the ids are scoped to
//! the configured source instead.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::RecordStampPrecision;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Whatsapp;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_CHAT: &str = "chat";
pub const KIND_MESSAGE: &str = "message";
pub const KIND_REACTION: &str = "reaction";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_CONTACT: &str = "contact";

const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);

/// The place every address-book card is filed under, one per source.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, KIND_PEOPLE.to_string(), None)
}

/// An address-book card, by the key it records: the person's handle.
pub fn contact(source_id: &str, handle: &str) -> Identity {
    IDS.mint(source_id, KIND_CONTACT, handle.to_string(), None)
}

pub fn chat(source_id: &str, chat_jid: &str) -> Identity {
    IDS.mint(source_id, KIND_CHAT, chat_jid.to_string(), None)
}

fn message_key(chat_jid: &str, key_id: &str, from_me: i64) -> String {
    composite_key(&[chat_jid, key_id, &from_me.to_string()])
}

pub fn message(
    source_id: &str,
    chat_jid: &str,
    key_id: &str,
    from_me: i64,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_MESSAGE,
        message_key(chat_jid, key_id, from_me),
        date_ms,
    )
}

pub fn reaction(
    source_id: &str,
    chat_jid: &str,
    key_id: &str,
    from_me: i64,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_REACTION,
        message_key(chat_jid, key_id, from_me),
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
            chat("wa", "a@s.whatsapp.net"),
            message("wa", "a@s.whatsapp.net", "K1", 1, MS),
            reaction("wa", "a@s.whatsapp.net", "K1", 0, MS),
            people("wa"),
            contact("wa", "tel:+17015550101"),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "wa",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    /// The same key_id from each side of a chat is two messages.
    #[test]
    fn from_me_and_kind_separate() {
        assert_ne!(
            message("wa", "j", "K1", 0, MS).uuid,
            message("wa", "j", "K1", 1, MS).uuid
        );
        assert_ne!(
            message("wa", "j", "K1", 0, MS).uuid,
            reaction("wa", "j", "K1", 0, MS).uuid
        );
        assert_ne!(chat("wa", "j").uuid, chat("wa-2", "j").uuid);
    }

    #[test]
    fn messages_carry_their_stamp_to_the_second_and_chats_none() {
        assert_eq!(
            stamp_of(&message("wa", "j", "K", 0, MS).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&chat("wa", "j").uuid), None);
    }
}
