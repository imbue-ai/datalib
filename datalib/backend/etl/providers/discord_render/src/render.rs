//! A Discord message, and the conversation it is in, as the shared chat
//! model: one document per channel, thread, forum post or direct message.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact, Photo};
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedReaction, UpstreamRef,
};
use datalib_etl_chat_common::FileKey;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_discord::ingest::db::files_of;
use datalib_etl_discord::ingest::schema_raw::{is_webhook, DiscordAttachmentRow};
use datalib_etl_render::blocks::{self, Block, Inline};
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::embeds;
use crate::ids;
use crate::markdown::{mentioned, read};
use crate::raw::{said as text, Channel, Message, Names, User};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 10;

/// How much of the message a reply answers is quoted above it.
const REPLY_QUOTE_MAX: usize = 120;

pub const SOURCE_LABEL: &str = "Discord";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Discord,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::DISCORD_CHAT,
        message_kind: crate::kinds::DISCORD_MESSAGE,
        reaction_kind: crate::kinds::DISCORD_REACTION,
        chat_entity_kind: ids::KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

fn link(guild: Option<&str>, channel: &str, message: Option<&str>) -> String {
    let guild = guild.unwrap_or("@me");
    match message {
        Some(m) => format!("https://discord.com/channels/{guild}/{channel}/{m}"),
        None => format!("https://discord.com/channels/{guild}/{channel}"),
    }
}

/// A conversation, all but what is said in it.
pub fn build_chat(source_id: &str, names: Names<'_>, channel_id: &str) -> NormalizedChat {
    let channel = names.channel(channel_id);
    let named_after = match &channel {
        Some(ch) if ch.guild_id.is_none() && ch.name.is_none() => recipients(names, ch),
        _ => Vec::new(),
    };
    let display = display(channel.as_ref(), channel_id, &named_after);
    let conversation = ids::conversation(source_id, channel_id);
    let containers = place_of(names, channel_id).map(|p| {
        let server = server_node(source_id, &p.guild_id, names.guild(&p.guild_id));
        let channel = channel_node(source_id, &p.channel.id, &p.guild_id, p.channel.name);
        vec![server, channel]
    });
    let guild = channel.as_ref().and_then(|c| c.guild_id.as_deref());
    NormalizedChat {
        named_after,
        id: channel_id.to_string(),
        containers: containers.unwrap_or_default(),
        filed_under: Vec::new(),
        kind: None,
        chat_uuid: conversation.uuid.clone(),
        display,
        title: None,
        author: None,
        external_id: Some(conversation.natural_key),
        source_url: Some(link(guild, channel_id, None)),
        upstream_account: None,
        render_units: Vec::new(),
        // Each user's profile is their card under `People` ([`card`]), not
        // a copy in every conversation.
        account_handles: Vec::new(),
        inputs: Vec::new(),
    }
}

fn recipients(names: Names<'_>, channel: &Channel) -> Vec<NamedPerson> {
    let named = channel.recipients.iter().map(|id| NamedPerson {
        shown: label(names, id),
        handle: Handle::discord(id),
    });
    named.collect()
}

/// A channel's, a thread's or a group's own name, the people of a direct
/// message with none, and the channel's id when its row never arrived.
fn display(channel: Option<&Channel>, channel_id: &str, named_after: &[NamedPerson]) -> String {
    match channel.and_then(|c| c.name.as_deref()) {
        Some(name) => name.to_string(),
        None if !named_after.is_empty() => {
            let names: Vec<&str> = named_after.iter().map(|p| p.shown.as_str()).collect();
            names.join(", ")
        }
        None => channel_id.to_string(),
    }
}

fn label(names: Names<'_>, user_id: &str) -> String {
    let named = names.user(user_id);
    named.unwrap_or_else(|| user_id.to_string())
}

/// Where a conversation in a server is: the channel, and for a thread the
/// one it was started in. A direct message is in neither.
pub struct Place {
    pub guild_id: String,
    pub channel: Channel,
}

pub fn place_of(names: Names<'_>, channel_id: &str) -> Option<Place> {
    let channel = names.channel(channel_id)?;
    let guild_id = channel.guild_id.clone()?;
    let parent = match &channel.parent_id {
        Some(parent) if channel.is_thread => names.channel(parent),
        _ => None,
    };
    let channel = parent.unwrap_or(channel);
    Some(Place { guild_id, channel })
}

