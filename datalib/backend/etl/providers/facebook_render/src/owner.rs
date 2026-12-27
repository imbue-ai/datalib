//! The person whose export it is.

use datalib_etl_chat_common::types::AuthorKind;
use datalib_handle::Handle;
use serde_json::Value;

use crate::common::str_field;

/// Whose export this is: the configured source it renders under, the
/// name every item is written under, and the `account` its documents'
/// front matter names.
#[derive(Debug, Clone, Default)]
pub struct Owner {
    /// The source's group id — a component of every id minted here.
    pub source_id: String,
    pub name: String,
    /// `Account` where `name` is the "Me" a store with no profile shows.
    pub name_kind: AuthorKind,
    /// The owner by name, as Messenger writes them; none for a store
    /// with no profile, whose owner is only "Me".
    pub handle: Option<Handle>,
    pub account: Option<String>,
}

impl Owner {
    /// From the `profile_v2` record: the first listed email is the
    /// account, the full name is the author. An export always has one;
    /// a store without it falls back to "Me".
    pub fn from_profile(source_id: &str, record: Option<&Value>) -> Owner {
        let profile = record.and_then(|v| v.get("profile_v2"));
        let name = profile
            .and_then(|p| p.get("name"))
            .and_then(|n| str_field(n, "full_name"))
            .map(str::to_string);
        let email = profile
            .and_then(|p| p.pointer("/emails/emails/0"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Owner {
            source_id: source_id.to_string(),
            handle: name.as_deref().and_then(Handle::facebook_name),
            name: name.clone().unwrap_or_else(|| "Me".to_string()),
            name_kind: match name {
                Some(_) => AuthorKind::Named,
                None => AuthorKind::Account,
            },
            account: datalib_etl_chat_common::account_label("", email, name.as_deref()),
        }
    }

    /// The owner's handles: their name's (`me:self` when the store names
    /// nobody) and the profile's address, so search reads both as `me`.
    pub fn account_handles(&self) -> Vec<Handle> {
        let shown = match self.name_kind {
            AuthorKind::Account => Some(Handle::me()),
            _ => self.handle.clone(),
        };
        let address = self.account.as_deref().and_then(Handle::email);
        shown.into_iter().chain(address).collect()
    }

    /// The owner as the author of what they posted, commented or reacted.
    pub fn author(&self) -> (String, Option<Handle>, AuthorKind) {
        (self.name.clone(), self.handle.clone(), self.name_kind)
    }
}

/// The captain, whose export the tests of each feed read.
#[cfg(test)]
pub fn picard() -> Owner {
    Owner::from_profile(
        "fb",
        Some(&serde_json::json!({"profile_v2": {"name": {"full_name": "Jean-Luc Picard"}}})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn owner_is_the_email_then_the_name() {
        let of = |record: &Value| Owner::from_profile("fb", Some(record));
        let owner = of(&json!({"profile_v2": {
            "name": {"full_name": "Jean-Luc Picard"},
            "emails": {"emails": ["picard@enterprise.starfleet"]},
        }}));
        assert_eq!(owner.name, "Jean-Luc Picard");
        assert_eq!(
            owner.account.as_deref(),
            Some("picard@enterprise.starfleet")
        );
        let no_email =
            json!({"profile_v2": {"name": {"full_name": "Data"}, "emails": {"emails": []}}});
        assert_eq!(of(&no_email).account.as_deref(), Some("Data"));
        let none = Owner::from_profile("fb", None);
        assert_eq!(none.name, "Me");
        assert_eq!(none.account, None);
    }
}
