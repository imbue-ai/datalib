//! The raw rows a render reads, and what it takes from each. A row looked
//! up through [`Names`] is recorded as read, so that a change to it builds
//! again what showed it.

use std::collections::BTreeMap;
use std::sync::Arc;

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_chat_common::organize::PEOPLE;
use datalib_etl_organize::{json, text, Known, Row, Table};
use datalib_etl_slack::ingest::schema_raw::{
    self, dm_counterparts, dm_name, parse_dm_user_ids, split_key, CustomEmojiImageRow,
};
use datalib_handle::Handle;
use serde_json::Value;

pub static WORKSPACES: Table = Table {
    name: "workspaces",
    key: "id",
    columns: &[json("payload")],
};
pub static USERS: Table = Table {
    name: "users",
    key: "id",
    columns: &[text("team_id"), json("payload")],
};
pub static BOTS: Table = Table {
    name: schema_raw::BOTS,
    key: "id",
    columns: &[text("name")],
};
pub static CHANNELS: Table = Table {
    name: "channels",
    key: "id",
    columns: &[text("name"), text("is_dm"), text("dm_user_ids")],
};
pub static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[
        text("thread_key"),
        text("is_top_level"),
        text("user_id"),
        json("payload"),
    ],
};
/// Which blob each file a message carries is, by message and file.
pub static ATTACHMENTS: Table = Table {
    name: "slack_attachments",
    key: "id",
    columns: &[text("blake3")],
};
/// How far the account has read, by channel and by thread it follows.
pub static READ_MARKS: Table = Table {
    name: datalib_etl::read_marks::TABLE,
    key: "id",
    columns: &[text("read_through")],
};
/// What `emoji.list` says a custom emoji is: an image, or another name.
pub static CUSTOM_EMOJI: Table = Table {
    name: schema_raw::CUSTOM_EMOJI,
    key: "id",
    columns: &[text("url"), text("alias_for")],
};
/// Which blob each custom emoji's image is, by name and address.
pub static CUSTOM_EMOJI_IMAGES: Table = Table {
    name: schema_raw::CUSTOM_EMOJI_IMAGES,
    key: "id",
    columns: &[text("blake3")],
};

pub fn said<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    let text = v.get(key).and_then(Value::as_str);
    text.map(str::trim).filter(|s| !s.is_empty())
}

