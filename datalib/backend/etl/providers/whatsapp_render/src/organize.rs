//! msgstore's rows as nodes: each message, with the reactions on it, each
//! chat, and a card for each person.

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl_chat_common::organize::{
    files_of, who as person_called, Who, CHATS as PLACED, PEOPLE,
};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_chat_common::types::{NamedPerson, NormalizedReaction};
use datalib_etl_contact_common::{directory_parts, people_node};
use datalib_etl_organize::{Function, NodeParts, Output, Reader, Row, Source, Table, Units};
use datalib_etl_whatsapp::schema_raw::{folder_of, WaMediaFileRow};
use datalib_handle::Handle;
use datalib_schema::problems::{Problem, Reason, Severity};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::body::{Between, Call, Detail, Location, SYSTEM_NOTICE};
use crate::ids;
use crate::people::{self, at_numbers, Person};
use crate::raw::{
    ADD_ONS, BOOK, CALLS, CALL_OF, CHATS, EMOJI, JIDS, LINKED_NAMES, MEDIA, MEDIA_FILES, MESSAGES,
    NUMBERS, PLACES,
};
use crate::render::{self, Beside, Sent, RENDER_VERSION, SOURCE_LABEL};

static FUNCTIONS: &[Function] = &[
    // Everyone a message can name, by jid: only that finds a linked id's
    // number, and who a mention's digits are.
    Function::new("person", Units::Values(&JIDS, "raw_string"))
        .and(Units::Rows(&BOOK))
        .writes(&PEOPLE),
    // A message has its chat's row number, and is minted from the jid.
    Function::new("placed", Units::Rows(&CHATS)).writes(&PLACED),
    Function::new("message", Units::Rows(&MESSAGES)),
    Function::new("chat", Units::Values(&MESSAGES, "chat_row_id")),
    // Says which reactions no message shows.
    Function::new("reaction", Units::Rows(&EMOJI)),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    // One card for a number and every linked id that stands for it.
    Function::new("card", Units::Values(&PEOPLE, "handle")),
];

