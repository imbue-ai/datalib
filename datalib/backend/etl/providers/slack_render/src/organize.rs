//! A Slack workspace's rows as nodes. A message is its own unit; a
//! thread's node reads its root message, and the users, channels and
//! emoji its first line names.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use datalib_etl_chat_common::organize::message_nodes;
use datalib_etl_chat_common::render::name_shown;
use datalib_etl_contact_common::card_node;
use datalib_etl_organize::{
    int, json, text, Node, Organize, Output, Reader, Row, Source, Table, Units, FILINGS, NODES,
};
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::title::first_line_name;
use datalib_etl_slack::ingest::schema_raw::{dm_counterparts, parse_dm_user_ids};
use datalib_time::record_stamp_from_unix_millis_at;
use serde_json::Value;

use crate::kinds;
use crate::render::emoji::{CustomEmoji, Listed};
use crate::render::parse::{user_of, workspace_of};
use crate::render::render::{directory, item_alone, people_profile, profile, words_of};
use crate::render::{ids, ts_to_iso, ts_to_ms, Channel, Labels, Message, Shared, Workspace};

static WORKSPACES: Table = Table {
    name: "workspaces",
    key: "id",
    columns: &[json("payload")],
};
static USERS: Table = Table {
    name: "users",
    key: "id",
    columns: &[text("team_id"), json("payload")],
};
static CHANNELS: Table = Table {
    name: "channels",
    key: "id",
    columns: &[text("name"), int("is_dm"), text("dm_user_ids")],
};
static EMOJI: Table = Table {
    name: "custom_emoji",
    key: "id",
    columns: &[text("url"), text("alias_for")],
};
static EMOJI_IMAGES: Table = Table {
    name: "custom_emoji_images",
    key: "id",
    columns: &[text("blake3")],
};
static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[
        text("team_id"),
        text("channel_id"),
        text("ts"),
        text("thread_key"),
        int("is_top_level"),
        text("user_id"),
        json("payload"),
    ],
};
/// The first message of a thread whose root the store lacks.
static ROOTLESS: Table = Table {
    name: "organize_rootless",
    key: "thread_key",
    columns: &[text("ts")],
};
/// The workspace of each channel that holds a message, twice for a DM.
static CHANNEL_TEAMS: Table = Table {
    name: "organize_channel_teams",
    key: "channel",
    columns: &[text("team").indexed(), text("dm_team").indexed()],
};

pub fn source(source_id: &str) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![
            &WORKSPACES,
            &USERS,
            &CHANNELS,
            &EMOJI,
            &EMOJI_IMAGES,
            &MESSAGES,
        ],
        functions: vec![
            Box::new(Threads { source_id: id() }),
            Box::new(Messages { source_id: id() }),
            Box::new(Channels { source_id: id() }),
            Box::new(Workspaces { source_id: id() }),
            Box::new(Dms { source_id: id() }),
            Box::new(People { source_id: id() }),
            Box::new(Users { source_id: id() }),
        ],
        shared: vec![&NODES, &FILINGS],
        ..Source::of(source_id)
    }
}

async fn login(read: &Reader) -> anyhow::Result<Option<Workspace>> {
    let rows = read.whole(&WORKSPACES).await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let payload = first.json("payload")?;
    Ok(payload.and_then(|v| workspace_of(first.key(), &v)))
}

fn message_of(row: &Row) -> anyhow::Result<Option<Message>> {
    let Some(raw_json) = row.json("payload")? else {
        return Ok(None);
    };
    let of = |column: &str| row.get(column).unwrap_or_default().to_string();
    let ts = of("ts");
    let said = raw_json.get("text").and_then(Value::as_str);
    Ok(Some(Message {
        team_id: of("team_id"),
        channel_id: of("channel_id"),
        thread_ts: None,
        effective_thread_ts: String::new(),
        is_top_level: row.get("is_top_level") == Some("1"),
        user_id: row.get("user_id").map(str::to_string),
        text: said.unwrap_or_default().to_string(),
        ts_iso: ts_to_iso(&ts),
        ts,
        raw_json,
    }))
}

