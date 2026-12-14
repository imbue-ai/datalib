//! Contacts entity ids. A vCard `UID` is globally unique (RFC 6350), and
//! Google's resource name is unique in its account, so a card is keyed by
//! its UID alone: renaming or moving its address book leaves it be. The
//! CardDAV principal is not extracted, so the ids are scoped to the
//! configured source. No stamp anywhere: a card carries no creation event.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Contacts;

pub const KIND_CONTACT: &str = "contact";
pub const KIND_ADDRESSBOOK: &str = "addressbook";
pub const KIND_CATEGORY: &str = "category";

const IDS: Minter = Minter::unstamped(ID_NAMESPACE);

/// A card by the `UID` it carries: one contact in whichever of the
/// source's address books holds it, from a CardDAV collection or a `.vcf`
/// file alike.
pub fn contact(source_id: &str, uid: &str) -> Identity {
    IDS.mint(source_id, KIND_CONTACT, uid.to_string(), None)
}

/// A card that carries no `UID`, by the one its download made up for it
/// (from its name, or its place in its file) and the address book it is
/// in: a made-up id is no one's but that book's.
pub fn contact_without_uid(source_id: &str, addressbook_id: &str, made_up: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_CONTACT,
        composite_key(&[addressbook_id, made_up]),
        None,
    )
}

/// `addressbook_id` is the raw store's `addressbooks` key, which a
/// rename keeps.
pub fn addressbook(source_id: &str, addressbook_id: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_ADDRESSBOOK,
        addressbook_id.to_string(),
        None,
    )
}

/// A vCard `CATEGORIES` name, which groups cards with no card of its own
/// (Google's labels), within its address book: `addressbook` is the
/// book's id, which a rename of the book keeps, or its label where the
/// card names no book. A category's name is all it is, so renaming the
/// category itself is a new one.
pub fn category(source_id: &str, addressbook: &str, name: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_CATEGORY,
        composite_key(&[addressbook, name]),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::entity_id_str;

    #[test]
    fn natural_key_regenerates_the_uuid() {
        let got = contact("c", "uid-1");
        assert_eq!(
            got.uuid,
            entity_id_str(
                ID_NAMESPACE,
                "c",
                None,
                got.entity_kind,
                &got.natural_key,
                got.at,
            ),
        );
    }

    /// A vCard `UID` is free text, and a card with none is keyed by its
    /// href fragment (`contacts:#10:0`) — the `#` says which card in the
    /// file. The id has to survive it, and two cards must stay two ids.
    #[test]
    fn a_uid_carrying_a_hash_still_regenerates_and_stays_distinct() {
        let a = contact_without_uid("c", "contacts", "contacts:#10:0");
        let b = contact_without_uid("c", "contacts", "contacts:#11:0");
        assert_ne!(a.uuid, b.uuid);
        assert_eq!(
            a.uuid,
            entity_id_str(ID_NAMESPACE, "c", None, a.entity_kind, &a.natural_key, a.at),
        );
    }

    /// A card's own `UID` is the card in every address book of the
    /// source; a made-up one is only its book's.
    #[test]
    fn a_uid_is_one_card_across_books_and_a_made_up_one_is_not() {
        let a = contact("c", "uid-1");
        assert_eq!(a.uuid, contact("c", "uid-1").uuid);
        assert_ne!(a.uuid, contact("d", "uid-1").uuid);
        let made_up = contact_without_uid("c", "acct!/Personal.vcf", "uid-1");
        assert_ne!(
            made_up.uuid,
            contact_without_uid("c", "acct!/Work.vcf", "uid-1").uuid
        );
        assert_ne!(made_up.uuid, a.uuid);
    }
}