fn owned(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The workspace a login is in.
#[derive(Debug, Clone, Default)]
pub struct Workspace {
    pub name: Option<String>,
    pub url: Option<String>,
    /// The account itself.
    pub self_user_id: Option<String>,
}

impl Workspace {
    pub fn of(v: &Value) -> Self {
        Workspace {
            name: owned(v, "team"),
            url: owned(v, "url"),
            self_user_id: owned(v, "user_id"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: String,
    pub team_id: String,
    pub name: Option<String>,
    pub real_name: Option<String>,
    pub display_name: Option<String>,
    /// `profile.email`. Slack only serves it with the `users:read.email`
    /// scope, so it is often absent for everyone but the account itself.
    pub email: Option<String>,
    /// `profile.title`: what they do, as their workspace shows it.
    pub title: Option<String>,
    /// `profile.image_192`: their avatar, where Slack serves it.
    pub avatar_url: Option<String>,
}

impl User {
    pub fn of(row: &Row, v: &Value) -> Self {
        let profile = v.get("profile").unwrap_or(&Value::Null);
        User {
            id: row.key().to_string(),
            team_id: row.get("team_id").unwrap_or_default().to_string(),
            name: owned(v, "name"),
            real_name: owned(v, "real_name").or_else(|| owned(profile, "real_name")),
            display_name: owned(profile, "display_name"),
            email: owned(profile, "email"),
            title: owned(profile, "title"),
            avatar_url: owned(profile, "image_192"),
        }
    }

    pub fn label(&self) -> String {
        let (real, own) = (self.real_name.as_deref(), self.name.as_deref());
        datalib_etl_slack::user_label(real, own, &self.id)
    }
}

/// A channel, a direct message or a group one.
#[derive(Debug, Clone)]
pub struct Channel {
    pub id: String,
    /// `general` for a channel, an `mpdm-…` composite handle for a
    /// group DM, `None` for a 1:1 DM: Slack gives one no name.
    pub name: Option<String>,
    pub is_dm: bool,
    /// Who is in this DM, as Slack listed them, self included for a
    /// group DM. Empty for a channel.
    pub dm_user_ids: Vec<String>,
}

impl Channel {
    /// One whose row never arrived is its id.
    pub fn of(id: &str, row: Option<&Row>) -> Self {
        let get = |column| row.and_then(|r| r.get(column));
        Channel {
            id: id.to_string(),
            name: get("name").map(String::from),
            is_dm: get("is_dm") == Some("1"),
            dm_user_ids: parse_dm_user_ids(get("dm_user_ids")),
        }
    }

    /// The others in a DM; nobody for a channel, which has a name.
    pub fn with(&self, me: Option<&str>) -> Vec<String> {
        match self.is_dm {
            true => dm_counterparts(&self.dm_user_ids, me),
            false => Vec::new(),
        }
    }

    /// `general` for a channel, `Jean-Luc Picard` for a DM.
    pub fn display(&self, names: Names<'_>, me: Option<&str>) -> String {
        let with = self.with(me);
        let named = |id: String| Some((id.clone(), names.user(&id)?));
        let labels: BTreeMap<String, String> = with.iter().cloned().filter_map(named).collect();
        let name = dm_name(&with, self.name.as_deref(), &labels);
        name.unwrap_or_else(|| self.id.clone())
    }
}

#[derive(Debug, Clone)]
pub struct Message {
    /// Its row's key: its workspace, its channel and its `ts`.
    pub key: String,
    pub team_id: String,
    pub channel_id: String,
    pub ts: String,
    /// The key of its thread, which is its root's own.
    pub thread_key: String,
    pub is_top_level: bool,
    pub user_id: Option<String>,
    pub raw: Arc<Value>,
}

impl Message {
    pub fn of(row: &Row, raw: Arc<Value>) -> anyhow::Result<Self> {
        let key = row.key();
        let Some((team, channel, ts)) = split_key(key) else {
            anyhow::bail!("{key:?} is no message's key");
        };
        Ok(Message {
            team_id: team.to_string(),
            channel_id: channel.to_string(),
            ts: ts.to_string(),
            thread_key: row.get("thread_key").unwrap_or(key).to_string(),
            is_top_level: row.get("is_top_level") == Some("1"),
            user_id: row.get("user_id").map(String::from),
            raw,
            key: key.to_string(),
        })
    }

    pub fn text(&self) -> &str {
        let text = self.raw.get("text").and_then(Value::as_str);
        text.unwrap_or_default()
    }

    /// The `ts` of its thread's root.
    pub fn root_ts(&self) -> &str {
        split_key(&self.thread_key).map_or(&self.ts, |(_, _, ts)| ts)
    }
}

/// The rows an id in a message names.
#[derive(Clone, Copy)]
pub struct Names<'a> {
    pub known: &'a Known,
    /// The workspace the text is from.
    pub team_id: &'a str,
    /// The step whose blob store holds the images of custom emoji.
    pub files_in: &'a str,
    /// Whether to say what a person mentioned is called, as a thread's name
    /// does. A message names them by handle, and whoever shows it puts in
    /// what they are called now.
    pub spelled: bool,
}

impl Names<'_> {
    /// What a user is called; none for one the store does not hold.
    pub fn user(self, id: &str) -> Option<String> {
        let raw = self.known.json(&USERS, id, "payload")?;
        Some(User::of(self.known.get(&USERS, id)?, &raw).label())
    }

    /// What a user's card is found by; none for one the store does not
    /// hold, who has no card.
    pub fn card_of(self, id: &str) -> Option<Handle> {
        Handle::rebuild(self.known.get(&PEOPLE, id)?.get("handle")?)
    }

    /// A user's handle. Someone the store does not hold is taken to be of
    /// the workspace the text is from.
    pub fn handle(self, id: &str) -> Option<Handle> {
        self.card_of(id).or_else(|| Handle::slack(self.team_id, id))
    }

    pub fn channel(self, id: &str) -> Option<String> {
        let name = self.known.get(&CHANNELS, id)?.get("name")?;
        Some(name.to_string())
    }

    pub fn bot(self, id: &str) -> Option<String> {
        let name = self.known.get(&BOTS, id)?.get("name")?;
        (!name.is_empty()).then(|| name.to_string())
    }

    pub fn emoji(self, name: &str) -> Option<Listed> {
        let row = self.known.get(&CUSTOM_EMOJI, name)?;
        let image = row.get("url").map(|url| Listed::Image(url.to_string()));
        image.or_else(|| Some(Listed::Alias(row.get("alias_for")?.to_string())))
    }

    /// The address of the image `name` is at `url`, where it is held.
    pub fn emoji_image(self, name: &str, url: &str) -> Option<String> {
        let edge = CustomEmojiImageRow::pk_recipe(name, url);
        self.known.get(&CUSTOM_EMOJI_IMAGES, &edge)?.get("blake3")?;
        let edges = CUSTOM_EMOJI_IMAGES.name;
        Some(datalib_blob_store::ref_address(self.files_in, edges, url))
    }
}

/// What `emoji.list` says a custom emoji is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listed {
    /// An image, fetched from this address.
    Image(String),
    /// Another name, custom or standard.
    Alias(String),
}