async fn user_label(read: &Reader, id: &str) -> anyhow::Result<Option<String>> {
    let row = read.get(&USERS, id).await?;
    let payload = row.map(|r| r.json("payload")).transpose()?.flatten();
    Ok(payload.map(|v| user_of(id, "", &v).label()))
}

/// The rows a message's text looks up, as far as they have been read.
#[derive(Default)]
struct Named {
    asked: BTreeSet<(String, String)>,
    users: BTreeMap<String, String>,
    channels: BTreeMap<String, String>,
    emoji: BTreeMap<String, Listed>,
    images: BTreeMap<String, String>,
}

impl Named {
    /// The words of `m`. Its text is drawn by code that looks names up as
    /// it goes and records each, so it is drawn again until it asks for
    /// nothing that has not been read.
    async fn words(&mut self, m: &Message, read: &Reader) -> anyhow::Result<String> {
        loop {
            let (words, asked) = {
                let inputs = Inputs::default();
                let labels = Labels {
                    users: inputs.lookup(USERS.name, &self.users),
                    channels: inputs.lookup(CHANNELS.name, &self.channels),
                    team_id: &m.team_id,
                    emoji: Some(CustomEmoji::new(&inputs, &self.emoji, &self.images, "")),
                };
                (words_of(m, labels), inputs.declared())
            };
            let new: Vec<(String, String)> = asked
                .into_iter()
                .map(|i| (i.table, i.id))
                .filter(|i| !self.asked.contains(i))
                .collect();
            if new.is_empty() {
                return Ok(words);
            }
            for (table, id) in new {
                self.read(&table, &id, read).await?;
                self.asked.insert((table, id));
            }
        }
    }

    async fn read(&mut self, table: &str, id: &str, read: &Reader) -> anyhow::Result<()> {
        let id = id.to_string();
        if table == USERS.name {
            let label = user_label(read, &id).await?;
            self.users.extend(label.map(|l| (id, l)));
        } else if table == CHANNELS.name {
            let row = read.get(&CHANNELS, &id).await?;
            let name = row.and_then(|r| r.get("name").map(str::to_string));
            self.channels.extend(name.map(|n| (id, n)));
        } else if table == EMOJI.name {
            let row = read.get(&EMOJI, &id).await?;
            let listed = row.and_then(|r| match (r.get("url"), r.get("alias_for")) {
                (Some(url), _) => Some(Listed::Image(url.to_string())),
                (None, alias) => alias.map(|a| Listed::Alias(a.to_string())),
            });
            self.emoji.extend(listed.map(|l| (id, l)));
        } else if table == EMOJI_IMAGES.name {
            let row = read.get(&EMOJI_IMAGES, &id).await?;
            let held = row.and_then(|r| r.get("blake3").map(str::to_string));
            self.images.extend(held.map(|h| (id, h)));
        } else {
            anyhow::bail!("a message's text looked up {table}, which is not read for it");
        }
        Ok(())
    }
}

struct Threads {
    source_id: String,
}

