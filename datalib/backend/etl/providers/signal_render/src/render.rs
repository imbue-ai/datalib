//! A Signal message, the chat it is in and the card of a person, as the
//! shared chat and contact models.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    Recipient as SentTo,
};
use datalib_etl_chat_common::FileKey;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_etl_signal::ingest::schema_raw::ChatItemAttachmentRow;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;

use crate::ids;
use crate::raw::{Message, Recipient};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 19;

pub const SOURCE_LABEL: &str = "Signal";
pub const PROVIDER: Provider = Provider::Signal;

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: PROVIDER,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::SIGNAL_CHAT,
        message_kind: crate::kinds::SIGNAL_MESSAGE,
        // The backup carries reactions, which nothing here reads yet.
        reaction_kind: crate::kinds::SIGNAL_REACTION,
        chat_entity_kind: ids::KIND_CHAT,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// All a message says of a person: what their card is found by, or for
/// someone with no such thing what to show.
#[derive(Debug, Clone)]
pub enum Who {
    Account,
    Handle(Handle),
    Named(String),
}

impl Who {
    pub fn read(handle: Option<&str>, name: Option<&str>) -> anyhow::Result<Self> {
        match (handle.map(Handle::rebuild), name) {
            (Some(Some(handle)), _) => Ok(Who::Handle(handle)),
            (None, Some(name)) => Ok(Who::Named(name.to_string())),
            _ => anyhow::bail!("a person with handle {handle:?} and name {name:?}"),
        }
    }

    /// Someone only a message names.
    pub fn by_aci(aci: &str) -> Self {
        Handle::signal_aci(aci).map_or_else(|| Who::Named(aci.to_string()), Who::Handle)
    }

    fn drawn(&self) -> Inline {
        match self {
            Who::Account => blocks::name("Me"),
            Who::Handle(handle) => blocks::by_handle(handle),
            Who::Named(name) => blocks::name(name),
        }
    }
}

/// `m` by `author`, `files` being the media name of each of its attachment
/// slots: none for one the download made no row for.
pub fn item(
    source_id: &str,
    m: &Message,
    author: Option<Who>,
    mentioned: &[Option<Who>],
    files: &[Option<String>],
) -> NormalizedChatItem {
    let id = ids::message(source_id, &m.chat_id, &m.author_id, m.date_sent);
    let mut item = NormalizedChatItem::new(id, Some(m.date_sent));
    (item.author_display, item.author_kind, item.author_handle) = match author {
        Some(Who::Account) => ("Me".to_string(), AuthorKind::Account, None),
        Some(Who::Handle(handle)) => (String::new(), AuthorKind::ByHandle, Some(handle)),
        Some(Who::Named(name)) => (name, AuthorKind::Named, None),
        None => {
            let shown = format!("recipient_{}", m.author_id);
            (shown, AuthorKind::Unknown, None)
        }
    };
    if let Some(text) = &m.said.text {
        (item.text, item.mentions) = with_mentions(text, mentioned);
    }
    let slots = m.said.attachments.iter().zip(files);
    let slots = slots.filter_map(|(meta, name)| {
        let name = name.as_ref()?;
        Some(NormalizedAttachment {
            href: None,
            file_name: meta.file_name.clone(),
            mime_type: meta.content_type.clone(),
            byte_len: None,
            source_url: None,
            ref_id: Some(name.clone()),
            key: Some(FileKey::of::<ChatItemAttachmentRow>(name)),
        })
    });
    item.attachments = slots.collect();
    if !item.attachments.is_empty() {
        item.kind = ItemKind::Attachment;
    }
    if !m.said.outgoing {
        item.recipients = vec![SentTo::the_account()];
    }
    item
}

