//! WhatsApp's directory: a card under `People` for everyone the phone's
//! address book (`wa.db`) lists.

use datalib_contact_schema::NormalizedContact;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

use super::ids;
use super::render::{RENDER_VERSION, SOURCE_LABEL};

/// What the directory reads, whole: the address book, and the tables
/// that say which number a linked id stands for.
pub const PEOPLE_READ: &[&str] = &["wa_db_contacts", "jid_map", "jid"];

/// The source's `People`, and a card there for each person.
pub fn directory(
    source_id: &str,
    people: &[NormalizedContact],
) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let place = people_node(source_id, ids::people(source_id).uuid);
    let cards = people
        .iter()
        .map(|contact| ContactDoc {
            differs_in: Vec::new(),
            doc_uuid: ids::contact(source_id, &contact.key).uuid,
            contact: contact.clone(),
            group_label: "People".to_string(),
            address_book: Some(place.clone()),
            groups: Vec::new(),
            member_handles: Vec::new(),
            upstream_account: None,
            inputs: Vec::new(),
            problems: Vec::new(),
        })
        .collect();
    (vec![place], cards)
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Whatsapp,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_CONTACT,
        render_version: RENDER_VERSION,
    }
}
