//! The raw rows a render reads, and what it takes from each.

use std::collections::BTreeSet;

use anyhow::Context;
use datalib_etl_google_chat::ingest::schema_raw::{self, split_message_key};
use datalib_etl_organize::{json, text, Table};
use datalib_handle::Handle;
use serde_json::Value;

use crate::formatted::users_in;

/// The one row of the account, by the name latchkey gives it: its address,
/// for a browser sign-in.
pub static ACCOUNT: Table = Table {
    name: schema_raw::ACCOUNT,
    key: "id",
    columns: &[],
};
pub static SPACES: Table = Table {
    name: schema_raw::SPACES,
    key: "id",
    columns: &[json("payload")],
};
pub static MEMBERS: Table = Table {
    name: schema_raw::MEMBERS,
    key: "id",
    columns: &[text("space"), text("user"), json("payload")],
};
/// Everyone who sent a message, by `users/<id>`.
pub static USERS: Table = Table {
    name: schema_raw::USERS,
    key: "id",
    columns: &[json("payload")],
};
pub static MESSAGES: Table = Table {
    name: schema_raw::MESSAGES,
    key: "id",
    columns: &[text("space"), json("payload")],
};
/// Which blob each file a message carries is, by message and file.
pub static ATTACHMENTS: Table = Table {
    name: schema_raw::ATTACHMENTS,
    key: "id",
    columns: &[text("blake3")],
};

pub fn said(v: &Value, pointer: &str) -> Option<String> {
    let text = v.pointer(pointer).and_then(Value::as_str).map(str::trim);
    text.filter(|s| !s.is_empty()).map(String::from)
}

#[derive(Debug, Clone, Default)]
pub struct Space {
    /// `spaces/<id>`.
    pub id: String,
    /// A named space's own name; a direct message and a group chat have
    /// none.
    pub name: Option<String>,
    pub direct: bool,
}

impl Space {
    /// One whose row never arrived has its id alone.
    pub fn of(id: &str, v: Option<&Value>) -> Self {
        let get = |pointer| said(v?, pointer);
        Space {
            id: id.to_string(),
            name: get("/displayName"),
            direct: get("/spaceType").as_deref() == Some("DIRECT_MESSAGE")
                || get("/type").as_deref() == Some("DM"),
        }
    }
}

fn add_new<T: PartialEq>(to: &mut Vec<T>, more: impl IntoIterator<Item = T>) {
    for one in more {
        if !to.contains(&one) {
            to.push(one);
        }
    }
}

/// A person, by what the raw store says of them in every space.
#[derive(Debug, Clone, Default)]
pub struct Person {
    /// Each name a membership gives them; where none does (a deleted
    /// account, an app), the one Google gave them on their messages.
    pub names: Vec<String>,
    /// Their address, where a membership gives one, then their account.
    pub handles: Vec<Handle>,
}

impl Person {
    pub fn of(user: &str, memberships: &[Value], sender: Option<&Value>) -> Self {
        let mut names = Vec::new();
        let called = memberships.iter();
        add_new(
            &mut names,
            called.filter_map(|m| said(m, "/member/displayName")),
        );
        if names.is_empty() {
            names.extend(sender.and_then(|s| said(s, "/displayName")));
        }
        let mut addresses = memberships.iter().filter_map(|m| said(m, "/member/email"));
        let address = addresses.find_map(|a| Handle::email(&a));
        Person {
            names,
            handles: address.into_iter().chain(account_of(user)).collect(),
        }
    }

    /// And what `other` says besides.
    pub fn add(&mut self, other: Person) {
        add_new(&mut self.names, other.names);
        add_new(&mut self.handles, other.handles);
    }

    pub fn handle(&self) -> Option<&Handle> {
        self.handles.first()
    }
}

/// The Google account `users/<id>` names.
pub fn account_of(user: &str) -> Option<Handle> {
    Handle::google_id(user.strip_prefix("users/")?)
}

#[derive(Debug, Clone)]
pub struct Message {
    /// Its row's key: its space, its time and its own id.
    pub key: String,
    pub space: String,
    /// When it was made, in microseconds since 1970.
    pub created: u64,
    pub raw: Value,
}

impl Message {
    pub fn of(key: &str, raw: Value) -> anyhow::Result<Self> {
        let parts = split_message_key(key);
        let (space, created, _) = parts.with_context(|| format!("{key:?} is no message's key"))?;
        Ok(Message {
            key: key.to_string(),
            space: space.to_string(),
            created,
            raw,
        })
    }

    fn str(&self, pointer: &str) -> Option<&str> {
        self.raw.pointer(pointer).and_then(Value::as_str)
    }

    pub fn name(&self) -> &str {
        self.str("/name").unwrap_or(&self.key)
    }

    pub fn created_ms(&self) -> Option<i64> {
        i64::try_from(self.created / 1000).ok()
    }

    /// Its sender's `users/<id>`.
    pub fn sender(&self) -> Option<&str> {
        self.str("/sender/name")
    }

    fn is_reply(&self) -> bool {
        self.raw.get("threadReply").and_then(Value::as_bool) == Some(true)
    }

    /// The thread it is the first message of.
    pub fn starts(&self) -> Option<&str> {
        self.str("/thread/name").filter(|_| !self.is_reply())
    }

    /// The thread it is a reply in.
    pub fn replies_in(&self) -> Option<&str> {
        self.str("/thread/name").filter(|_| self.is_reply())
    }

    /// Everyone Google says its text mentions.
    pub fn mentions(&self) -> impl Iterator<Item = &str> {
        let listed = self.raw.get("annotations").and_then(Value::as_array);
        let users = listed.into_iter().flatten();
        users.filter_map(|a| a.pointer("/userMention/user/name")?.as_str())
    }

    /// Everyone its text may show by name.
    pub fn named(&self) -> BTreeSet<&str> {
        users_in(self.str("/formattedText").unwrap_or_default()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A person goes by every name their memberships give and, where those
    /// give none (an app), by the one on their messages; and by their
    /// address, where any gives one, and their account.
    #[test]
    fn a_person_is_what_every_space_says_of_them() {
        let member =
            |name: &str, email: &str| json!({"member": {"displayName": name, "email": email}});
        let sender = json!({"displayName": "Locutus"});
        let (guest, named) = (
            member("", ""),
            member("Jean-Luc Picard", "picard@enterprise.starfleet"),
        );
        let person = |of: &[Value]| {
            let person = Person::of("users/1701", of, Some(&sender));
            let handles: Vec<String> = person.handles.iter().map(Handle::to_string).collect();
            (person.names.join(", "), handles.join(", "))
        };
        let account = "google:id/1701".to_string();
        assert_eq!(
            person(std::slice::from_ref(&guest)),
            ("Locutus".to_string(), account)
        );
        let both = [
            guest,
            named.clone(),
            member("Captain", "jl@risa.test"),
            named,
        ];
        let want = (
            "Jean-Luc Picard, Captain",
            "email:picard@enterprise.starfleet, google:id/1701",
        );
        assert_eq!(person(&both), (want.0.to_string(), want.1.to_string()));
    }
}