/// `text` with each mention's `U+FFFC` placeholder drawn as whoever it
/// stands for, and the people mentioned, each once. A placeholder with no
/// readable ACI behind it is left as it was.
fn with_mentions(text: &str, mentioned: &[Option<Who>]) -> (Vec<Block>, Vec<Handle>) {
    let mut mentioned = mentioned.iter();
    let mut line: Vec<Inline> = Vec::new();
    // What was typed since the last chip.
    let mut typing = String::with_capacity(text.len());
    let mut handles: Vec<Handle> = Vec::new();
    for c in text.chars() {
        let who = match c {
            '\u{FFFC}' => mentioned.next().and_then(Option::as_ref),
            _ => None,
        };
        let Some(who) = who else {
            typing.push(c);
            continue;
        };
        typing.push('@');
        line.extend(blocks::typed_runs(&std::mem::take(&mut typing)));
        line.push(who.drawn());
        if let Who::Handle(handle) = who {
            if !handles.contains(handle) {
                handles.push(handle.clone());
            }
        }
    }
    if line.is_empty() {
        return (typed(&typing), handles);
    }
    line.extend(blocks::typed_runs(&typing));
    (vec![Block::Para(line)], handles)
}

/// The chat with `with`, all but what is said in it. One with a person is
/// named after them; a group has a title of its own.
pub fn chat(source_id: &str, chat_id: &str, with: &Recipient) -> NormalizedChat {
    let mut chat = NormalizedChat::new(ids::chat(source_id, chat_id), with.display());
    let handle = with.handles().into_iter().next();
    chat.named_after = handle
        .into_iter()
        .map(|handle| NamedPerson {
            shown: with.display(),
            handle: Some(handle),
        })
        .collect();
    chat
}

/// The card of someone with a number or an ACI, which ties the two
/// together: a link made through either finds the other.
pub fn card(source_id: &str, r: &Recipient) -> Option<ContactDoc> {
    let handles = r.handles();
    let first = handles.first()?;
    let mut contact = NormalizedContact::new(source_id, first.as_str(), ContactKind::Person);
    contact.names = r.display_name.iter().cloned().collect();
    contact.handles = handles.into_iter().map(ContactHandle::of).collect();
    Some(ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::recipient(source_id, &contact.key).uuid,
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
        provider: PROVIDER,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_RECIPIENT,
        render_version: RENDER_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mention is found by the handle of whoever it stands for; a
    /// placeholder with no one behind it stays as it was, and someone with
    /// no handle is shown by name.
    #[test]
    fn a_mention_is_found_by_its_handle() {
        let worf = Handle::tel("+12025550100").unwrap();
        let data = "00000000-0000-4000-8000-00000000000b";
        let (text, handles) = with_mentions(
            "\u{FFFC} and \u{FFFC}, then \u{FFFC}, \u{FFFC} and again \u{FFFC}",
            &[
                Some(Who::Handle(worf.clone())),
                Some(Who::by_aci(data)),
                None,
                Some(Who::Named("Q".into())),
                Some(Who::Handle(worf.clone())),
            ],
        );
        let data = Handle::signal_aci(data).unwrap();
        let [Block::Para(line)] = text.as_slice() else {
            panic!("{text:?}");
        };
        let who = line.iter().filter(|run| !matches!(run, Inline::Text(_)));
        assert_eq!(
            who.cloned().collect::<Vec<_>>(),
            [
                blocks::by_handle(&worf),
                blocks::by_handle(&data),
                blocks::name("Q"),
                blocks::by_handle(&worf),
            ]
        );
        assert!(blocks::draw(&text).contains("then \u{FFFC}, @Q"));
        assert_eq!(handles, [worf, data]);
    }

    /// Everyone with a number has a card; a group and the account, which
    /// have none, do not.
    #[test]
    fn everyone_with_a_number_has_a_card() {
        let r = |id: &str, phone: Option<&str>| Recipient {
            id: id.into(),
            phone: phone.map(String::from),
            ..Recipient::default()
        };
        let riker = card("src", &r("2", Some("+15550101702"))).expect("a card");
        assert_eq!(riker.contact.key, "tel:+15550101702");
        assert!(card("src", &r("3", None)).is_none());
        let account = datalib_etl_signal::ingest::keys::ACCOUNT;
        assert!(card("src", &r(account, None)).is_none());
    }
}