#[async_trait]
impl Organize for Threads {
    fn name(&self) -> &'static str {
        "thread"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&MESSAGES, "thread_key")]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&ROOTLESS]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(ends) = read.ends(&MESSAGES, "thread_key", unit, "ts").await? else {
            return Ok(Output::default());
        };
        // A thread's key is its root message's; without the root, the
        // first reply stands for it.
        let mut rootless = None;
        let root = match read.get(&MESSAGES, unit).await? {
            Some(root) => Some(root),
            None => {
                rootless = Some(ROOTLESS.row(unit).set("ts", ends.first.clone()));
                let rows = read.list(&MESSAGES, "thread_key", unit).await?;
                rows.into_iter()
                    .find(|r| r.get("ts") == Some(ends.first.as_str()))
            }
        };
        let Some(root) = root.as_ref().map(message_of).transpose()?.flatten() else {
            return Ok(Output::default());
        };
        let name = first_line_name(&Named::default().words(&root, read).await?);
        let id = ids::thread(&self.source_id, &root.team_id, &root.channel_id, &root.ts);
        let channel = ids::channel(&self.source_id, &root.team_id, &root.channel_id);
        let stamp = |ms| record_stamp_from_unix_millis_at(ms, None, ids::STAMP_PRECISION);
        let node = Node {
            name: Some(name.map_or("(empty thread)".into(), |n| name_shown(&n))),
            parent_uuid: Some(channel.uuid),
            is_document: true,
            created_at: stamp(ts_to_ms(&ends.first)),
            raw: Some((MESSAGES.name, root.key())),
            ..Node::new(&id, kinds::SLACK_THREAD)
        };
        Ok(Output::rows(std::iter::once(node.row()).chain(rootless)))
    }
}

struct Messages {
    source_id: String,
}

#[async_trait]
impl Organize for Messages {
    fn name(&self) -> &'static str {
        "message"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&MESSAGES)]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&MESSAGES, unit).await? else {
            return Ok(Output::default());
        };
        let Some(message) = message_of(&row)? else {
            return Ok(Output::default());
        };
        let key = row.get("thread_key").unwrap_or_default();
        let root_ts = if key == unit {
            message.ts.clone()
        } else {
            let rootless = read.get(&ROOTLESS, key).await?;
            let first = rootless.and_then(|r| r.get("ts").map(str::to_string));
            let own = key.rsplit('#').next().unwrap_or_default();
            first.unwrap_or_else(|| own.to_string())
        };
        let (team, channel) = (&message.team_id, &message.channel_id);
        let thread = ids::thread(&self.source_id, team, channel, &root_ts).uuid;
        let item = item_alone(&self.source_id, &message);
        Ok(Output::rows(message_nodes(
            &profile(),
            &item,
            &thread,
            (MESSAGES.name, unit),
        )))
    }
}

struct Channels {
    source_id: String,
}

#[async_trait]
impl Organize for Channels {
    fn name(&self) -> &'static str {
        "channel"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&MESSAGES, "channel_id")]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&CHANNEL_TEAMS]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(held) = read.ends(&MESSAGES, "channel_id", unit, "team_id").await? else {
            return Ok(Output::default());
        };
        let team = held.first;
        let row = read.get(&CHANNELS, unit).await?;
        let channel = row.map(|r| Channel {
            channel_id: unit.to_string(),
            name: r.get("name").map(str::to_string),
            is_dm: r.get("is_dm") == Some("1"),
            dm_user_ids: parse_dm_user_ids(r.get("dm_user_ids")),
        });
        let is_dm = channel.as_ref().is_some_and(|c| c.is_dm);
        let me = match is_dm {
            true => login(read).await?.and_then(|w| w.self_user_id),
            false => None,
        };
        let mut labels = BTreeMap::new();
        if let Some(c) = channel.as_ref().filter(|c| c.is_dm) {
            for user in dm_counterparts(&c.dm_user_ids, me.as_deref()) {
                let label = user_label(read, &user).await?;
                labels.extend(label.map(|l| (user, l)));
            }
        }
        let inputs = Inputs::default();
        let users = inputs.lookup(USERS.name, &labels);
        let name = channel.map(|c| c.display(users, me.as_deref()));
        let (above, kind) = match is_dm {
            true => (ids::dms(&self.source_id, &team), kinds::SLACK_DM),
            false => (ids::workspace(&self.source_id, &team), kinds::SLACK_CHANNEL),
        };
        let node = Node {
            name: Some(name.unwrap_or_else(|| unit.to_string())),
            parent_uuid: Some(above.uuid),
            is_place: true,
            raw: Some((CHANNELS.name, unit.to_string())),
            ..Node::new(&ids::channel(&self.source_id, &team, unit), kind)
        };
        let teams = CHANNEL_TEAMS
            .row(unit)
            .set("dm_team", is_dm.then(|| team.clone()))
            .set("team", team);
        Ok(Output::rows(vec![node.row(), teams]))
    }
}