pub fn server_node(source_id: &str, guild_id: &str, name: Option<String>) -> DataNodeRow {
    let server = ids::server(source_id, guild_id);
    DataNodeRow::new(server.uuid, source_id, crate::kinds::DISCORD_SERVER)
        .named(name)
        .upstream(server.entity_kind, server.natural_key, None)
        .place()
}

pub fn channel_node(
    source_id: &str,
    channel_id: &str,
    guild_id: &str,
    name: Option<String>,
) -> DataNodeRow {
    let channel = ids::channel(source_id, channel_id);
    let server = server_node(source_id, guild_id, None);
    DataNodeRow::new(channel.uuid, source_id, crate::kinds::DISCORD_CHANNEL)
        .named(name)
        .upstream(channel.entity_kind, channel.natural_key, None)
        .place()
        .under(&Lineage::top().below(&server))
}

/// What building one message looks up.
pub struct Building<'a> {
    pub source_id: &'a str,
    pub names: Names<'a>,
    /// The account's own id, where the message has a reaction of its own.
    pub me: Option<&'a str>,
    pub channel_id: &'a str,
    /// The server the message's conversation is in.
    pub guild_id: Option<&'a str>,
}

impl Building<'_> {
    pub fn item(&self, m: &Message) -> NormalizedChatItem {
        let raw = &m.raw;
        let id = ids::message(self.source_id, &m.id);
        let (author_display, author_kind, author_handle) = self.author(raw);
        let kind = raw.get("type").and_then(Value::as_i64).unwrap_or(0);
        let mut problems = Vec::new();
        let note: Option<Vec<Inline>> = match system_note(kind, raw) {
            System::Said => None,
            System::Note(note) => {
                let who = person(&author_display, author_handle.as_ref());
                Some(
                    vec![who, blocks::text(" ")]
                        .into_iter()
                        .chain(note)
                        .collect(),
                )
            }
            System::Unknown => {
                problems.push(Problem::explained(
                    Reason::UncoveredType,
                    Some("type".to_string()),
                    &format!("a message of type {kind}, shown as its text alone"),
                ));
                None
            }
        };
        let content = text(raw, "content").unwrap_or("");
        let reply = self.replied_to(raw, kind);
        let mut mentions = mentioned(content);
        if note.is_some() {
            mentions.extend(moved(kind, raw).and_then(Handle::discord));
        }
        let is_event = note.is_some();
        let mut said: Vec<Block> = Vec::new();
        match note {
            Some(line) => said.push(Block::Para(line)),
            None => {
                said.extend(reply.as_ref().map(|r| self.reply_quote(r)));
                said.extend(read(content, self.names));
                said.extend(embeds::draw(raw, self.names));
            }
        }
        let attachments: Vec<NormalizedAttachment> =
            files_of(raw).into_iter().map(attachment).collect();
        let item_kind = match (is_event, attachments.is_empty()) {
            (true, _) => ItemKind::System,
            (false, true) => ItemKind::Text,
            (false, false) => ItemKind::Attachment,
        };
        NormalizedChatItem {
            place: None,
            message_uuid: id.uuid.clone(),
            reply_to: reply.map(|r| ids::message(self.source_id, &r.id).uuid),
            recipients: Vec::new(),
            mentions,
            author_handle,
            author_display,
            author_kind,
            date_ms: ids::ms(&m.id),
            // A snowflake names an instant and no clock.
            date_offset_secs: None,
            text: said,
            kind: item_kind,
            attachments,
            reactions: self.reactions(m),
            labels: Vec::new(),
            system_note: None,
            source_url: Some(link(self.guild_id, self.channel_id, Some(&m.id))),
            kind_label: None,
            source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
            is_aside: false,
            message_id_header: None,
            branch: Vec::new(),
            unread: false,
            replies: None,
            problems,
        }
    }

    /// A webhook posts under a name of its own; anyone else is their
    /// handle, and what they are called is on their card ([`card`]).
    fn author(&self, raw: &Value) -> (String, AuthorKind, Option<Handle>) {
        let author = raw.get("author").unwrap_or(&Value::Null);
        if is_webhook(raw) {
            return match text(author, "username") {
                Some(name) => (name.to_string(), AuthorKind::Named, None),
                None => ("Unknown".to_string(), AuthorKind::Unknown, None),
            };
        }
        match text(author, "id").and_then(Handle::discord) {
            Some(handle) => (String::new(), AuthorKind::ByHandle, Some(handle)),
            None => ("Unknown".to_string(), AuthorKind::Unknown, None),
        }
    }

    /// The message a reply answers, where its conversation holds it.
    fn replied_to(&self, raw: &Value, kind: i64) -> Option<Message> {
        if !matches!(kind, 19 | 23) {
            return None;
        }
        let reference = raw.get("message_reference")?;
        if text(reference, "channel_id").is_some_and(|c| c != self.channel_id) {
            return None;
        }
        let id = text(reference, "message_id")?;
        self.names.message(self.channel_id, id)
    }

    /// One line of what a reply answers, as Discord shows it above.
    fn reply_quote(&self, replied: &Message) -> Block {
        let (author, _, handle) = self.author(&replied.raw);
        let who = person(&author, handle.as_ref());
        let content = text(&replied.raw, "content").unwrap_or("");
        let first = content.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let mut said: String = first.chars().take(REPLY_QUOTE_MAX).collect();
        if said.len() < first.len() {
            said.push('…');
        }
        let mut line = vec![blocks::text("↪ "), who, blocks::text(" ")];
        line.extend(
            read(&said, self.names)
                .into_iter()
                .next()
                .map(first_runs)
                .unwrap_or_default(),
        );
        Block::Quote(vec![Block::Para(line)])
    }

    /// One reaction for the account's own, and one for everyone else's
    /// together: Discord counts who reacted and names nobody.
    fn reactions(&self, m: &Message) -> Vec<NormalizedReaction> {
        let mut out = Vec::new();
        let listed = m.raw.get("reactions").and_then(Value::as_array);
        for r in listed.into_iter().flatten() {
            let emoji = r.get("emoji").unwrap_or(&Value::Null);
            let name = text(emoji, "name").unwrap_or("?");
            let (key, shown) = match text(emoji, "id") {
                Some(id) => (id.to_string(), format!(":{name}:")),
                None => (name.to_string(), name.to_string()),
            };
            let count = r.get("count").and_then(Value::as_u64).unwrap_or(1);
            let mine = is_mine(r);
            let mut push = |who: &str, display: String, kind, handle, count: u64| {
                let id = ids::reaction(self.source_id, &m.id, &key, who);
                out.push(NormalizedReaction {
                    reaction_uuid: id.uuid,
                    reactor_handle: handle,
                    reactor_display: display,
                    reactor_kind: kind,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                    emoji: shown.clone(),
                    image: None,
                    date_ms: ids::ms(&m.id),
                    source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
                });
            };
            if mine {
                let handle = self.me.and_then(Handle::discord);
                let (display, kind) = match handle {
                    Some(_) => (String::new(), AuthorKind::ByHandle),
                    None => ("Me".to_string(), AuthorKind::Account),
                };
                push("me", display, kind, handle, 1);
            }
            let others = count.saturating_sub(u64::from(mine));
            if others > 0 {
                let display = match (mine, others) {
                    (true, 1) => "1 other".to_string(),
                    (true, n) => format!("{n} others"),
                    (false, 1) => "1 person".to_string(),
                    (false, n) => format!("{n} people"),
                };
                push("", display, AuthorKind::NoAuthor, None, others);
            }
        }
        out
    }
}

