//! The account's card under the source's `People`, from `/users/me`: the
//! person a personal access token acts for.

use anyhow::Result;
use datalib_etl_contact_common::{
    account_directory, emit_directory, Account, AccountIds, ContactRenderProfile,
    PEOPLE_RENDER_UNIT,
};
use datalib_etl_notion::ingest::ids;
use datalib_etl_render::processor::{Containers, RenderCtx};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use super::render::RENDER_VERSION;
use super::tree::SOURCE_LABEL;

/// The person who owns the token, by the address Notion gives for them,
/// else their user id, as a page or a comment names them. A token the
/// workspace owns acts for no one.
pub fn account_of(me: &Value) -> Option<Account> {
    let user = me.pointer("/bot/owner/user")?;
    let text = |path: &str| user.pointer(path).and_then(Value::as_str);
    let handle = text("/person/email")
        .and_then(Handle::email)
        .or_else(|| text("/id").and_then(Handle::notion_user))?;
    Some(Account {
        handle,
        name: text("/name").map(String::from),
    })
}

pub fn emit_people(ctx: &RenderCtx<'_>, me: Option<&Value>) -> Result<()> {
    let account = me.and_then(account_of);
    emit_directory(
        ctx,
        &Containers {
            render_unit_key: PEOPLE_RENDER_UNIT,
            reads: &[datalib_etl::account::TABLE],
            provider: Provider::Notion,
            source_label: SOURCE_LABEL,
            render_version: RENDER_VERSION,
        },
        &ContactRenderProfile {
            provider: Provider::Notion,
            source_label: SOURCE_LABEL.to_string(),
            contact_kind: datalib_etl_contact_common::kinds::CONTACT,
            contact_entity_kind: ids::KIND_USER,
            render_version: RENDER_VERSION,
        },
        || {
            Ok(account_directory(account.as_ref(), ctx.name, |handle| {
                AccountIds {
                    people: ids::people(ctx.name).uuid,
                    card: ids::user(ctx.name, handle.as_str()).uuid,
                }
            }))
        },
    )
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
