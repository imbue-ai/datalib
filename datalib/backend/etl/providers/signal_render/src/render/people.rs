//! Signal's directory: a card under `People` for every recipient the
//! backup holds a number or an ACI for. A card is where a number and an
//! ACI are tied together, so a link made through either finds the other.

use std::collections::HashMap;

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_schema::data_nodes::DataNodeRow;

use super::ids;
use super::normalize::handles_of;
use super::parse::ParsedRecipient;
use super::render::{PROVIDER, RENDER_VERSION, SOURCE_LABEL};

/// What the directory reads, whole.
pub const PEOPLE_READ: &[&str] = &["recipients"];

/// The source's `People`, and a card there for every recipient with a
/// handle. A group has none, and neither has the account: the backup
/// does not say its number.
pub fn directory(
    source_id: &str,
    recipients: &HashMap<String, ParsedRecipient>,
) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let people = people_node(source_id, ids::people(source_id).uuid);
    let mut listed: Vec<&ParsedRecipient> = recipients.values().collect();
    listed.sort_by(|a, b| a.id.cmp(&b.id));
    let cards = listed
        .into_iter()
        .filter_map(|r| {
            let handles = handles_of(r);
            let first = handles.first()?;
            let mut contact =
                NormalizedContact::new(source_id, first.as_str(), ContactKind::Person);
            contact.names = r.display_name.iter().cloned().collect();
            contact.handles = handles.into_iter().map(ContactHandle::of).collect();
            Some(ContactDoc {
                differs_in: Vec::new(),
                doc_uuid: ids::recipient(source_id, &contact.key).uuid,
                contact,
                group_label: "People".to_string(),
                address_book: Some(people.clone()),
                groups: Vec::new(),
                member_handles: Vec::new(),
                upstream_account: None,
                inputs: Vec::new(),
                problems: Vec::new(),
            })
        })
        .collect();
    (vec![people], cards)
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: PROVIDER,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_RECIPIENT,
        render_version: RENDER_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipient(id: &str, phone: Option<&str>, name: Option<&str>) -> ParsedRecipient {
        ParsedRecipient {
            id: id.into(),
            display_name: name.map(String::from),
            phone: phone.map(String::from),
            aci: None,
        }
    }

    /// Everyone with a number gets a card under the one `People`; a
    /// group and the account, which have none, do not.
    #[test]
    fn everyone_with_a_number_has_a_card_under_people() {
        let recipients: HashMap<String, ParsedRecipient> = [
            recipient(datalib_etl_signal::ingest::keys::ACCOUNT, None, None),
            recipient("2", Some("+15550101702"), Some("Will Riker")),
            recipient("3", None, Some("Bridge Crew")),
        ]
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
        let (places, cards) = directory("src", &recipients);
        let people = ids::people("src").uuid;
        assert_eq!(
            places.iter().map(|p| p.uuid.as_str()).collect::<Vec<_>>(),
            [people.as_str()]
        );
        let seen: Vec<(&str, Option<&str>)> = cards
            .iter()
            .map(|c| {
                (
                    c.contact.key.as_str(),
                    c.address_book.as_ref().map(|b| b.uuid.as_str()),
                )
            })
            .collect();
        assert_eq!(seen, [("tel:+15550101702", Some(people.as_str()))]);
    }
}