/// The login's workspace, and any other a held message is from.
struct Workspaces {
    source_id: String,
}

#[async_trait]
impl Organize for Workspaces {
    fn name(&self) -> &'static str {
        "workspace"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![
            Units::Rows(&WORKSPACES),
            Units::Values(&CHANNEL_TEAMS, "team"),
        ]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let login = login(read).await?;
        let is_login = login.as_ref().is_some_and(|w| w.team_id == unit);
        let held = read.ends(&CHANNEL_TEAMS, "team", unit, "channel").await?;
        if !is_login && held.is_none() {
            return Ok(Output::default());
        }
        let shared = Shared {
            workspace: login,
            ..Shared::default()
        };
        Ok(Output::rows(vec![Node {
            name: shared.workspace_name(unit),
            is_place: true,
            raw: Some((WORKSPACES.name, unit.to_string())),
            ..Node::new(
                &ids::workspace(&self.source_id, unit),
                kinds::SLACK_WORKSPACE,
            )
        }
        .row()]))
    }
}

/// The node a workspace's DMs are filed under.
struct Dms {
    source_id: String,
}

#[async_trait]
impl Organize for Dms {
    fn name(&self) -> &'static str {
        "dms"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&CHANNEL_TEAMS, "dm_team")]
    }
    async fn build(&self, unit: &str, _: &Reader) -> anyhow::Result<Output> {
        Ok(Output::rows(vec![Node {
            name: Some("DMs".to_string()),
            parent_uuid: Some(ids::workspace(&self.source_id, unit).uuid),
            is_place: true,
            ..Node::new(&ids::dms(&self.source_id, unit), kinds::SLACK_DMS)
        }
        .row()]))
    }
}

/// The place everyone's card is in, under the login's workspace.
struct People {
    source_id: String,
}

#[async_trait]
impl Organize for People {
    fn name(&self) -> &'static str {
        "people"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::One("people")]
    }
    async fn build(&self, _: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(login) = login(read).await? else {
            return Ok(Output::default());
        };
        if !read.holds_any(&USERS).await? {
            return Ok(Output::default());
        }
        let team = &login.team_id;
        Ok(Output::rows(vec![Node {
            name: Some("People".to_string()),
            parent_uuid: Some(ids::workspace(&self.source_id, team).uuid),
            is_place: true,
            ..Node::new(
                &ids::people(&self.source_id, team),
                datalib_etl_contact_common::kinds::PEOPLE,
            )
        }
        .row()]))
    }
}

struct Users {
    source_id: String,
}

#[async_trait]
impl Organize for Users {
    fn name(&self) -> &'static str {
        "user"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&USERS)]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&USERS, unit).await? else {
            return Ok(Output::default());
        };
        let Some(payload) = row.json("payload")? else {
            return Ok(Output::default());
        };
        let team = row.get("team_id").unwrap_or_default();
        let one = Shared {
            workspace: login(read).await?,
            users: BTreeMap::from([(unit.to_string(), user_of(unit, team, &payload))]),
            ..Shared::default()
        };
        let people = one.workspace.as_ref();
        let people = people.map(|w| ids::people(&self.source_id, &w.team_id).uuid);
        let (_, cards) = directory(&self.source_id, &one);
        let node = |card| {
            let node = card_node(&people_profile(), card, &self.source_id);
            Node {
                is_document: true,
                parent_uuid: people.clone(),
                raw: Some((USERS.name, unit.to_string())),
                ..Node::of(&node)
            }
            .row()
        };
        Ok(Output::rows(cards.iter().map(node)))
    }
}
