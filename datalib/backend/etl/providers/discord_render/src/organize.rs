//! A Discord account's rows as nodes: each message and each reaction to
//! one, each conversation, each server and channel one is in, and each
//! user's card.

use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_contact_common::{directory_parts, people_node};
use datalib_etl_discord::ingest::db::{files_of, id_of};
use datalib_etl_discord::ingest::schema_raw::{split_message_key, DiscordAttachmentRow};
use datalib_etl_organize::{
    text, Function, Known, NodeParts, Output, Reader, Source, Table, Units,
};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

use crate::ids;
use crate::processor::nodes_of_record;
use crate::raw::{
    said, Message, Names, User, ACCOUNT, ATTACHMENTS, CHANNELS, GUILDS, MESSAGES, ROLES, USERS,
};
use crate::render::{self, RENDER_VERSION, SOURCE_LABEL};

/// The channel and the server of each conversation in one: the channel is
/// the conversation itself, or for a thread the one it was started in.
static PLACED: Table = Table {
    name: "organize_placed",
    key: "conversation",
    columns: &[text("channel").indexed(), text("guild").indexed()],
};

const PLACED_SAYS: &[(&str, &str)] = &[
    (
        "*",
        "Where each conversation is: the channel and the server it is in. A direct message is in \
         neither, and has no row.",
    ),
    (
        "conversation",
        "The conversation, by Discord's id for it: a channel, a thread or a direct message, a \
         `channels.id` of the raw store.",
    ),
    (
        "unit",
        "The same: `placed` is run once for each conversation.",
    ),
    (
        "channel",
        "The channel it is, or for a thread the one it was started in: a `channels.id` too.",
    ),
    (
        "guild",
        "The server, by Discord's id: a `guilds.id` of the raw store.",
    ),
];

static FUNCTIONS: &[Function] = &[
    // Where each conversation is, apart from it: a message needs that and
    // nothing else of its conversation, whose name may change.
    Function::new("placed", Units::Values(&MESSAGES, "channel_id")).writes(&PLACED, PLACED_SAYS),
    Function::new("message", Units::Rows(&MESSAGES)),
    // Every channel, thread and direct message a message is in, as the
    // document its messages are in.
    Function::new("conversation", Units::Values(&MESSAGES, "channel_id")),
    // A channel a held conversation is in, as a place.
    Function::new("channel", Units::Values(&PLACED, "channel")),
    Function::new("server", Units::Values(&PLACED, "guild")),
    // The place every user's card is in.
    Function::new("people", Units::One("people")),
    Function::new("user", Units::Rows(&USERS)),
];

pub struct Discord {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Discord {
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
            &ACCOUNT,
            &USERS,
            &GUILDS,
            &CHANNELS,
            &ROLES,
            &MESSAGES,
            &ATTACHMENTS,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "placed" => self.placed(unit, read).await,
            "message" => self.message(unit, read).await,
            "conversation" => self.conversation(unit, read).await,
            "channel" => self.channel(unit, read).await,
            "server" => self.server(unit, read).await,
            "people" => self.people(read).await,
            "user" => self.user(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        nodes_of_record(&self.source_id, table, record)
    }
}

fn place(node: DataNodeRow) -> anyhow::Result<Output> {
    let place = NodeParts::place(&node, Provider::Discord, SOURCE_LABEL)?;
    Ok(Output::nodes([place]))
}

impl Discord {
    async fn placed(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let placed = read
            .settle(|known| Ok(render::place_of(Names(known), unit)))
            .await?;
        let row = placed.map(|p| {
            let row = PLACED.row(unit).set("channel", p.channel.id);
            row.set("guild", p.guild_id)
        });
        Ok(Output::rows(row))
    }

    /// The bytes of what `m` carries, by file. One not fetched yet is left
    /// out, and one the blob store has lost is said to be missing.
    fn files(&self, m: &Message, known: &Known) -> BlobBundle {
        let mut out = BlobBundle::default();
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
        out
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some((channel_id, id)) = split_message_key(unit) else {
            anyhow::bail!("{unit:?} is no message's key");
        };
        let placed = read.get(&PLACED, channel_id).await?;
        let of = |column| placed.as_ref().and_then(|p| p.get(column));
        let found = read
            .settle(|known| Ok(Names(known).message(channel_id, &id)))
            .await?;
        let Some(m) = found else {
            return Ok(Output::default());
        };
        // Only a reaction of the account's own names it.
        let me = match render::reacted(&m.raw) {
            true => read.whole(&ACCOUNT).await?.first().map(|a| a.key().into()),
            false => None,
        };
        let me: Option<String> = me;
        let (item, files) = read
            .settle(|known| {
                let message = render::Building {
                    source_id: &self.source_id,
                    names: Names(known),
                    me: me.as_deref(),
                    channel_id,
                    guild_id: of("guild"),
                };
                Ok((message.item(&m), self.files(&m, known)))
            })
            .await?;
        let conversation = ids::conversation(&self.source_id, channel_id).uuid;
        let channel = of("channel").map(|c| ids::channel(&self.source_id, c).uuid);
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: channel.unwrap_or_else(|| conversation.clone()),
            document_uuid: conversation,
            upstream_account: None,
        };
        // Discord mints a message's id from when it was sent.
        let order = OrderKey::default().number(id.parse()?);
        Ok(Output::nodes(chat.message(item, order, &files)?))
    }

    async fn conversation(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let chat = read
            .settle(|known| Ok(render::build_chat(&self.source_id, Names(known), unit)))
            .await?;
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    async fn channel(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let placed = read.list(&PLACED, "channel", unit).await?;
        let Some(guild) = placed.first().and_then(|p| p.get("guild")) else {
            return Ok(Output::default());
        };
        let channel = read.settle(|known| Ok(Names(known).channel(unit))).await?;
        let name = channel.and_then(|c| c.name);
        place(render::channel_node(&self.source_id, unit, guild, name))
    }

    async fn server(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let name = read.settle(|known| Ok(Names(known).guild(unit))).await?;
        place(render::server_node(&self.source_id, unit, name))
    }

    async fn people(&self, read: &Reader) -> anyhow::Result<Output> {
        if read.whole(&ACCOUNT).await?.is_empty() {
            return Ok(Output::default());
        }
        let uuid = ids::people(&self.source_id).uuid;
        place(people_node(&self.source_id, uuid))
    }

    async fn user(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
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
        let nodes = directory_parts(&profile, &[], &cards, &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
