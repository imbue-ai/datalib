//! A person: what their card is found by, and the card.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_contact_common::{people_node, Account, ContactDoc, ContactRenderProfile};
use datalib_etl_notion::ingest::ids;
use datalib_etl_organize::Row;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use super::render::{RENDER_VERSION, SOURCE_LABEL};

/// Notion's user `id`, by the address `said`, the user object, gives for
/// them, else by the id.
pub fn user(id: &str, said: Option<&Value>) -> Option<Handle> {
    let email = said.and_then(|u| u.pointer("/person/email")?.as_str());
    let email = email.and_then(Handle::email);
    email.or_else(|| Handle::notion_user(id))
}

/// `user` by their row of `organize_people`, or without one by their id.
pub fn handle(user: &str, card: Option<&Row>) -> Option<Handle> {
    match card {
        Some(card) => card.get("handle").and_then(Handle::rebuild),
        None => Handle::notion_user(user),
    }
}

/// The person who owns the token, from `/users/me`. A token the workspace
/// owns acts for no one.
pub fn account_of(me: &Value) -> Option<Account> {
    let owner = me.pointer("/bot/owner/user")?;
    Some(Account {
        handle: user(owner["id"].as_str().unwrap_or_default(), Some(owner))?,
        name: owner["name"].as_str().map(String::from),
    })
}

/// The place every card is in.
pub fn place(source_id: &str) -> DataNodeRow {
    people_node(source_id, ids::people(source_id).uuid)
}

/// The card of `key`, the handle on what they wrote. `is_me`: the token
/// acts for them.
pub fn card(source_id: &str, key: &str, names: Vec<String>, is_me: bool) -> ContactDoc {
    let mut contact = NormalizedContact::new(source_id, key, ContactKind::Person);
    contact.names = names;
    contact.handles = Handle::rebuild(key)
        .map(ContactHandle::of)
        .into_iter()
        .collect();
    contact.account = is_me;
    ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::user(source_id, key).uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(place(source_id)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    }
}

pub fn profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Notion,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn owned_by(user: Value) -> Value {
        json!({"object": "user", "id": "bot-1", "type": "bot",
               "bot": {"owner": {"type": "user", "user": user}, "workspace_name": "Enterprise"}})
    }

    /// A personal token's owner is the account, by address where Notion
    /// gives one and by user id where it does not; a workspace's token is
    /// no one's.
    #[test]
    fn the_account_is_the_tokens_owner() {
        let with_address = owned_by(json!({"id": "00000001-1701-4d00-8000-000000000001",
            "name": "Jean-Luc Picard", "person": {"email": "picard@enterprise.test"}}));
        let a = account_of(&with_address).expect("an owner");
        assert_eq!(a.handle.as_str(), "email:picard@enterprise.test");
        assert_eq!(a.name.as_deref(), Some("Jean-Luc Picard"));

        let no_address = owned_by(json!({"id": "00000001-1701-4d00-8000-000000000001"}));
        let by_id = Handle::notion_user("00000001-1701-4d00-8000-000000000001");
        assert!(by_id.is_some());
        assert_eq!(account_of(&no_address).map(|a| a.handle), by_id);

        let workspace = json!({"object": "user", "id": "bot-2", "type": "bot",
            "bot": {"owner": {"type": "workspace", "workspace": true}}});
        assert!(account_of(&workspace).is_none());
    }
}
