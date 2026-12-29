//! Google Chat entity ids. A resource name is unique across the service
//! (`spaces/<id>`, `spaces/<id>/messages/<id>`), so each natural key is
//! the name, and no account is part of it: a message two accounts can
//! read is one message.

use datalib_etl_chat_common::RecordStampPrecision;
use datalib_id::{composite_key, IdNamespace, Identity, Minter};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::GoogleChat;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Millis;

pub const KIND_SPACE: &str = "space";
pub const KIND_MESSAGE: &str = "message";
pub const KIND_REACTION: &str = "reaction";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_USER: &str = "user";

const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);

/// A space, a group chat or a direct message: one document.
pub fn space(source_id: &str, space: &str) -> Identity {
    IDS.mint(source_id, KIND_SPACE, space.to_string(), None)
}

/// `ms` is when it was made, which the id carries.
pub fn message(source_id: &str, name: &str, ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_MESSAGE, name.to_string(), ms)
}

/// Everyone's reactions of one emoji to one message: Google counts who
/// reacted and names nobody.
pub fn reaction(source_id: &str, message: &str, emoji: &str, ms: Option<i64>) -> Identity {
    IDS.mint(
        source_id,
        KIND_REACTION,
        composite_key(&[message, emoji]),
        ms,
    )
}

/// The place every member's card is filed under, one per source.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, KIND_PEOPLE.to_string(), None)
}

/// A member's card, by the key it records: their `email:` handle.
pub fn user(source_id: &str, handle: &str) -> Identity {
    IDS.mint(source_id, KIND_USER, handle.to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::entity_id_str;

    #[test]
    fn natural_key_regenerates_the_uuid() {
        let name = "spaces/AAAA/messages/m1.m1";
        for got in [
            space("src", "spaces/AAAA"),
            message("src", name, Some(1_000)),
            reaction("src", name, "🖖", Some(1_000)),
            people("src"),
            user("src", "email:riker@enterprise.starfleet"),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "src",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at
                ),
            );
        }
    }
}
