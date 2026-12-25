//! A Slack workspace's rows as nodes: each message, each thread as the
//! document its messages are in, the channel or direct message that is in,
//! and each person's card.

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow};
use datalib_etl_chat_common::organize::{CHATS, PEOPLE};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_contact_common::directory_parts;
use datalib_etl_organize::{Function, Known, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_etl_slack::ingest::schema_raw::SlackAttachmentRow;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids::{self, ts_micros};
use crate::processor::nodes_of_record;
use crate::raw::{
    Channel, Message, Names, User, Workspace, ATTACHMENTS, BOTS, CHANNELS, CUSTOM_EMOJI,
    CUSTOM_EMOJI_IMAGES, MESSAGES, READ_MARKS, USERS, WORKSPACES,
};
use crate::render::{self, RENDER_VERSION, SOURCE_LABEL};

static FUNCTIONS: &[Function] = &[
    // What a message needs of someone it names, so that a changed profile
    // builds none of theirs again.
    Function::new("person", Units::Rows(&USERS)).writes(&PEOPLE),
    Function::new("message", Units::Rows(&MESSAGES)),
    Function::new("thread", Units::Values(&MESSAGES, "thread_key")).writes(&CHATS),
    // Every channel and direct message a thread is in.
    Function::new("channel", Units::Values(&CHATS, "place")),
    // The workspace, or the place its direct messages are in.
    Function::new("workspace", Units::Values(&CHATS, "place_in")).and(Units::Rows(&WORKSPACES)),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    Function::new("card", Units::Rows(&USERS)),
];

/// What `place_in` ends with where a workspace's direct messages are.
const DMS: &str = "#DMs";

pub struct Slack {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Slack {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!("{} files in {}", layout_params(), self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &WORKSPACES,
            &USERS,
            &BOTS,
            &CHANNELS,
            &MESSAGES,
            &ATTACHMENTS,
            &READ_MARKS,
            &CUSTOM_EMOJI,
            &CUSTOM_EMOJI_IMAGES,
        ]
    }
    /// A diff group reads fixed commits of the store's history, and one an
    /// older build made has neither.
    fn optional(&self) -> Vec<&'static Table> {
        vec![&CUSTOM_EMOJI, &CUSTOM_EMOJI_IMAGES]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "person" => person(unit, read).await,
            "message" => self.message(unit, read).await,
            "thread" => self.thread(unit, read).await,
            "channel" => self.channel(unit, read).await,
            "workspace" => self.workspace(unit, read).await,
            "people" => self.people(read).await,
            "card" => self.card(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        nodes_of_record(&self.source_id, table, record)
    }
}

fn place(node: DataNodeRow) -> anyhow::Result<NodeParts> {
    NodeParts::place(&node, Provider::Slack, SOURCE_LABEL)
}

async fn person(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let user = read.get(&USERS, unit).await?;
    let handle = user.and_then(|u| Handle::slack(u.get("team_id")?, unit));
    let row = handle.map(|h| PEOPLE.row(unit).set("handle", h.as_str().to_string()));
    Ok(Output::rows(row))
}

async fn message(key: &str, read: &Reader) -> anyhow::Result<Option<Message>> {
    let Some(row) = read.get(&MESSAGES, key).await? else {
        return Ok(None);
    };
    let raw = read.json(&row, "payload");
    raw.map(|raw| Message::of(&row, raw.into())).transpose()
}

/// The root of `thread`, or the first message of it that is held. None
/// where none of them can be read, which is a problem of theirs.
async fn first_of(thread: &str, read: &Reader) -> anyhow::Result<Option<Message>> {
    if let Some(root) = message(thread, read).await? {
        return Ok(Some(root));
    }
    for held in read.list(&MESSAGES, "thread_key", thread).await?.iter() {
        if let Some(first) = message(held.key(), read).await? {
            return Ok(Some(first));
        }
    }
    Ok(None)
}

/// The workspace `team` of the account, or nothing known of another's.
async fn workspace(team: &str, read: &Reader) -> anyhow::Result<Option<Workspace>> {
    let row = read.get(&WORKSPACES, team).await?;
    let said = row.and_then(|r| read.json(&r, "payload"));
    Ok(said.map(|v: Value| Workspace::of(&v)))
}

/// The workspace the account signs in to, by its id.
async fn login(read: &Reader) -> anyhow::Result<Option<(String, Workspace)>> {
    let rows = read.whole(&WORKSPACES).await?;
    let first = rows.first().map(|r| r.key().to_string());
    Ok(match first {
        Some(team) => workspace(&team, read).await?.map(|w| (team, w)),
        None => None,
    })
}

/// How far the account has read `what`, as a message's place in the order
/// of its thread.
async fn read_through(what: &str, read: &Reader) -> anyhow::Result<Option<OrderKey>> {
    let mark = read.get(&READ_MARKS, what).await?;
    let ts = mark.and_then(|m| ts_micros(m.get("read_through")?));
    Ok(ts.map(|ts| OrderKey::default().number(ts)))
}

impl Slack {
    fn names<'a>(&'a self, known: &'a Known, team_id: &'a str, spelled: bool) -> Names<'a> {
        Names {
            known,
            team_id,
            files_in: &self.files_in,
            spelled,
        }
    }

    /// The bytes of what `m` carries, by file. One not fetched yet is left
    /// out, and one the blob store has lost is said to be missing.
    fn files(&self, m: &Message, known: &Known) -> BlobBundle {
        let mut out = BlobBundle::default();
        let files = m.raw.get("files").and_then(Value::as_array);
        let ids = files.into_iter().flatten().filter_map(|f| f.get("id"));
        for file in ids.filter_map(Value::as_str) {
            let edge = SlackAttachmentRow::pk_recipe(&m.key, file);
            let row = known.get(&ATTACHMENTS, &edge);
            let Some(hash) = row.and_then(|r| r.get("blake3")) else {
                continue;
            };
            match known.blob(hash) {
                Some(blob) => out.add_stored(file, &self.files_in, blob, None),
                None => out.mark_missing(file),
            }
        }
        out
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(m) = message(unit, read).await? else {
            return Ok(Output::default());
        };
        let login = workspace(&m.team_id, read).await?.unwrap_or_default();
        let (item, files) = read
            .settle(|known| {
                let names = self.names(known, &m.team_id, false);
                let item = render::item(&self.source_id, &m, names, &login);
                Ok((item, self.files(&m, known)))
            })
            .await?;
        let (team, channel) = (&m.team_id, &m.channel_id);
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: ids::channel(&self.source_id, team, channel).uuid,
            document_uuid: ids::thread(&self.source_id, team, channel, m.root_ts()).uuid,
            upstream_account: Some(m.team_id.clone()),
        };
        let order = OrderKey::default().number(ts_micros(&m.ts).unwrap_or(0));
        Ok(Output::nodes(chat.message(item, order, &files)?))
    }

    async fn thread(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(first) = first_of(unit, read).await? else {
            return Ok(Output::default());
        };
        let row = read.get(&CHANNELS, &first.channel_id).await?;
        let channel = Channel::of(&first.channel_id, row.as_ref());
        let login = workspace(&first.team_id, read).await?.unwrap_or_default();
        let chat = read
            .settle(|known| {
                let names = self.names(known, &first.team_id, true);
                let source_id = &self.source_id;
                Ok(render::thread(source_id, &first, names, &channel, &login))
            })
            .await?;
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let mut own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        own.read_through = read_through(unit, read).await?;
        let team = &first.team_id;
        let above = if channel.is_dm { DMS } else { "" };
        let row = CHATS
            .row(unit)
            .set("place", format!("{team}#{}", channel.id))
            .set("place_in", format!("{team}{above}"));
        Ok(Output {
            rows: vec![row],
            nodes: vec![own],
        })
    }

    async fn channel(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (team, id) = unit.split_once('#').context("a channel in no workspace")?;
        let row = read.get(&CHANNELS, id).await?;
        let channel = Channel::of(id, row.as_ref());
        let login = workspace(team, read).await?.unwrap_or_default();
        let me = login.self_user_id.as_deref();
        let name = read
            .settle(|known| Ok(channel.display(self.names(known, team, true), me)))
            .await?;
        let node = render::channel_node(&self.source_id, team, id, name, channel.is_dm);
        let node = node.under(&render::above(&self.source_id, team, channel.is_dm));
        let mut own = place(node)?;
        own.read_through = read_through(id, read).await?;
        Ok(Output::nodes([own]))
    }

    async fn workspace(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let node = match unit.strip_suffix(DMS) {
            Some(team) => render::dms_node(&self.source_id, team).under(&render::above(
                &self.source_id,
                team,
                false,
            )),
            None => {
                // All the store holds of a workspace that is not the
                // account's is its id.
                let name = match workspace(unit, read).await? {
                    Some(login) => login.name,
                    None => Some(unit.to_string()),
                };
                render::workspace_node(&self.source_id, unit, name)
            }
        };
        Ok(Output::nodes([place(node)?]))
    }

    async fn people(&self, read: &Reader) -> anyhow::Result<Output> {
        let login = login(read).await?;
        let people = login.map(|(team, _)| place(render::people(&self.source_id, &team)));
        Ok(Output::nodes(people.transpose()?))
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (user, login) = (read.get(&USERS, unit).await?, login(read).await?);
        let said = user.as_ref().and_then(|u| read.json(u, "payload"));
        let (Some(user), Some(said), Some((team, login))) = (user, said, login) else {
            return Ok(Output::default());
        };
        let me = login.self_user_id.as_deref();
        let card = render::card(&self.source_id, &User::of(&user, &said), &team, me);
        let cards: Vec<_> = card.into_iter().collect();
        let profile = render::people_profile();
        let nodes = directory_parts(&profile, &[], &cards, &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
