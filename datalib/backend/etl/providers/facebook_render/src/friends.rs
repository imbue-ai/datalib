//! Friends as contacts through the shared contact renderer. The export
//! gives a friend a name and the day the friendship was made, nothing
//! more — no profile URL, no id — so the name is the handle, the one
//! Messenger writes for them too.

use datalib_contact_schema::{ContactHandle, ContactKind, Detail, NormalizedContact};
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_facebook::ingest::schema_raw::FRIENDS_TABLE;
use datalib_handle::Handle;

use crate::ids;
use datalib_etl_render::inputs::Inputs;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::common::{str_field, ts_ms, unread_keys, RENDER_VERSION, SOURCE_LABEL};
use crate::processor::Owner;

const GROUP_LABEL: &str = "Friends";

pub fn friends_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Facebook,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_FRIEND,
        render_version: RENDER_VERSION,
    }
}

pub fn build_friends(friends: &[(String, Value)], owner: &Owner) -> Vec<ContactDoc> {
    friends
        .iter()
        .map(|(row_id, v)| {
            let inputs = Inputs::default();
            inputs.read(FRIENDS_TABLE, row_id);
            for input in &owner.inputs {
                inputs.read(&input.table, &input.id);
            }
            let since = ts_ms(v, "timestamp")
                .and_then(datalib_time::IsoOffsetTimestamp::from_unix_millis)
                .map(|t| t.to_rfc3339_secs());
            let id = ids::friend(&owner.source_id, row_id);
            let mut person =
                NormalizedContact::new(&owner.source_id, id.natural_key, ContactKind::Person);
            person.names = str_field(v, "name")
                .map(str::to_string)
                .into_iter()
                .collect();
            person.handles = person
                .names
                .iter()
                .filter_map(|n| Handle::facebook_name(n))
                .map(ContactHandle::of)
                .collect();
            person.created_at = since.clone();
            person.details = since
                .map(|s| vec![Detail::new("Friends since", s)])
                .unwrap_or_default();
            ContactDoc {
                differs_in: Vec::new(),
                contact: person,
                doc_uuid: id.uuid,
                group_label: GROUP_LABEL.to_string(),
                address_book: Some(people_node(
                    &owner.source_id,
                    ids::people(&owner.source_id).uuid,
                )),
                groups: Vec::new(),
                member_handles: Vec::new(),
                upstream_account: None,
                inputs: inputs.declared(),
                problems: unread_keys(v, &["name", "timestamp", "fbid"], ""),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_chat_common::types::AuthorKind;
    use serde_json::json;

    #[test]
    fn a_field_of_a_friend_render_does_not_read_is_a_problem() {
        let owner = Owner::from_profile("fb", &[]);
        let rows = vec![("f1".to_string(), json!({"full_name": "William Riker"}))];
        let contacts = build_friends(&rows, &owner);
        let problems = format!("{:?}", contacts[0].problems);
        assert_eq!(contacts[0].problems.len(), 1, "{problems}");
        assert!(problems.contains("full_name"), "{problems}");
    }

    #[test]
    fn a_friend_is_a_name_and_a_date() {
        let owner = Owner {
            source_id: "fb".to_string(),
            name: "Jean-Luc Picard".to_string(),
            name_kind: AuthorKind::Named,
            handle: datalib_handle::Handle::facebook_name("Jean-Luc Picard"),
            account: Some("picard@enterprise.starfleet".to_string()),
            inputs: Vec::new(),
        };
        let rows = vec![(
            "f1".to_string(),
            json!({"name": "William Riker", "timestamp": 12_400_000_000_i64}),
        )];
        let contacts = build_friends(&rows, &owner);
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].contact.name(), Some("William Riker"));
        assert_eq!(contacts[0].group_label, "Friends");
        assert_eq!(
            contacts[0].contact.handles[0]
                .handle
                .as_ref()
                .map(|h| h.as_str()),
            Some("facebook:name/William Riker")
        );
        assert_eq!(contacts[0].contact.details[0].label, "Friends since");
        assert!(contacts[0]
            .contact
            .created_at
            .as_deref()
            .unwrap()
            .starts_with("2362-"));
        assert_eq!(contacts[0].inputs[0].table, FRIENDS_TABLE);
    }
}
