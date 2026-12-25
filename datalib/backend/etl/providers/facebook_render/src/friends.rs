//! Friends as contacts through the shared contact renderer. The export
//! gives a friend a name and the day the friendship was made, nothing
//! more — no profile URL, no id — so the name is the handle, the one
//! Messenger writes for them too.

use datalib_contact_schema::{ContactHandle, ContactKind, Detail, NormalizedContact};
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::common::{str_field, ts_ms, unread_keys, RENDER_VERSION, SOURCE_LABEL};
use crate::ids;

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

pub fn friend(source_id: &str, row_id: &str, v: &Value) -> ContactDoc {
    let since = ts_ms(v, "timestamp")
        .and_then(datalib_time::IsoOffsetTimestamp::from_unix_millis)
        .map(|t| t.to_rfc3339_secs());
    let id = ids::friend(source_id, row_id);
    let name = str_field(v, "name");
    let handle = name.and_then(Handle::facebook_name);
    let since_field = since.clone().map(|s| Detail::new("Friends since", s));
    ContactDoc {
        contact: NormalizedContact {
            names: name.map(str::to_string).into_iter().collect(),
            handles: handle.map(ContactHandle::of).into_iter().collect(),
            created_at: since,
            details: since_field.into_iter().collect(),
            ..NormalizedContact::new(source_id, id.natural_key, ContactKind::Person)
        },
        doc_uuid: id.uuid,
        group_label: GROUP_LABEL.to_string(),
        address_book: Some(people_node(source_id, ids::people(source_id).uuid)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        differs_in: Vec::new(),
        problems: unread_keys(v, &["name", "timestamp", "fbid"], ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_field_of_a_friend_render_does_not_read_is_a_problem() {
        let friend = friend("fb", "f1", &json!({"full_name": "William Riker"}));
        let problems = format!("{:?}", friend.problems);
        assert_eq!(friend.problems.len(), 1, "{problems}");
        assert!(problems.contains("full_name"), "{problems}");
    }

    #[test]
    fn a_friend_is_a_name_and_a_date() {
        let v = json!({"name": "William Riker", "timestamp": 12_400_000_000_i64});
        let friend = friend("fb", "f1", &v);
        assert_eq!(friend.contact.name(), Some("William Riker"));
        assert_eq!(friend.group_label, "Friends");
        let handle = friend.contact.handles[0].handle.as_ref();
        assert_eq!(
            handle.map(|h| h.as_str()),
            Some("facebook:name/William Riker")
        );
        assert_eq!(friend.contact.details[0].label, "Friends since");
        let since = friend.contact.created_at.as_deref();
        assert!(since.unwrap().starts_with("2362-"));
    }
}
