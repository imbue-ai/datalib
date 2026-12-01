//! Signal's parsed render units, in the shape `chat-common` renders.
//!
//! Everything below turns Signal's parse output into the normalized
//! types, so one renderer serves it and the seven other chat sources
//! alike.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_handle::Handle;
use std::collections::HashMap;

use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, Recipient, UpstreamRef,
};
use datalib_etl_render::inputs::{Inputs, Lookup};

use super::ids;
use super::parse::{ParsedChat, ParsedChatItem, ParsedRecipient, ParsedSignal};

/// A render unit whose document this run could not build, and why: a
/// `problems` row on that document rather than a skip nobody sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unrendered {
    pub document_uuid: String,
    pub why: String,
}

/// One `NormalizedChat` per chat, rendered as one document under the
/// chat's own uuid.
pub fn to_chats(parsed: &ParsedSignal, source_id: &str) -> (Vec<NormalizedChat>, Vec<Unrendered>) {
    let mut chats = Vec::with_capacity(parsed.docs.len());
    let mut unrendered = Vec::new();

    for doc in &parsed.docs {
        let Some(chat) = parsed.chats.get(&doc.chat_id) else {
            unrendered.push(Unrendered {
                document_uuid: ids::chat(source_id, &doc.chat_id).uuid,
                why: format!(
                    "its messages name chat {}, which the parse did not read",
                    doc.chat_id
                ),
            });
            continue;
        };
        let chat_id = ids::chat(source_id, &chat.id);
        // Recipients are declared as they are looked up, on the chat's
        // inputs.
        let no_inputs = Inputs::default();
        let inputs = parsed.inputs.get(&chat.id).unwrap_or(&no_inputs);
        let recipients = inputs.lookup("recipients", &parsed.recipients);
        let by_aci: HashMap<&str, &str> = parsed
            .recipients
            .values()
            .filter_map(|r| Some((r.aci.as_deref()?, r.id.as_str())))
            .collect();

        // An item with neither text nor an attachment (a chat update, a
        // call, a sticker, a deleted message, a payload that would not
        // decode, …) is nothing a transcript can show.
        let shown: Vec<&ParsedChatItem> = doc
            .items
            .iter()
            .filter(|i| i.text.is_some() || !i.attachments.is_empty())
            .collect();
        let sent_at = quote_targets(source_id, &chat.id, &shown);
        let items: Vec<NormalizedChatItem> = shown
            .iter()
            .map(|item| {
                let mut it = to_item(recipients, &by_aci, chat, item, source_id);
                it.reply_to = item
                    .quotes_sent
                    .and_then(|t| sent_at.get(&t).cloned().flatten());
                it
            })
            .collect();

        chats.push(NormalizedChat {
            named_after: named_after(recipients, chat),
            id: chat.id.clone(),
            containers: Vec::new(),
            filed_under: Vec::new(),
            chat_uuid: chat_id.uuid.clone(),
            display: recipient_display(recipients, chat),
            // `None`, so chat-common derives the familiar
            // "Signal · {recipient}" heading rather than us restating it.
            title: None,
            author: None,
            account: None,
            project: None,
            external_id: Some(chat_id.natural_key),
            upstream_account: None,
            // Signal Android backups expose no per-thread web URL.
            source_url: None,
            org_uuid: None,
            org_name: None,
            render_units: vec![NormalizedDoc {
                orphan_reactions: Vec::new(),
                document_uuid: chat_id.uuid,
                source_ref: None,
                items,
            }],
            contacts: contacts_of(recipients, &doc.items, source_id),
            inputs: inputs.declared(),
        });
    }
    (chats, unrendered)
}

/// Each shown message's uuid by its `date_sent`, which is how a quote
/// names its target; `None` where two messages share the stamp, since the
/// quote's author number belongs to the backup that wrote it and cannot
/// tell them apart.
fn quote_targets(
    source_id: &str,
    chat_id: &str,
    shown: &[&ParsedChatItem],
) -> HashMap<i64, Option<String>> {
    let mut at: HashMap<i64, Option<String>> = HashMap::new();
    for item in shown {
        let uuid = ids::message(source_id, chat_id, &item.author_id, item.date_sent).uuid;
        at.entry(item.date_sent)
            .and_modify(|held| *held = None)
            .or_insert(Some(uuid));
    }
    at
}

