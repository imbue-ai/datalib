//! A card as one address book holds it, and the one document made of it
//! wherever it is held.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_contact_common::{ContactDoc, ContactRenderProfile};
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;

use crate::{ids, kinds};

/// Bump when what this crate writes for a card changes.
pub const RENDER_VERSION: u32 = 27;

/// Every node's `source_label`: the product a card is opened in, whatever
/// the source is called.
pub const SOURCE_LABEL: &str = "Contacts";

#[derive(Debug, Clone)]
pub struct Card {
    /// The vCard's `UID:`, or Google's resource name (`people/c1701`), or
    /// for a card with none the one its download made up.
    pub uid: String,
    pub uid_is_its_own: bool,
    /// Everything on the card but what is looked up: the groups it is in, a
    /// group's members, and a photo the blob store holds.
    pub says: NormalizedContact,
}

impl Card {
    pub fn new(uid: String, uid_is_its_own: bool, kind: ContactKind) -> Self {
        Card {
            uid,
            uid_is_its_own,
            says: NormalizedContact::new("", "", kind),
        }
    }

    pub fn is_group(&self) -> bool {
        self.says.kind == ContactKind::Group
    }

    pub fn id(&self, source_id: &str, book: &str) -> Identity {
        if self.uid_is_its_own {
            ids::contact(source_id, &self.uid)
        } else {
            ids::contact_without_uid(source_id, book, &self.uid)
        }
    }
}

/// What a card with no name is called: its first email, else its first
/// phone, else its organization.
pub fn name_from_the_rest(handles: &[ContactHandle], org: Option<&str>) -> Option<String> {
    let mut said = handles.iter().map(|h| h.value.as_str()).chain(org);
    said.find_map(nonblank)
}

pub fn nonblank(s: &str) -> Option<String> {
    Some(s.trim()).filter(|s| !s.is_empty()).map(str::to_string)
}

/// A detail's label and the source's word for which one: `Address (home)`.
pub fn field_label(base: &str, which: Option<&str>) -> String {
    match which {
        Some(w) if !w.is_empty() => format!("{base} ({w})"),
        _ => base.to_string(),
    }
}

pub fn profile(kind: ContactKind) -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Contacts,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: match kind {
            ContactKind::Group => kinds::CONTACT_GROUP,
            ContactKind::Person => datalib_etl_contact_common::kinds::CONTACT,
        },
        contact_entity_kind: ids::KIND_CONTACT,
        render_version: RENDER_VERSION,
    }
}

/// An address book, keyed by the raw store's `addressbooks` id, which a
/// rename keeps.
pub fn book(source_id: &str, book: &str, name: Option<String>) -> DataNodeRow {
    place(
        ids::addressbook(source_id, book),
        source_id,
        kinds::ADDRESS_BOOK,
    )
    .named(name)
}

/// A group with no card of its own, in its address book: a vCard
/// category, or one of Google's own groups.
pub fn category(source_id: &str, in_book: &str, name: &str) -> DataNodeRow {
    let id = ids::category(source_id, in_book, name);
    place(id, source_id, kinds::CONTACT_GROUP)
        .named(name.to_string())
        .under(&Lineage::top().below(&book(source_id, in_book, None)))
}

fn place(id: Identity, source_id: &str, kind: Kind) -> DataNodeRow {
    DataNodeRow::new(id.uuid, source_id, kind)
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// A `UID` another address book holds too is still one card: it sits in the
/// first book and is filed under the other, called `book`, and that one's
/// groups. A copy that says something else of the person is not shown, and
/// the page says so.
pub fn also_held(card: &mut ContactDoc, copy: ContactDoc, book: String) {
    let sits_in = card.address_book.as_ref().map(|b| b.uuid.clone());
    for node in copy.address_book.into_iter().chain(copy.groups) {
        let held = |n: &DataNodeRow| n.uuid == node.uuid;
        if sits_in.as_ref() != Some(&node.uuid) && !card.groups.iter().any(held) {
            card.groups.push(node);
        }
    }
    // Each book names its own groups, so those are not what the copy says
    // of the person.
    let says = |c: &NormalizedContact| NormalizedContact {
        groups: Vec::new(),
        ..c.clone()
    };
    if says(&copy.contact) != says(&card.contact) {
        card.differs_in.push(book);
    }
}