pub struct Whatsapp {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Whatsapp {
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
            &CHATS,
            &JIDS,
            &MESSAGES,
            &MEDIA,
            &MEDIA_FILES,
            &ADD_ONS,
            &EMOJI,
            &CALL_OF,
            &CALLS,
            &PLACES,
            &NUMBERS,
            &LINKED_NAMES,
            &BOOK,
        ]
    }
    /// The first five an older WhatsApp lacks; the others are the
    /// download's own, there before any backup is.
    fn optional(&self) -> Vec<&'static Table> {
        vec![
            &CALL_OF,
            &CALLS,
            &PLACES,
            &NUMBERS,
            &LINKED_NAMES,
            &BOOK,
            &MEDIA_FILES,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "person" => {
                let (handle, name) = match person(unit, read).await?.who() {
                    Who::Handle(handle) => (Some(handle.as_str().to_string()), None),
                    Who::Named(name) => (None, Some(name)),
                    Who::Account => anyhow::bail!("the account has no jid of its own"),
                };
                let row = PEOPLE.row(unit).set("handle", handle).set("name", name);
                Ok(Output::rows([row]))
            }
            "placed" => {
                let row = read.get(&CHATS, unit).await?;
                let row = row.context("a unit is a row that is there")?;
                let jid = jid_of(&row, "jid_row_id", read).await?;
                Ok(Output::rows(
                    jid.map(|jid| PLACED.row(unit).set("called", jid)),
                ))
            }
            "message" => self.message(unit, read).await,
            "chat" => self.chat(unit, read).await,
            "reaction" => reaction_shown(unit, read).await,
            "people" => {
                let people = people_node(&self.source_id, ids::people(&self.source_id).uuid);
                let people = NodeParts::place(&people, Provider::Whatsapp, SOURCE_LABEL)?;
                Ok(Output::nodes([people]))
            }
            "card" => self.card(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

/// The jid whose row `column` names. A few seed rows spell theirs only in
/// two halves.
async fn jid_of(row: &Row, column: &str, read: &Reader) -> anyhow::Result<Option<String>> {
    let Some(rowid) = row.get(column) else {
        return Ok(None);
    };
    let jid = read.get(&JIDS, rowid).await?;
    Ok(jid.and_then(|jid| match jid.get("raw_string") {
        Some(whole) => Some(whole.to_string()),
        None => Some(format!("{}@{}", jid.get("user")?, jid.get("server")?)),
    }))
}

/// Everything the backup says of `jid`.
async fn person(jid: &str, read: &Reader) -> anyhow::Result<Person> {
    let mut person = Person {
        jid: jid.to_string(),
        ..Person::default()
    };
    for row in read.list(&JIDS, "raw_string", jid).await? {
        if let Some(number) = read.get(&NUMBERS, row.key()).await? {
            person.phone = jid_of(&number, "jid_row_id", read).await?;
        }
        if let Some(named) = read.get(&LINKED_NAMES, row.key()).await? {
            person.linked_name = named.get("display_name").map(String::from);
        }
    }
    let phone = person.phone.clone().filter(|phone| phone != jid);
    for jid in std::iter::once(jid).chain(phone.as_deref()) {
        let row = read.get(&BOOK, jid).await?;
        if let Some(Value::Array(entries)) = row.and_then(|row| read.json(&row, "rows")) {
            person.book.extend(entries);
        }
    }
    Ok(person)
}

/// Whoever `jid` is, by what a message needs of them.
async fn who(jid: &str, read: &Reader) -> anyhow::Result<Who> {
    let known = person_called(jid, read).await?;
    Ok(known.unwrap_or_else(|| people::who(jid, None)))
}

/// What the row of a message or a reaction says of its sending: none in a
/// chat with no jid.
async fn sent(row: &Row, read: &Reader) -> anyhow::Result<Option<Sent>> {
    let Some(chat) = row.get("chat_row_id") else {
        return Ok(None);
    };
    let chat = read.get(&PLACED, chat).await?;
    let jid = chat.and_then(|chat| chat.get("called").map(String::from));
    jid.map(|jid| Sent::read(row, jid)).transpose()
}

/// Who sent it. A chat with one person leaves out that they did, so it is
/// whoever the chat is with.
async fn sender(row: &Row, sent: &Sent, read: &Reader) -> anyhow::Result<Who> {
    if sent.from_me {
        return Ok(Who::Account);
    }
    let sender = jid_of(row, "sender_jid_row_id", read).await?;
    who(sender.as_deref().unwrap_or(&sent.chat), read).await
}

fn no_identity(why: &str) -> Problem {
    Problem::explained(Reason::NoIdentity, None, why)
}

/// Why the message of `row` is nowhere to be seen.
fn report_chatless(row: &Row, read: &Reader) {
    let chat = row.get("chat_row_id");
    // Every msgstore ships this row: an artifact of its schema, and no
    // message.
    if chat == Some("-1") && row.get("key_id") == Some("-1") {
        return;
    }
    let notice = row.get("message_type") == Some(&SYSTEM_NOTICE.to_string());
    let (severity, what) = match chat {
        // As a deleted chat leaves behind: nothing anyone wrote is lost.
        Some(chat) if notice => {
            let why =
                format!("a system notice in chat_row_id {chat}, which the backup no longer has");
            let what = Problem::lossy_explained("system_notice_without_chat", None, &why);
            (Severity::Warning, what)
        }
        Some(chat) => {
            let why = format!("its chat_row_id {chat} names no chat this render kept");
            (Severity::Error, no_identity(&why))
        }
        None => (Severity::Error, no_identity("it has no chat_row_id")),
    };
    read.report_row(&MESSAGES, row.key(), severity, what);
}

async fn reaction_shown(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let Some(row) = read.get(&ADD_ONS, unit).await? else {
        return Ok(Output::default());
    };
    let Some(on) = row.get("parent_message_row_id") else {
        return Ok(Output::default());
    };
    let on_shown = match read.get(&MESSAGES, on).await? {
        Some(message) => sent(&message, read).await?.is_some(),
        None => false,
    };
    let why = if !on_shown {
        format!("the reaction's message {on} is not one this render kept")
    } else if sent(&row, read).await?.is_none() {
        let chat = row.get("chat_row_id");
        format!("the reaction's chat_row_id {chat:?} names no chat this render kept")
    } else {
        return Ok(Output::default());
    };
    read.report_row(&ADD_ONS, unit, Severity::Error, no_identity(&why));
    Ok(Output::default())
}

impl Whatsapp {
    async fn reactions(&self, on: &str, read: &Reader) -> anyhow::Result<Vec<NormalizedReaction>> {
        let mut out = Vec::new();
        for row in read.list(&ADD_ONS, "parent_message_row_id", on).await? {
            let Some(emoji) = read.get(&EMOJI, row.key()).await? else {
                continue;
            };
            let Some(sent) = sent(&row, read).await? else {
                continue;
            };
            let who = sender(&row, &sent, read).await?;
            let reaction = render::reaction(&self.source_id, &sent, emoji.get("reaction"), who);
            out.push((row.key().parse::<i64>()?, reaction));
        }
        out.sort_by_key(|(rowid, _)| *rowid);
        Ok(out.into_iter().map(|(_, reaction)| reaction).collect())
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&MESSAGES, unit).await?;
        let row = row.context("a unit is a row that is there")?;
        let Some(sent) = sent(&row, read).await? else {
            report_chatless(&row, read);
            return Ok(Output::default());
        };
        let mut beside = Beside {
            reactions: self.reactions(unit, read).await?,
            ..Beside::default()
        };
        // The other side of a call; of a group's, the group.
        let mut peer = sent.chat.clone();
        if let Some(of) = read.get(&CALL_OF, unit).await? {
            let call = of.get("call_log_row_id").context("no call_log_row_id")?;
            if let Some(call) = read.get(&CALLS, call).await? {
                beside.detail = Some(Detail::Call(Call::read(&call)?));
                let in_group = call.number::<i64>("group_jid_row_id")?.unwrap_or(0) > 0;
                let with = jid_of(&call, "jid_row_id", read).await?;
                peer = with.filter(|_| !in_group).unwrap_or(peer);
            }
        }
        if let Some(place) = read.get(&PLACES, unit).await? {
            beside.detail = Some(Detail::Location(Location::read(&place)?));
        }
        for (_, digits) in at_numbers(row.get("text_data").unwrap_or_default()) {
            for server in ["s.whatsapp.net", "lid"] {
                let known = person_called(&format!("{digits}@{server}"), read).await?;
                if let Some(Who::Handle(handle)) = known {
                    beside.mentioned.push((digits.to_string(), handle));
                    break;
                }
            }
        }
        let media = read.get(&MEDIA, unit).await?;
        beside.attachment = media.map(|row| render::attachment(&row)).transpose()?;
        let path = beside.attachment.as_ref().and_then(|a| a.ref_id.clone());
        let held = match &path {
            Some(path) => read.get(&MEDIA_FILES, &WaMediaFileRow::id_of(path)).await?,
            None => None,
        };
        let between = Between {
            author: sender(&row, &sent, read).await?,
            peer: who(&peer, read).await?,
        };
        let mut item = render::item(&self.source_id, &row, &sent, between, beside)?;
        if let (Some(path), None) = (&path, held) {
            item.problems.push(render::not_held(path));
        }
        let items = std::slice::from_ref(&item);
        let folder = path.as_deref().map_or("", folder_of);
        let bundle = read.settle(|known| {
            Ok(files_of::<WaMediaFileRow>(
                items,
                &MEDIA_FILES,
                folder,
                &self.files_in,
                known,
            ))
        });
        let bundle = bundle.await?;
        let document = ids::chat(&self.source_id, &sent.chat).uuid;
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: document.clone(),
            document_uuid: document,
            upstream_account: None,
        };
        let order = render::order(&row)?;
        Ok(Output::nodes(chat.message(item, order, &bundle)?))
    }

    async fn chat(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&CHATS, unit).await? else {
            return Ok(Output::default());
        };
        let Some(jid) = jid_of(&row, "jid_row_id", read).await? else {
            let names = row.get("jid_row_id");
            let why = format!("its jid_row_id {names:?} names no jid row, so the chat has no id");
            read.report_row(&CHATS, unit, Severity::Error, no_identity(&why));
            return Ok(Output::default());
        };
        let with = person(&jid, read).await?;
        let chat = render::chat(&self.source_id, &jid, row.get("subject"), || NamedPerson {
            shown: with.label(),
            handle: with.who().handle().cloned(),
        });
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let mut own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        let mark = row.number("last_read_message_sort_id")?;
        own.read_through = mark.map(render::read_through);
        Ok(Output::nodes([own]))
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let handle = Handle::rebuild(unit).context("a handle this wrote")?;
        let mut known_by = Vec::new();
        for row in read.list(&PEOPLE, "handle", unit).await? {
            known_by.push(person(row.key(), read).await?);
        }
        let card = people::card(&self.source_id, handle, &known_by);
        let cards: Vec<_> = card.into_iter().collect();
        let profile = people::people_profile();
        let nodes = directory_parts(&profile, &[], &cards, &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