/// Whoever wrote or did something: their handle, or for a webhook the name
/// it posted under.
fn person(shown: &str, handle: Option<&Handle>) -> Inline {
    handle.map_or_else(|| blocks::name(shown), blocks::by_handle)
}

/// What the one line a block was read from says, apart from its quote or
/// its list.
fn first_runs(block: Block) -> Vec<Inline> {
    match block {
        Block::Para(runs) => Some(runs),
        Block::Quote(inside) => inside.into_iter().next().map(first_runs),
        Block::List { items, .. } => {
            let first = items.into_iter().flatten().next();
            first.map(first_runs)
        }
        other => Some(vec![Inline::Text(blocks::words(&[other]).text)]),
    }
    .unwrap_or_default()
}

/// A user's card under `People`: their names and their avatar's address.
/// Keyed by their handle, which is all their messages say of them, so it
/// is where a reader finds what to call them.
/// `account` is there for the account's own, with the email Discord tells
/// an account and nobody else.
pub fn card(
    source_id: &str,
    id: &str,
    user: &User,
    account: Option<Option<String>>,
) -> Option<ContactDoc> {
    let handle = Handle::discord(id)?;
    let mut contact = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
    for name in [&user.global_name, &user.username].into_iter().flatten() {
        if !contact.names.contains(name) {
            contact.names.push(name.clone());
        }
    }
    contact.handles.push(ContactHandle::of(handle));
    contact.photo = user.avatar.as_ref().map(|hash| {
        Photo::Url(format!(
            "https://cdn.discordapp.com/avatars/{id}/{hash}.png"
        ))
    });
    contact.account = account.is_some();
    let address = account.flatten().and_then(|email| Handle::email(&email));
    contact.handles.extend(address.map(ContactHandle::of));
    Some(ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::user(source_id, &contact.key).uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(people_node(source_id, ids::people(source_id).uuid)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    })
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Discord,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

/// Whether the account reacted to the message `raw`.
pub fn reacted(raw: &Value) -> bool {
    let listed = raw.get("reactions").and_then(Value::as_array);
    listed.into_iter().flatten().any(is_mine)
}

/// Whether the account is among who reacted.
fn is_mine(reaction: &Value) -> bool {
    ["me", "me_burst"]
        .iter()
        .any(|k| reaction.get(*k).and_then(Value::as_bool) == Some(true))
}

fn attachment(file: &Value) -> NormalizedAttachment {
    NormalizedAttachment {
        href: None,
        file_name: text(file, "filename").map(String::from),
        mime_type: text(file, "content_type").map(String::from),
        byte_len: file.get("size").and_then(Value::as_i64),
        // Discord's link is signed and runs out in a day.
        source_url: None,
        ref_id: text(file, "id").map(String::from),
        key: text(file, "id").map(FileKey::of::<DiscordAttachmentRow>),
    }
}

enum System {
    /// Something a person or an app said.
    Said,
    /// What happened, after the name of who did it.
    Note(Vec<Inline>),
    Unknown,
}

/// Who a message of `kind` says was added to a group or removed from it by
/// someone else.
fn moved(kind: i64, raw: &Value) -> Option<&str> {
    let first = raw.get("mentions").and_then(Value::as_array)?.first()?;
    let who = text(first, "id")?;
    let author = raw.get("author").and_then(|a| text(a, "id"));
    (kind == 1 || (kind == 2 && author != Some(who))).then_some(who)
}

/// What each of Discord's message types is (its API reference, "Message
/// Types").
fn system_note(kind: i64, raw: &Value) -> System {
    let content = text(raw, "content").unwrap_or("");
    let did = |what: &str| match moved(kind, raw) {
        Some(id) => vec![blocks::text(what), person(id, Handle::discord(id).as_ref())],
        None => vec![blocks::text(format!("{what}someone"))],
    };
    let note = match kind {
        0 | 19 | 20 | 23 | 24 | 46 => return System::Said,
        1 => return System::Note(did("added ")),
        2 if moved(kind, raw).is_some() => return System::Note(did("removed ")),
        2 => "left".to_string(),
        3 => "started a call".to_string(),
        4 => format!("renamed the conversation to {content}"),
        5 => "changed the conversation's icon".to_string(),
        6 => "pinned a message".to_string(),
        7 => "joined the server".to_string(),
        8..=11 => "boosted the server".to_string(),
        12 => format!("followed {content} into this channel"),
        14..=17 => "noted a change in the server's discovery listing".to_string(),
        18 => format!("started a thread: {content}"),
        21 => "started this thread from a message".to_string(),
        22 => "was reminded to invite people".to_string(),
        25 | 26 => "noted a subscription".to_string(),
        27 => format!("started a stage: {content}"),
        28 => format!("ended a stage: {content}"),
        29 => "became a speaker".to_string(),
        31 => format!("changed the stage's topic to {content}"),
        32 => "noted an app subscription".to_string(),
        36..=39 => "noted a change in the server's safety settings".to_string(),
        44 => "noted a purchase".to_string(),
        _ => return System::Unknown,
    };
    System::Note(vec![blocks::text(note)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{CHANNELS, GUILDS, MESSAGES, USERS};
    use datalib_etl_discord::ingest::schema_raw::message_key;
    use datalib_etl_organize::Known;
    use serde_json::json;

    const PICARD: &str = "1701";
    const RIKER: &str = "1702";

    fn known() -> Known {
        let user = |id: &str, name: &str| {
            let raw = json!({"id": id, "username": name.to_lowercase(), "global_name": name,
                "avatar": "a1b2"});
            USERS.row(id).set("payload", raw.to_string())
        };
        let channel = |id: &str, raw: Value| CHANNELS.row(id).set("payload", raw.to_string());
        let enterprise = json!({"name": "USS Enterprise"}).to_string();
        Known::holding([
            GUILDS.row("70").set("payload", enterprise),
            channel("71", json!({"type": 0, "name": "bridge", "guild_id": "70"})),
            channel(
                "73",
                json!({"type": 11, "name": "Warp core", "guild_id": "70", "parent_id": "71"}),
            ),
            channel("90", json!({"type": 1, "recipients": [{"id": RIKER}]})),
            user(PICARD, "Jean-Luc Picard"),
            user(RIKER, "Will Riker"),
        ])
    }

    fn message(id: &str, author: &str, content: &str) -> Value {
        json!({"id": id, "type": 0, "content": content, "author": {"id": author}})
    }

    fn chat(channel: &str) -> NormalizedChat {
        build_chat("src", Names(&known()), channel)
    }

    /// Each of `messages` built, all of them held.
    fn items(channel: &str, messages: Vec<Value>) -> Vec<NormalizedChatItem> {
        let row = |raw: &Value| {
            let id = raw["id"].as_str().unwrap();
            let key = message_key(channel, id.parse().unwrap());
            let message = MESSAGES.row(&key).set("payload", raw.to_string());
            message.set("channel_id", channel.to_string())
        };
        let known = known().and(messages.iter().map(row));
        let names = Names(&known);
        let b = Building {
            source_id: "src",
            names,
            me: Some(PICARD),
            channel_id: channel,
            guild_id: place_of(names, channel).map(|_| "70"),
        };
        let ids = messages.iter().map(|m| m["id"].as_str().unwrap());
        ids.map(|id| b.item(&names.message(channel, id).unwrap()))
            .collect()
    }

    #[test]
    fn a_channel_is_in_its_server_and_a_thread_in_its_channel() {
        let bridge = chat("71");
        assert_eq!(bridge.display, "bridge");
        let names: Vec<_> = bridge.containers.iter().map(|c| c.name.clone()).collect();
        assert_eq!(
            names,
            [Some("USS Enterprise".to_string()), Some("bridge".into())]
        );
        let thread = chat("73");
        assert_eq!(thread.display, "Warp core");
        assert_eq!(thread.containers[1].uuid, bridge.containers[1].uuid);
        assert_ne!(thread.chat_uuid, bridge.chat_uuid);
    }

    #[test]
    fn a_direct_message_is_named_after_who_is_in_it() {
        let dm = chat("90");
        assert_eq!(dm.display, "Will Riker");
        assert_eq!(dm.named_after.len(), 1);
        assert!(dm.containers.is_empty());
        assert_eq!(
            dm.source_url.as_deref(),
            Some("https://discord.com/channels/@me/90")
        );
        let item = items("90", vec![message("1", RIKER, "Poker?")]).remove(0);
        assert_eq!(
            item.source_url.as_deref(),
            Some("https://discord.com/channels/@me/90/1")
        );
    }

    /// A reply says what it answers, and is an edge to it; one whose
    /// message is not held is only its own words.
    #[test]
    fn a_reply_quotes_what_it_answers() {
        let mut reply = message("2", PICARD, "Make it so.");
        reply["type"] = json!(19);
        reply["message_reference"] = json!({"type": 0, "message_id": "1", "channel_id": "71"});
        let got = items(
            "71",
            vec![message("1", RIKER, "Shall we?\nNow?"), reply.clone()],
        );
        let body = datalib_etl_render::blocks::draw(&got[1].text);
        assert!(
            body.starts_with("> ↪ [1702](datalib:handle/discord/1702"),
            "{body}"
        );
        assert!(body.contains("Shall we?\n\nMake it so."), "{body}");
        assert_eq!(got[1].reply_to.as_ref(), Some(&got[0].message_uuid));
        let alone = items("71", vec![reply]);
        assert_eq!(
            datalib_etl_render::blocks::draw(&alone[0].text).trim_end(),
            "Make it so."
        );
        assert_eq!(alone[0].reply_to, None);
    }

    /// Discord counts reactions and names nobody but the account.
    #[test]
    fn a_reaction_is_the_accounts_own_and_a_count() {
        let mut m = message("1", RIKER, "Promoted!");
        m["reactions"] = json!([
            {"emoji": {"id": null, "name": "🖖"}, "count": 4, "me": true},
            {"emoji": {"id": "55", "name": "borg"}, "count": 1, "me": false},
        ]);
        let got = items("71", vec![m]).remove(0).reactions;
        let shown: Vec<(&str, &str, u32)> = got
            .iter()
            .map(|r| (r.emoji.as_str(), r.reactor_display.as_str(), r.count))
            .collect();
        assert_eq!(
            shown,
            [
                ("🖖", "", 1),
                ("🖖", "3 others", 3),
                (":borg:", "1 person", 1)
            ]
        );
        assert_eq!(got[0].reactor_kind, AuthorKind::ByHandle);
        assert_eq!(got[0].reactor_handle, Handle::discord(PICARD));
        assert_eq!(got[1].reactor_kind, AuthorKind::NoAuthor);
    }

    #[test]
    fn a_system_message_says_who_did_what() {
        let mut joined = message("1", RIKER, "");
        joined["type"] = json!(7);
        let mut thread = message("2", RIKER, "Warp core");
        thread["type"] = json!(18);
        let mut new = message("3", RIKER, "from the future");
        new["type"] = json!(99);
        let mut added = message("4", RIKER, "");
        added["type"] = json!(1);
        added["mentions"] = json!([{"id": PICARD}]);
        let mut left = message("5", RIKER, "");
        left["type"] = json!(2);
        left["mentions"] = json!([{"id": RIKER}]);
        let got = items("71", vec![joined, thread, new, added, left]);
        let line = |i: usize| {
            datalib_etl_render::blocks::draw(&got[i].text)
                .trim_end()
                .to_string()
        };
        let chip =
            |id: &str| datalib_etl_render::message::chip_link("", &Handle::discord(id).unwrap());
        let riker = chip(RIKER);
        assert_eq!(got[0].kind, ItemKind::System);
        assert_eq!(line(0), format!("{riker} joined the server"));
        assert_eq!(line(1), format!("{riker} started a thread: Warp core"));
        let picard = chip(PICARD);
        assert_eq!(line(3), format!("{riker} added {picard}"));
        assert_eq!(got[3].mentions, [Handle::discord(PICARD).unwrap()]);
        assert_eq!(line(4), format!("{riker} left"));
        assert!(got[4].mentions.is_empty());
        assert_eq!(
            datalib_etl_render::blocks::draw(&got[2].text).trim_end(),
            "from the future"
        );
        assert_eq!(got[2].problems.len(), 1, "a type nothing covers is said");
    }

    #[test]
    fn a_webhook_is_named_by_its_message() {
        let mut m = message("1", "55", "Deck 7 clear.");
        m["author"]["username"] = json!("Ship's computer");
        m["webhook_id"] = json!("55");
        let item = items("71", vec![m]).remove(0);
        assert_eq!(item.author_display, "Ship's computer");
        assert_eq!(item.author_handle, None);
    }

    /// Everyone's card is under the source's one `People`, and only the
    /// account's is the account, tied to its address.
    #[test]
    fn a_card_is_under_people_and_the_accounts_has_its_address() {
        let picard = User {
            username: Some("jlpicard".into()),
            global_name: Some("Jean-Luc Picard".into()),
            avatar: None,
        };
        let of = |h: &ContactHandle| h.handle.as_ref().unwrap().as_str().to_string();
        let handles = |c: &ContactDoc| c.contact.handles.iter().map(of).collect::<Vec<_>>();
        let address = Some("picard@enterprise.starfleet".to_string());
        let account = card("src", PICARD, &picard, Some(address)).unwrap();
        let people = account.address_book.as_ref().unwrap();
        assert_eq!(people.uuid, ids::people("src").uuid);
        assert!(account.contact.account);
        assert_eq!(
            handles(&account),
            ["discord:1701", "email:picard@enterprise.starfleet"]
        );
        let other = card("src", PICARD, &picard, None).unwrap();
        assert!(!other.contact.account);
        assert_eq!(handles(&other), ["discord:1701"]);
    }

    #[test]
    fn a_file_is_its_blob_and_never_its_signed_link() {
        let mut m = message("1", RIKER, "");
        m["attachments"] = json!([{"id": "5", "filename": "warp.png", "size": 12,
            "content_type": "image/png", "url": "https://cdn.discordapp.com/x?ex=1"}]);
        let item = items("71", vec![m]).remove(0);
        assert_eq!(item.kind, ItemKind::Attachment);
        assert_eq!(item.attachments[0].ref_id.as_deref(), Some("5"));
        assert_eq!(item.attachments[0].source_url, None);
    }
}
