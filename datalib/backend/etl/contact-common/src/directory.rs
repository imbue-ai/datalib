//! The signed-in account as a person the source knows: a card under one
//! `People` place.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;

use crate::render::people_node;
use crate::types::ContactDoc;

/// The signed-in account, as a source's own records name it: the handle
/// its posts carry, and the name its profile gives, if any.
#[derive(Debug, Clone)]
pub struct Account {
    pub handle: Handle,
    pub name: Option<String>,
}

/// The uuids a source mints for the account's card and the `People`
/// place it is filed under.
pub struct AccountIds {
    pub people: String,
    pub card: String,
}

/// The `People` place and the account's one card in it, marked as the
/// account; nothing when the store names no account.
pub fn account_directory(
    account: Option<&Account>,
    source_id: &str,
    ids: impl FnOnce(&Handle) -> AccountIds,
) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let Some(account) = account else {
        return (Vec::new(), Vec::new());
    };
    let ids = ids(&account.handle);
    let mut contact =
        NormalizedContact::new(source_id, account.handle.as_str(), ContactKind::Person);
    contact.names = account.name.iter().cloned().collect();
    contact.handles = vec![ContactHandle::of(account.handle.clone())];
    contact.account = true;
    let place = people_node(source_id, ids.people);
    let card = ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids.card,
        contact,
        address_book: Some(place.clone()),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        problems: Vec::new(),
    };
    (vec![place], vec![card])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The account is one card, marked as the account and filed under the
    /// source's `People`; a store that names no account has neither.
    #[test]
    fn the_account_is_one_card_under_people() {
        let ids = |h: &Handle| AccountIds {
            people: "people".into(),
            card: format!("card:{}", h.as_str()),
        };
        let account = Account {
            handle: Handle::github("jlpicard").unwrap(),
            name: Some("Jean-Luc Picard".into()),
        };
        let (places, cards) = account_directory(Some(&account), "gh", ids);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].uuid, "people");
        let [card] = cards.as_slice() else {
            panic!("one card, got {}", cards.len());
        };
        assert_eq!(card.doc_uuid, "card:github:jlpicard");
        assert!(card.contact.account);
        assert_eq!(card.contact.names, ["Jean-Luc Picard"]);
        assert_eq!(
            card.contact.handles,
            [ContactHandle::of(account.handle.clone())]
        );
        assert_eq!(
            card.address_book.as_ref().map(|p| p.uuid.as_str()),
            Some("people")
        );

        let (places, cards) = account_directory(None, "gh", ids);
        assert!(places.is_empty() && cards.is_empty());
    }
}