fn to_item(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    by_aci: &HashMap<&str, &str>,
    chat: &ParsedChat,
    item: &ParsedChatItem,
    source_id: &str,
) -> NormalizedChatItem {
    let attachments: Vec<NormalizedAttachment> = item
        .attachments
        .iter()
        .map(|a| NormalizedAttachment {
            // chat-common fills this in once it has materialized the
            // bytes for the `ref_id` below.
            href: None,
            file_name: a.file_name.clone(),
            // The bundle's own `is_image` flag has no place in the
            // normalized shape, which reads image-ness off the MIME
            // type; keep the flag's answer when upstream gave no type.
            mime_type: a
                .content_type
                .clone()
                .or_else(|| a.is_image.then(|| "image/*".to_string())),
            byte_len: None,
            source_url: None,
            ref_id: Some(a.ref_id.clone()),
            key: Some(datalib_etl_chat_common::FileKey::of::<
                datalib_etl_signal::ingest::schema_raw::ChatItemAttachmentRow,
            >(&a.ref_id)),
        })
        .collect();

    let id = ids::message(source_id, &chat.id, &item.author_id, item.date_sent);
    let (text, mentions) = match &item.text {
        Some(text) => {
            let (text, mentions) = with_mentions(recipients, by_aci, text, &item.mentions);
            (Some(text), mentions)
        }
        None => (None, Vec::new()),
    };
    NormalizedChatItem {
        reply_to: None,
        message_uuid: id.uuid,
        author_handle: author_handle(recipients, item),
        author_kind: author_kind(recipients, item),
        author_display: author_display(recipients, item),
        date_ms: Some(item.date_sent),
        date_offset_secs: None,
        text,
        kind: if attachments.is_empty() {
            ItemKind::Text
        } else {
            ItemKind::Attachment
        },
        attachments,
        reactions: Vec::new(),
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: None,
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
        is_aside: false,
        branch: Vec::new(),
        unread: item.unread,
        replies: None,
        recipients: (!item.outgoing)
            .then(Recipient::the_account)
            .into_iter()
            .collect(),
        mentions,
        problems: Vec::new(),
    }
}

/// `text` with each mention's `U+FFFC` placeholder written as `@Name`,
/// and the people mentioned, each once: by number where Signal has it,
/// as an author is, else by ACI. A placeholder with no readable ACI
/// behind it is left as it was.
fn with_mentions(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    by_aci: &HashMap<&str, &str>,
    text: &str,
    acis: &[Option<String>],
) -> (String, Vec<Handle>) {
    let mut acis = acis.iter();
    let mut out = String::with_capacity(text.len());
    let mut mentioned: Vec<Handle> = Vec::new();
    for c in text.chars() {
        let aci = match c {
            '\u{FFFC}' => acis.next().and_then(Option::as_deref),
            _ => None,
        };
        let Some(aci) = aci else {
            out.push(c);
            continue;
        };
        let recipient = by_aci.get(aci).and_then(|id| recipients.get(id));
        out.push('@');
        out.push_str(&recipient.map_or_else(|| aci.to_string(), |r| r.display()));
        let handle = recipient
            .and_then(|r| handles_of(r).into_iter().next())
            .or_else(|| Handle::signal_aci(aci));
        if let Some(handle) = handle.filter(|h| !mentioned.contains(h)) {
            mentioned.push(handle);
        }
    }
    (out, mentioned)
}

fn recipient_display(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    chat: &ParsedChat,
) -> String {
    recipients
        .get(&chat.recipient_id)
        .map(|r| r.display())
        .unwrap_or_else(|| format!("recipient_{}", chat.recipient_id))
}

/// Who a one-to-one chat is named after: the person on the other end,
/// by their number else their account id. A group, which has a title,
/// names nobody.
fn named_after(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    chat: &ParsedChat,
) -> Vec<NamedPerson> {
    let Some(r) = recipients.get(&chat.recipient_id) else {
        return Vec::new();
    };
    match handles_of(r).into_iter().next() {
        Some(handle) => vec![NamedPerson {
            shown: r.display(),
            handle: Some(handle),
        }],
        None => Vec::new(),
    }
}

