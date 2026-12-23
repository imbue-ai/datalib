//! A Discord account's rows as nodes and documents: a conversation and
//! all it holds is one document, each server and channel one is in a
//! place, and each user a card.

use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow};
use datalib_etl_chat_common::organize::chat_documents;
use datalib_etl_chat_common::render::layout_params;
use datalib_etl_contact_common::{card_documents, people_node};
use datalib_etl_discord::ingest::db::{files_of, id_of};
use datalib_etl_discord::ingest::schema_raw::{split_message_key, DiscordAttachmentRow};
use datalib_etl_organize::{text, Known, Organize, Output, Reader, Source, Table, Units};
use datalib_etl_render::grid_index::RenderedNode;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

use crate::ids;
use crate::processor::nodes_of_record;
use crate::raw::{
    said, Message, Names, User, ACCOUNT, ATTACHMENTS, CHANNELS, GUILDS, MESSAGES, ROLES, USERS,
};
use crate::render::{self, RENDER_VERSION, SOURCE_LABEL};

/// The channel each conversation in a server is in: itself, or for a
/// thread the one it was started in.
static PLACED: Table = Table {
    name: "organize_placed",
    key: "conversation",
    columns: &[text("channel").indexed(), text("guild").indexed()],
};

/// `files_in` is the step whose blob store holds the files.
pub fn source(source_id: &str, files_in: &str) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![
            &ACCOUNT,
            &USERS,
            &GUILDS,
            &CHANNELS,
            &ROLES,
            &MESSAGES,
            &ATTACHMENTS,
        ],
        functions: vec![
            Box::new(Conversations {
                source_id: id(),
                files_in: files_in.to_string(),
            }),
            Box::new(Channels { source_id: id() }),
            Box::new(Servers { source_id: id() }),
            Box::new(People { source_id: id() }),
            Box::new(Users { source_id: id() }),
        ],
        params: format!("{} files in {files_in}", layout_params()),
        nodes_of_record: Box::new({
            let source_id = id();
            move |table, record| nodes_of_record(&source_id, table, record)
        }),
        ..Source::of(source_id)
    }
}

fn place(node: DataNodeRow) -> Output {
    let node = RenderedNode::new(node, Provider::Discord, SOURCE_LABEL, "", RENDER_VERSION);
    Output::emitted([node])
}

struct Conversations {
    source_id: String,
    files_in: String,
}

impl Conversations {
    /// The bytes of what `messages` carry, by file. One not fetched yet is
    /// left out, and one the blob store has lost is said to be missing.
    fn files(&self, messages: &[Message], known: &Known) -> BlobBundle {
        let mut out = BlobBundle::default();
        for m in messages {
            for file in files_of(&m.raw).into_iter().filter_map(id_of) {
                let edge = DiscordAttachmentRow::pk_recipe(&m.key, file);
                let row = known.get(&ATTACHMENTS, &edge);
                let Some(hash) = row.and_then(|r| r.get("blake3")) else {
                    continue;
                };
                match known.blob(hash) {
                    Some(blob) => out.add_stored(file, &self.files_in, blob, None),
                    None => out.mark_missing(file),
                }
            }
        }
        out
    }
}

#[async_trait]
impl Organize for Conversations {
    fn name(&self) -> &'static str {
        "conversation"
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&MESSAGES, "channel_id")]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&PLACED]
    }
    /// A busy channel is a great many messages.
    fn at_once(&self) -> usize {
        20
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let rows = read.list(&MESSAGES, "channel_id", unit).await?;
        let message = |row| {
            let raw = read.json(row, "payload")?;
            let (_, id) = split_message_key(row.key())?;
            let key = row.key().to_string();
            Some(Message { id, key, raw })
        };
        let messages: Vec<Message> = rows.iter().filter_map(message).collect();
        if messages.is_empty() {
            return Ok(Output::default());
        }
        // Only a reaction of the account's own names it.
        let me = match messages.iter().any(|m| render::reacted(&m.raw)) {
            true => read.whole(&ACCOUNT).await?.first().map(|a| a.key().into()),
            false => None,
        };
        let me: Option<String> = me;
        let (chat, files, placed) = read
            .settle(|known| {
                let names = Names(known);
                let me = me.as_deref();
                let chat = render::build_chat(&self.source_id, names, me, unit, &messages);
                let files = self.files(&messages, known);
                Ok((chat, files, render::place_of(names, unit)))
            })
            .await?;
        let profile = render::profile();
        let documents = chat_documents(&profile, &self.source_id, &self.files_in, &chat, &files)?;
        let placed = placed.map(|p| {
            let row = PLACED.row(unit).set("channel", p.channel.id);
            row.set("guild", p.guild_id)
        });
        Ok(Output {
            rows: placed.into_iter().collect(),
            ..Output::emitted(documents)
        })
    }
}

/// A channel a held conversation is in, as a place.
struct Channels {
    source_id: String,
}

#[async_trait]
impl Organize for Channels {
    fn name(&self) -> &'static str {
        "channel"
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&PLACED, "channel")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(guild) = read.ends(&PLACED, "channel", unit, "guild").await? else {
            return Ok(Output::default());
        };
        let channel = read.settle(|known| Ok(Names(known).channel(unit))).await?;
        let name = channel.and_then(|c| c.name);
        Ok(place(render::channel_node(
            &self.source_id,
            unit,
            &guild.first,
            name,
        )))
    }
}

struct Servers {
    source_id: String,
}

#[async_trait]
impl Organize for Servers {
    fn name(&self) -> &'static str {
        "server"
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&PLACED, "guild")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let name = read.settle(|known| Ok(Names(known).guild(unit))).await?;
        Ok(place(render::server_node(&self.source_id, unit, name)))
    }
}

/// The place every user's card is in.
struct People {
    source_id: String,
}

#[async_trait]
impl Organize for People {
    fn name(&self) -> &'static str {
        "people"
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::One("people")]
    }
    async fn build(&self, _: &str, read: &Reader) -> anyhow::Result<Output> {
        if !read.holds_any(&USERS).await? {
            return Ok(Output::default());
        }
        let uuid = ids::people(&self.source_id).uuid;
        Ok(place(people_node(&self.source_id, uuid)))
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
        RENDER_VERSION
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&USERS)]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let user = read.get(&USERS, unit).await?;
        let Some(user) = user.and_then(|u| read.json(&u, "payload")) else {
            return Ok(Output::default());
        };
        let account = read.get(&ACCOUNT, unit).await?;
        let account = account.map(|a| {
            let email = read.json(&a, "payload");
            email.and_then(|a| said(&a, "email").map(str::to_string))
        });
        let card = render::card(&self.source_id, unit, &User::of(&user), account);
        let cards: Vec<_> = card.into_iter().collect();
        let profile = render::people_profile();
        Ok(Output::emitted(card_documents(
            &profile,
            &cards,
            &self.source_id,
        )?))
    }
}
