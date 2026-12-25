//! `chat.db`'s rows as nodes: each message, with the tapbacks on it, and
//! each chat.

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl_apple_messages::schema_raw::TAPBACKS_BY_TARGET;
use datalib_etl_chat_common::organize::CHATS as PLACED;
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_chat_common::types::NormalizedReaction;
use datalib_etl_organize::{Function, Output, Reader, Row, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_schema::problems::{Problem, Reason, Severity};

use crate::raw::{Message, ATTACHED, CHATS, FILES, HANDLES, IN_CHATS, MEMBERS, MESSAGES};
use crate::render::{self, Who, RENDER_VERSION};

static FUNCTIONS: &[Function] = &[
    // A chat's node is minted from its guid, and a message has its rowid.
    Function::new("placed", Units::Rows(&CHATS)).writes(&PLACED),
    Function::new("message", Units::Rows(&MESSAGES)),
    Function::new("chat", Units::Rows(&CHATS)),
];

pub struct AppleMessages {
    pub source_id: String,
}

#[async_trait]
impl Source for AppleMessages {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        layout_params().to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &CHATS, &HANDLES, &MEMBERS, &IN_CHATS, &MESSAGES, &ATTACHED, &FILES,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "placed" => {
                let row = read.get(&CHATS, unit).await?;
                let row = row.context("a unit is a row that is there")?;
                let guid = row.get("guid").context("no guid")?;
                let row = PLACED.row(unit).set("called", guid.to_string());
                Ok(Output::rows([row]))
            }
            "message" => self.message(unit, read).await,
            "chat" => self.chat(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

/// The message of `row`, and the chat it is in. A damaged database may put
/// it in several, and it is in the last, so that no node is in two.
async fn placed(row: &Row, read: &Reader) -> anyhow::Result<(Message, Option<Row>)> {
    let m = Message::read(row)?;
    let chats = read.list(&IN_CHATS, IN_CHATS.key, row.key()).await?;
    for chat in named_in(&chats, "chat_id")?.iter().rev() {
        if let Some(chat) = read.get(&PLACED, &chat.to_string()).await? {
            return Ok((m, Some(chat)));
        }
    }
    Ok((m, None))
}

/// Those of `chat` that rows of `message` hold.
async fn of_chat(rows: Vec<Row>, chat: &Row, read: &Reader) -> anyhow::Result<Vec<Message>> {
    let mut out = Vec::new();
    for row in &rows {
        let (m, of) = placed(row, read).await?;
        out.extend(of.filter(|of| of.key() == chat.key()).map(|_| m));
    }
    Ok(out)
}

/// The rowids `column` of a join table's `rows` name, in order.
fn named_in(rows: &[Row], column: &str) -> anyhow::Result<Vec<i64>> {
    let ids = rows.iter().filter_map(|r| r.get(column));
    let mut ids = ids.map(str::parse).collect::<Result<Vec<i64>, _>>()?;
    ids.sort_unstable();
    Ok(ids)
}

async fn handle(rowid: Option<&String>, read: &Reader) -> anyhow::Result<Option<String>> {
    let Some(rowid) = rowid else { return Ok(None) };
    let row = read.get(&HANDLES, rowid).await?;
    Ok(row.and_then(|r| r.get("id").map(String::from)))
}

/// Who `m`, in `chat`, is from. One that names nobody is from whoever the
/// chat is with.
async fn sender(m: &Message, chat: &Row, read: &Reader) -> anyhow::Result<Who> {
    if m.from_me {
        return Ok(Who::Account);
    }
    if let Some(id) = handle(m.handle.as_ref(), read).await? {
        return Ok(Who::Handle(id));
    }
    let chat = read.get(&CHATS, chat.key()).await?;
    let with = chat.and_then(|c| c.get("chat_identifier").map(String::from));
    Ok(with.map_or(Who::Unknown, Who::Handle))
}

impl AppleMessages {
    /// The tapbacks on the message `guid` of `chat`.
    async fn tapbacks(
        &self,
        chat: &Row,
        guid: &str,
        read: &Reader,
    ) -> anyhow::Result<Vec<NormalizedReaction>> {
        let mut said = Vec::new();
        let on_it = read.list(&MESSAGES, TAPBACKS_BY_TARGET.name, guid).await?;
        for m in of_chat(on_it, chat, read).await? {
            let tapback = m.tapback.as_ref().context("only a tapback is on one")?;
            let who = sender(&m, chat, read).await?;
            let reaction = render::reaction(&self.source_id, &m, tapback, &who);
            said.push(((m.date, m.rowid), (tapback.withdrawn, reaction)));
        }
        said.sort_by_key(|(at, _)| *at);
        Ok(render::still_on(said.into_iter().map(|(_, t)| t).collect()))
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&MESSAGES, unit).await?;
        let row = row.context("a unit is a row that is there")?;
        let (m, chat) = placed(&row, read).await?;
        let Some(chat) = chat else {
            let named = read.list(&IN_CHATS, IN_CHATS.key, unit).await?;
            let why = match named_in(&named, "chat_id")?.last() {
                Some(chat) => format!(
                    "chat_message_join puts it in chat {chat}, which the chat table does not have"
                ),
                None => "no chat_message_join row puts it in a chat".to_string(),
            };
            let what = Problem::explained(Reason::NoIdentity, None, &why);
            read.report_row(&MESSAGES, unit, Severity::Error, what);
            return Ok(Output::default());
        };
        if m.tapback.is_some() {
            return Ok(Output::default());
        }
        let mut attachments = Vec::new();
        let attached = read.list(&ATTACHED, ATTACHED.key, unit).await?;
        for file in named_in(&attached, "attachment_id")? {
            let row = read.get(&FILES, &file.to_string()).await?;
            attachments.extend(row.map(|row| render::attachment(&row)).transpose()?);
        }
        let who = sender(&m, &chat, read).await?;
        let other = m.event.as_ref().and_then(|e| e.other.as_ref());
        let other = handle(other, read).await?;
        let mut item = render::item(&self.source_id, &m, &who, other.as_deref(), attachments);
        item.reactions = self.tapbacks(&chat, &m.guid, read).await?;
        if let Some(first) = &m.thread_of {
            let found = read.list(&MESSAGES, "guid", first).await?;
            let found = of_chat(found, &chat, read).await?;
            let shown = found.iter().find(|first| first.tapback.is_none());
            item.reply_to = shown.map(|first| render::message_id(&self.source_id, first).uuid);
        }
        let guid = chat.get("called").context("a chat with no guid")?;
        let document = render::chat_id(&self.source_id, guid).uuid;
        let order = OrderKey::default()
            .number(item.date_ms.unwrap_or_default())
            .number(m.rowid);
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: "",
            place_uuid: document.clone(),
            document_uuid: document,
            upstream_account: None,
        };
        let no_files = BlobBundle::default();
        Ok(Output::nodes(chat.message(item, order, &no_files)?))
    }

    async fn chat(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&CHATS, unit).await?;
        let row = row.context("a unit is a row that is there")?;
        let mut members = Vec::new();
        let named = read.list(&MEMBERS, MEMBERS.key, unit).await?;
        for member in named_in(&named, "handle_id")? {
            members.extend(handle(Some(&member.to_string()), read).await?);
        }
        let guid = row.get("guid").context("no guid")?;
        let chat = render::chat(&self.source_id, guid, &row, members);
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }
}
