//! What a row of msgstore reads as: a message, a reaction, a chat.

use anyhow::{Context, Result};
use datalib_etl_chat_common::organize::Who;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    FileKey, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedReaction, Recipient, UpstreamRef,
};
use datalib_etl_organize::Row;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_whatsapp::schema_raw::WaMediaFileRow;
use datalib_handle::Handle;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_schema::sections::ReadWith;

use crate::body::{body_of, Between, Detail};
use crate::ids;
use crate::people::with_mentions;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 28;

pub const SOURCE_LABEL: &str = "WhatsApp";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Whatsapp,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::WHATSAPP_CHAT,
        message_kind: crate::kinds::WHATSAPP_MESSAGE,
        reaction_kind: crate::kinds::WHATSAPP_REACTION,
        chat_entity_kind: ids::KIND_CHAT,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// What a `message` row and one of `message_add_on` say alike.
pub struct Sent {
    /// The jid of the chat it is in.
    pub chat: String,
    key_id: String,
    pub from_me: bool,
    at: Option<i64>,
}

impl Sent {
    pub fn read(row: &Row, chat: String) -> Result<Self> {
        Ok(Sent {
            chat,
            key_id: row.get("key_id").context("no key_id")?.to_string(),
            from_me: row.number::<i64>("from_me")? == Some(1),
            at: row.number("timestamp")?,
        })
    }
}

/// Where the message of `row` comes in its chat: as WhatsApp orders them.
pub fn order(row: &Row) -> Result<OrderKey> {
    let number = |column| Ok::<i64, anyhow::Error>(row.number(column)?.unwrap_or(0));
    let key = OrderKey::default().number(number("sort_id")?);
    Ok(key.number(number("timestamp")?).number(row.key().parse()?))
}

/// The place of the last message a chat with this mark was read to.
pub fn read_through(sort_id: i64) -> OrderKey {
    OrderKey::default().number(sort_id).number(i64::MAX)
}

/// What a message's own tables say of it, beyond its row.
#[derive(Default)]
pub struct Beside {
    /// What [`text_of`] says it says.
    pub text: Option<String>,
    pub attachment: Option<NormalizedAttachment>,
    pub detail: Option<Detail>,
    /// Who the digits after an `@` in its text are.
    pub mentioned: Vec<(String, Handle)>,
    pub reactions: Vec<NormalizedReaction>,
}

/// What a message says: its own text, or the caption of its media.
pub fn text_of(message: &Row, media: Option<&Row>) -> Option<String> {
    let caption = media.and_then(|media| media.get("media_caption"));
    let said = [message.get("text_data"), caption].into_iter().flatten();
    let mut said = said.filter(|text| !text.trim().is_empty());
    said.next().map(String::from)
}

pub fn item(
    source_id: &str,
    row: &Row,
    sent: &Sent,
    between: Between,
    beside: Beside,
) -> Result<NormalizedChatItem> {
    let id = ids::message(
        source_id,
        &sent.chat,
        &sent.key_id,
        i64::from(sent.from_me),
        sent.at,
    );
    let mut item = NormalizedChatItem::new(id, sent.at);
    let author = between.author.clone();
    (item.author_handle, item.author_display, item.author_kind) = author.signed();
    let typed = beside.text.as_deref().map(|text| {
        let held = |digits: &str| beside.mentioned.iter().find(|(d, _)| d == digits);
        with_mentions(text, |digits| {
            held(digits).map(|(_, handle)| handle.clone())
        })
    });
    let (text, mentions) = typed.unzip();
    let body = body_of(
        row.number("message_type")?.unwrap_or(0),
        text,
        beside.attachment.is_some(),
        beside.detail.as_ref(),
        between,
    );
    item.mentions = mentions.unwrap_or_default();
    (item.kind, item.text, item.place) = (body.kind, body.text, body.place);
    item.problems.extend(body.problem);
    item.attachments = beside.attachment.into_iter().collect();
    item.reactions = beside.reactions;
    if !sent.from_me {
        item.recipients = vec![Recipient::the_account()];
        item.read_with = Some(ReadWith::Document);
    }
    Ok(item)
}

/// A row of `message_media`: a file named by its path in the backup, whether
/// or not the backup holds it.
pub fn attachment(row: &Row) -> Result<NormalizedAttachment> {
    let own = |column| row.get(column).map(String::from);
    let path = own("file_path");
    let base = path.as_deref().and_then(|p| p.rsplit('/').next());
    Ok(NormalizedAttachment {
        href: None,
        file_name: own("media_name").or_else(|| base.map(String::from)),
        mime_type: own("mime_type"),
        byte_len: row.number("file_size")?,
        source_url: path.clone(),
        ref_id: path.clone(),
        key: path.map(FileKey::of::<WaMediaFileRow>),
    })
}

/// A file the message names and the backup's `Media/` does not hold.
pub fn not_held(path: &str) -> Problem {
    Problem::explained(
        Reason::FetchFailed,
        Some("attachment".to_string()),
        &format!("{path} is not among the media files the backup holds"),
    )
}

pub fn reaction(source_id: &str, sent: &Sent, emoji: Option<&str>, who: Who) -> NormalizedReaction {
    let id = ids::reaction(
        source_id,
        &sent.chat,
        &sent.key_id,
        i64::from(sent.from_me),
        sent.at,
    );
    let (reactor_handle, reactor_display, reactor_kind) = who.signed();
    NormalizedReaction {
        count: 1,
        reaction_uuid: id.uuid,
        reactor_handle,
        reactor_kind,
        reactor_display,
        emoji: emoji.unwrap_or("?").to_string(),
        image: None,
        date_ms: sent.at,
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
    }
}

/// The chat at `jid`: a group by its `subject`, one with a person by what
/// they are called. WhatsApp can store a blank subject, which is none.
pub fn chat(
    source_id: &str,
    jid: &str,
    subject: Option<&str>,
    with: impl FnOnce() -> NamedPerson,
) -> NormalizedChat {
    let id = ids::chat(source_id, jid);
    match subject.filter(|s| !s.trim().is_empty()) {
        Some(subject) => NormalizedChat::new(id, subject.to_string()),
        None => {
            let with = with();
            let mut chat = NormalizedChat::new(id, with.shown.clone());
            chat.named_after = vec![with];
            chat
        }
    }
}
