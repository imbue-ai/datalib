//! A Signal backup's rows as nodes: each message, each chat, and a card
//! for each person.

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl_chat_common::organize::{node_called, MESSAGES, PEOPLE};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_contact_common::{directory_parts, people_node};
use datalib_etl_organize::{Function, Known, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_signal::ingest::schema_raw::chat_item_attachment_id_recipe;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};

use crate::ids;
use crate::raw::{
    aci_of, decode, Message, Recipient, ATTACHMENTS, CHATS, CHAT_ITEMS, READ_MARKS, RECIPIENTS,
};
use crate::render::{self, Who, PROVIDER, RENDER_VERSION, SOURCE_LABEL};

static FUNCTIONS: &[Function] = &[
    Function::new("person", Units::Rows(&RECIPIENTS)).writes(&PEOPLE),
    // What a quote finds its message by.
    Function::new("called", Units::Rows(&CHAT_ITEMS)).writes(&MESSAGES),
    Function::new("message", Units::Rows(&CHAT_ITEMS)),
    Function::new("chat", Units::Values(&CHAT_ITEMS, "chat_id")),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    Function::new("card", Units::Rows(&RECIPIENTS)),
];

pub struct Signal {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Signal {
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
        vec![&RECIPIENTS, &CHATS, &CHAT_ITEMS, &ATTACHMENTS, &READ_MARKS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "person" => self.person(unit, read).await,
            "called" => self.called(unit, read).await,
            "message" => self.message(unit, read).await,
            "chat" => self.chat(unit, read).await,
            "people" => {
                let people = people_node(&self.source_id, ids::people(&self.source_id).uuid);
                let people = NodeParts::place(&people, PROVIDER, SOURCE_LABEL)?;
                Ok(Output::nodes([people]))
            }
            "card" => self.card(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

/// The message `id`, where it says anything a transcript can show: not a
/// call, a sticker, a change to the group or a deleted message.
async fn shown(source_id: &str, id: &str, read: &Reader) -> anyhow::Result<Option<Message>> {
    let Some(row) = read.get(&CHAT_ITEMS, id).await? else {
        return Ok(None);
    };
    let Some(payload) = read.json(&row, "payload") else {
        return Ok(None);
    };
    let said = match decode(payload) {
        Ok(said) => said,
        Err(e) => {
            read.report(problem_with(
                source_id,
                &format!("{}:{id}", CHAT_ITEMS.name),
                Severity::Error,
                Problem::record(Reason::Undeserializable, &format!("{e:#}")),
            ));
            return Ok(None);
        }
    };
    let of = |column| row.get(column).with_context(|| format!("no {column}"));
    let message = Message {
        chat_id: of("chat_id")?.to_string(),
        author_id: of("author_id")?.to_string(),
        date_sent: of("date_sent")?.parse()?,
        said,
    };
    let said = &message.said;
    let shows = said.text.is_some() || !said.attachments.is_empty();
    Ok(shows.then_some(message))
}

fn problem_with(source_id: &str, row: &str, severity: Severity, what: Problem) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Parse,
        Scope::Entity(row),
        None,
        severity,
        what,
    )
}

/// How a quote names the message it answers: Signal gives when that was
/// sent, and its author by a number only the phone that wrote it knows.
fn sent_at(chat_id: &str, date_sent: i64) -> String {
    format!("{chat_id} {date_sent}")
}

/// Whoever `id` is, by what a message needs of them.
async fn who(id: &str, read: &Reader) -> anyhow::Result<Option<Who>> {
    let row = read.get(&PEOPLE, id).await?;
    row.map(|r| Who::read(r.get("handle"), r.get("name")))
        .transpose()
}

impl Signal {
    async fn recipient(&self, id: &str, read: &Reader) -> anyhow::Result<Option<Recipient>> {
        let Some(row) = read.get(&RECIPIENTS, id).await? else {
            return Ok(None);
        };
        let own = |column| row.get(column).map(String::from);
        let payload = read.json(&row, "payload");
        let aci = payload.map(|p| aci_of(&p)).transpose();
        if let Err(sample) = &aci {
            read.report(problem_with(
                &self.source_id,
                &format!("recipients:{id}"),
                Severity::Warning,
                Problem::field("aci", Reason::CoercionFailed, sample),
            ));
        }
        Ok(Some(Recipient {
            id: id.to_string(),
            display_name: own("display_name"),
            phone: own("phone"),
            aci: aci.ok().flatten().flatten(),
        }))
    }

