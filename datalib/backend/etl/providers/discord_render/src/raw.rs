//! The raw rows a render reads, and what it takes from each. A row looked
//! up through [`Names`] is recorded as read, so that a change to it draws
//! again what showed it.

use std::sync::Arc;

use datalib_etl_discord::ingest::db::id_of;
use datalib_etl_discord::ingest::schema_raw::{is_thread, message_key};
use datalib_etl_organize::{json, text, Column, Known, Table};
use serde_json::Value;

const PAYLOAD: &[Column] = &[json("payload")];

const fn by_id(name: &'static str) -> Table {
    Table {
        name,
        key: "id",
        columns: PAYLOAD,
    }
}

pub static ACCOUNT: Table = by_id("account");
pub static USERS: Table = by_id("users");
pub static GUILDS: Table = by_id("guilds");
pub static CHANNELS: Table = by_id("channels");
pub static ROLES: Table = by_id("roles");
pub static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[text("channel_id"), json("payload")],
};
/// Which blob each file a message carries is, by message and file.
pub static ATTACHMENTS: Table = Table {
    name: "discord_attachments",
    key: "id",
    columns: &[text("blake3")],
};

pub fn said<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    let text = v.get(key).and_then(Value::as_str);
    text.filter(|s| !s.trim().is_empty())
}

fn owned(v: &Value, key: &str) -> Option<String> {
    said(v, key).map(String::from)
}

#[derive(Debug, Clone)]
pub struct Message {
    pub id: String,
    /// Its row's key: its channel, then its id.
    pub key: String,
    pub raw: Arc<Value>,
}

#[derive(Debug, Clone)]
pub struct User {
    pub username: Option<String>,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
}

impl User {
    pub fn of(v: &Value) -> Self {
        User {
            username: owned(v, "username"),
            global_name: owned(v, "global_name"),
            avatar: owned(v, "avatar"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Channel {
    pub id: String,
    pub name: Option<String>,
    pub guild_id: Option<String>,
    pub parent_id: Option<String>,
    pub is_thread: bool,
    /// Who else is in a direct message.
    pub recipients: Vec<String>,
}

/// The rows an id in a message names.
#[derive(Clone, Copy)]
pub struct Names<'a>(pub &'a Known);

impl Names<'_> {
    fn row(self, table: &'static Table, id: &str) -> Option<Arc<Value>> {
        self.0.json(table, id, "payload")
    }

    fn name(self, table: &'static Table, id: &str) -> Option<String> {
        owned(&*self.row(table, id)?, "name")
    }

    /// What a user is called; none for one the store does not hold.
    pub fn user(self, id: &str) -> Option<String> {
        let user = User::of(&*self.row(&USERS, id)?);
        let (global, own) = (user.global_name.as_deref(), user.username.as_deref());
        Some(datalib_etl_discord::user_label(global, own, id))
    }

    pub fn role(self, id: &str) -> Option<String> {
        self.name(&ROLES, id)
    }

    pub fn guild(self, id: &str) -> Option<String> {
        self.name(&GUILDS, id)
    }

    /// The message `id` of a conversation, where the store holds it.
    pub fn message(self, channel_id: &str, id: &str) -> Option<Message> {
        let key = message_key(channel_id, id.parse().ok()?);
        let raw = self.row(&MESSAGES, &key)?;
        let id = id.to_string();
        Some(Message { id, key, raw })
    }

    pub fn channel(self, id: &str) -> Option<Channel> {
        let v = self.row(&CHANNELS, id)?;
        let recipients = v.get("recipients").and_then(Value::as_array);
        Some(Channel {
            id: id.to_string(),
            name: owned(&v, "name"),
            guild_id: owned(&v, "guild_id"),
            parent_id: owned(&v, "parent_id"),
            is_thread: is_thread(&v),
            recipients: recipients
                .into_iter()
                .flatten()
                .filter_map(|r| id_of(r).map(String::from))
                .collect(),
        })
    }
}