/// A recipient's handles: their number, where the backup has it, and
/// their ACI. The number first, so one link covers every app that
/// reaches them by it; a recipient known by PNI alone has none.
fn handles_of(r: &ParsedRecipient) -> Vec<Handle> {
    [
        r.identifier.as_deref().and_then(Handle::tel),
        r.aci.as_deref().and_then(Handle::signal_aci),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn author_handle(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    item: &ParsedChatItem,
) -> Option<Handle> {
    if item.outgoing {
        return None;
    }
    recipients
        .get(&item.author_id)
        .and_then(|r| handles_of(r).into_iter().next())
}

/// Signal's own account of each person who wrote in the render unit: the
/// name the backup shows and every handle it has for them. This is
/// where a number and an ACI are tied together, so a link made through
/// either finds the other.
fn contacts_of(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    items: &[ParsedChatItem],
    source_id: &str,
) -> Vec<NormalizedContact> {
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .filter(|i| !i.outgoing)
        .filter(|i| seen.insert(i.author_id.clone()))
        .filter_map(|i| recipients.get(&i.author_id))
        .filter_map(|r| {
            let handles = handles_of(r);
            let first = handles.first()?;
            let mut c = NormalizedContact::new(source_id, first.as_str(), ContactKind::Person);
            c.names = r.display_name.iter().cloned().collect();
            c.handles = handles.into_iter().map(ContactHandle::of).collect();
            Some(c)
        })
        .collect()
}

fn author_kind(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    item: &ParsedChatItem,
) -> AuthorKind {
    if item.outgoing {
        AuthorKind::Account
    } else if recipients.get(&item.author_id).is_some() {
        AuthorKind::Named
    } else {
        AuthorKind::Unknown
    }
}

fn author_display(
    recipients: Lookup<'_, HashMap<String, ParsedRecipient>>,
    item: &ParsedChatItem,
) -> String {
    if item.outgoing {
        return "Me".to_string();
    }
    recipients
        .get(&item.author_id)
        .map(|r| r.display())
        .unwrap_or_else(|| format!("recipient_{}", item.author_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::parse::DocRenderUnit;

    /// A render unit whose chat the parse did not read is not skipped with
    /// a log line: its document carries why it was not rendered. A
    /// render unit beside it whose chat is there renders.
    #[test]
    fn a_render_unit_with_no_chat_is_unrendered() {
        let render_unit = |chat_id: &str| DocRenderUnit {
            chat_id: chat_id.into(),
            items: Vec::new(),
        };
        let parsed = ParsedSignal {
            chats: [(
                "1".to_string(),
                ParsedChat {
                    id: "1".into(),
                    recipient_id: "7".into(),
                },
            )]
            .into(),
            docs: vec![render_unit("1"), render_unit("1701")],
            ..ParsedSignal::default()
        };
        let (chats, unrendered) = to_chats(&parsed, "signal");
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].chat_uuid, ids::chat("signal", "1").uuid);
        assert_eq!(unrendered.len(), 1);
        assert_eq!(
            unrendered[0].document_uuid,
            ids::chat("signal", "1701").uuid
        );
        assert!(unrendered[0].why.contains("1701"), "{}", unrendered[0].why);
    }

    fn recipient(id: &str, name: &str, number: Option<&str>, aci: &str) -> ParsedRecipient {
        ParsedRecipient {
            id: id.into(),
            identifier: number.map(str::to_string),
            display_name: Some(name.into()),
            aci: Some(aci.into()),
        }
    }

    /// A Signal mention is a `U+FFFC` in the body; it reads as the person's
    /// name and is searched by their number, else their ACI. An ACI the
    /// backup has no recipient for still names someone; a placeholder
    /// with none behind it stays as it was.
    #[test]
    fn a_mention_reads_as_its_name_and_is_found_by_its_handle() {
        let worf = "00000000-0000-4000-8000-00000000000a";
        let data = "00000000-0000-4000-8000-00000000000b";
        let stranger = "00000000-0000-4000-8000-00000000000c";
        let map: HashMap<String, ParsedRecipient> = [
            recipient("7", "Worf", Some("+12025550100"), worf),
            recipient("8", "Data", None, data),
        ]
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
        let inputs = Inputs::default();
        let by_aci: HashMap<&str, &str> = map
            .values()
            .filter_map(|r| Some((r.aci.as_deref()?, r.id.as_str())))
            .collect();
        let (text, mentioned) = with_mentions(
            inputs.lookup("recipients", &map),
            &by_aci,
            "\u{FFFC} and \u{FFFC}, then \u{FFFC} and \u{FFFC} again \u{FFFC}",
            &[
                Some(worf.into()),
                Some(data.into()),
                None,
                Some(stranger.into()),
                Some(worf.into()),
            ],
        );
        assert_eq!(
            text,
            format!("@Worf and @Data, then \u{FFFC} and @{stranger} again @Worf")
        );
        let handles: Vec<&str> = mentioned.iter().map(Handle::as_str).collect();
        assert_eq!(
            handles,
            [
                "tel:+12025550100",
                &format!("signal_aci:{data}"),
                &format!("signal_aci:{stranger}"),
            ]
        );
    }
}