    async fn person(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let recipient = self.recipient(unit, read).await?;
        let row = recipient.map(|r| {
            let handle = r.handles().first().map(|h| h.as_str().to_string());
            let name = handle.is_none().then(|| r.display());
            PEOPLE.row(unit).set("handle", handle).set("name", name)
        });
        Ok(Output::rows(row))
    }

    async fn called(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = shown(&self.source_id, unit, read).await?.map(|m| {
            let node = ids::message(&self.source_id, &m.chat_id, &m.author_id, m.date_sent);
            let row = MESSAGES.row(unit);
            row.set("called", sent_at(&m.chat_id, m.date_sent))
                .set("node_uuid", node.uuid)
        });
        Ok(Output::rows(row))
    }

    /// The bytes of what the message carries, by file. One the blob store
    /// has lost is said to be missing.
    fn files(&self, unit: &str, slots: usize, known: &Known) -> (Vec<Option<String>>, BlobBundle) {
        let mut held = BlobBundle::default();
        let names = (0..slots).map(|slot| {
            let edge = known.get(&ATTACHMENTS, &chat_item_attachment_id_recipe(unit, slot))?;
            let name = edge.get("name")?;
            if let Some(hash) = edge.get("blake3") {
                match known.blob(hash) {
                    Some(blob) => held.add_stored(name, &self.files_in, blob, None),
                    None => held.mark_missing(name),
                }
            }
            Some(name.to_string())
        });
        (names.collect(), held)
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(m) = shown(&self.source_id, unit, read).await? else {
            return Ok(Output::default());
        };
        if read.get(&CHATS, &m.chat_id).await?.is_none() {
            return Ok(Output::default());
        }
        let author = match m.said.outgoing {
            true => Some(Who::Account),
            false => who(&m.author_id, read).await?,
        };
        let mut mentioned = Vec::new();
        for aci in &m.said.mentions {
            let Some(aci) = aci else {
                mentioned.push(None);
                continue;
            };
            let person = who(&format!("aci:{}", aci.replace('-', "")), read).await?;
            mentioned.push(Some(person.unwrap_or_else(|| Who::by_aci(aci))));
        }
        let slots = m.said.attachments.len();
        let (names, files) = read
            .settle(|known| Ok(self.files(unit, slots, known)))
            .await?;
        let mark = read.get(&READ_MARKS, unit).await?;
        let unread = mark.is_some_and(|mark| mark.get("read") == Some("0"));
        let mut item = render::item(&self.source_id, &m, author, &mentioned, &names);
        item.unread = unread && !m.said.outgoing;
        if let Some(quoted) = m.said.quotes_sent {
            item.reply_to = node_called(read, &sent_at(&m.chat_id, quoted)).await?;
        }
        let chat = ids::chat(&self.source_id, &m.chat_id).uuid;
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: chat.clone(),
            document_uuid: chat,
            upstream_account: None,
        };
        let order = OrderKey::default().number(m.date_sent);
        Ok(Output::nodes(chat.message(item, order, &files)?))
    }

    async fn chat(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&CHATS, unit).await? else {
            read.report(problem_with(
                &self.source_id,
                &format!("chats:{unit}"),
                Severity::Error,
                Problem::explained(
                    Reason::NoIdentity,
                    None,
                    "messages name this chat, which the backup does not hold",
                ),
            ));
            return Ok(Output::default());
        };
        let with = row.get("recipient_id").context("no recipient_id")?;
        let with = self.recipient(with, read).await?.unwrap_or(Recipient {
            id: with.to_string(),
            ..Recipient::default()
        });
        let chat = render::chat(&self.source_id, unit, &with);
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let recipient = self.recipient(unit, read).await?;
        let cards: Vec<_> = recipient
            .and_then(|r| render::card(&self.source_id, &r))
            .into_iter()
            .collect();
        let profile = render::people_profile();
        let nodes = directory_parts(&profile, &[], &cards, &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
