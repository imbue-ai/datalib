//! Who is in a room, by the handle the rest of Datalib shares.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_organize::Row;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids;
use crate::render::{str_at, RENDER_VERSION, SOURCE_LABEL};

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Beeper,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

/// The Slack user a bridged Slack account's Matrix id names
/// (`@slackgo_<team>-<user>`). The bridge lowercases Slack's ids, which are
/// upper-case letters and digits.
pub fn slack_user(mxid: &str) -> Option<Handle> {
    let local = mxid.strip_prefix("@slackgo_")?.split(':').next()?;
    let (team, user) = local.split_once('-')?;
    Handle::slack(&team.to_ascii_uppercase(), &user.to_ascii_uppercase())
}

/// The Slack user a Slack room was bridged for, as the room's `thread` has
/// it: the account's own, whose Matrix id is their Beeper one.
pub fn bridged_for(thread: &Value) -> Option<Handle> {
    let receiver = str_at(thread, "/extra/bridge/channel/fi.mau.receiver")?;
    let (team, user) = receiver.split_once('-')?;
    Handle::slack(team, user)
}

pub fn is_self(participant: &Row) -> bool {
    participant.get("is_self").is_some_and(|own| own != "0")
}

/// What a room calls them, the name Beeper shows first.
pub fn names(participant: &Row) -> impl Iterator<Item = &str> {
    let names = ["full_name", "nickname"].map(|column| participant.get(column));
    let mut names = names.into_iter().flatten().filter(|n| !n.trim().is_empty());
    let first = names.next();
    first
        .into_iter()
        .chain(names.filter(move |n| Some(*n) != first))
}

/// Someone a room gives no name is their Matrix id.
pub fn label(participant: &Row) -> String {
    let name = names(participant).next();
    name.unwrap_or(participant.key()).to_string()
}

/// A `participant_identifiers` row that a contact is reached by.
pub fn reach(identifier: &Row) -> Option<ContactHandle> {
    let value = identifier.get("identifier")?.to_string();
    match identifier.get("identifier_type")? {
        "phone" => Some(ContactHandle::phone(None, value)),
        "email" => Some(ContactHandle::email(None, value)),
        _ => None,
    }
}

/// The card of whoever goes by `handle`: what every room that has them says,
/// with the first it calls them by first.
pub fn card(
    source_id: &str,
    handle: Handle,
    rooms: &[Row],
    reached_by: Vec<ContactHandle>,
) -> ContactDoc {
    let key = handle.as_str().to_string();
    let mut contact = NormalizedContact::new(source_id, &key, ContactKind::Person);
    for name in rooms.iter().flat_map(names) {
        if !contact.names.iter().any(|n| n == name) {
            contact.names.push(name.to_string());
        }
    }
    contact.handles = vec![ContactHandle::of(handle.clone())];
    for reach in reached_by {
        match reach.handle.as_ref() == Some(&handle) {
            // As Beeper writes it.
            true => contact.handles[0] = reach,
            false if contact.handles.contains(&reach) => {}
            false => contact.handles.push(reach),
        }
    }
    contact.account = rooms.iter().any(is_self);
    ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::user(source_id, &key).uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(people_node(source_id, ids::people(source_id).uuid)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bridged_slack_user_is_their_slack_handle() {
        assert_eq!(
            slack_user("@slackgo_t1701d-u0worf:beeper.local").map(|h| h.as_str().to_string()),
            Some("slack:T1701D/U0WORF".to_string())
        );
        assert_eq!(slack_user("@signal_abc:local-signal.localhost"), None);
        assert_eq!(slack_user("@picard:beeper.com"), None);
    }
}
