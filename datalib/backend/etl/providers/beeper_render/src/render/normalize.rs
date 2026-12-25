//! Beeper's parsed render units, in the shape `chat-common` renders.
//!
//! Beeper bridges many upstreams, so its chats are grouped by network:
//! one `RenderProfile` per network, because the `datalib_nodes` taxonomy is
//! per-network too ("Signal Chat", "Google Chat Message") and so is the
//! composite `source_label`.

use std::collections::{BTreeMap, HashMap};

use datalib_etl_beeper::ingest::MediaFileRow;
use datalib_etl_chat_common::types::{
    AuthorKind, FileKey, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem, NormalizedDoc, NormalizedReaction, OrphanReactions, UpstreamRef,
};
use datalib_etl_chat_common::RenderProfile;
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_etl_render::inputs::Inputs;
use datalib_schema::providers::Provider;

use super::ids;
use super::parse::{Blob, DocRenderUnit, Event, ParsedBeeper, Person, Room};
use super::RENDER_VERSION;

/// Everything one network's chats need to render: the profile that
/// names its node taxonomy, and the chats themselves.
pub struct NetworkChats {
    pub profile: RenderProfile,
    pub chats: Vec<NormalizedChat>,
}

/// A render unit whose document this run could not build, and why: a
/// `problems` row on that document rather than a skip nobody sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unrendered {
    pub document_uuid: String,
    pub why: String,
}

/// Every room's chat, grouped by network.
pub fn to_networks(parsed: &ParsedBeeper, source_id: &str) -> (Vec<NetworkChats>, Vec<Unrendered>) {
    let mut by_network: BTreeMap<String, Vec<NormalizedChat>> = BTreeMap::new();
    let mut unrendered = Vec::new();
    let accounts = super::accounts::names(parsed.rooms.values());

    for doc in &parsed.docs {
        // The parser fills the room map from the same store, so this
        // should not happen; the render unit fails with a `problems` row
        // on its document, and the rest of the run goes on.
        let Some(room) = parsed.rooms.get(&doc.room_uuid) else {
            unrendered.push(Unrendered {
                document_uuid: ids::room(source_id, &doc.room_uuid).uuid,
                why: format!(
                    "its events name room {}, which the parse did not read",
                    doc.room_uuid
                ),
            });
            continue;
        };
        let no_inputs = Inputs::default();
        let inputs = parsed.inputs.get(&doc.room_uuid).unwrap_or(&no_inputs);
        let people = parsed
            .people
            .get(&doc.room_uuid)
            .map(Vec::as_slice)
            .unwrap_or_default();
        by_network
            .entry(room.network.clone())
            .or_default()
            .push(to_chat(source_id, room, people, doc, inputs, &accounts));
    }

    let networks = by_network
        .into_iter()
        .map(|(network, chats)| NetworkChats {
            profile: profile_for(&network),
            chats,
        })
        .collect();
    (networks, unrendered)
}

/// The bundle key for a room's document — matches `NormalizedChat::id`.
pub fn bundle_key(doc: &DocRenderUnit) -> String {
    doc.room_uuid.clone()
}

pub fn profile_for(network: &str) -> RenderProfile {
    let label = network_label(network);
    RenderProfile {
        provider: Provider::Beeper,
        // Composite `source_label` carries both routing layers:
        //   "Beeper:Signal", "Beeper:Google Chat", "Beeper:WhatsApp", …
        // Downstream queries can do `LIKE 'Beeper:%'` to pull everything
        // that came through this provider, or `LIKE '%:Signal'` to grab
        // Signal regardless of which extractor delivered it.
        source_label: format!("Beeper:{label}"),
        chat_kind: crate::kinds::chat(network),
        message_kind: crate::kinds::message(network, "TEXT"),
        reaction_kind: crate::kinds::reaction(network),
        chat_entity_kind: ids::KIND_ROOM,
        // Beeper is the one source whose upstream stamps are meaningful
        // below the second, and its `created_at` has always said so.
        stamp_precision: ids::STAMP_PRECISION,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

fn to_chat(
    source_id: &str,
    room: &Room,
    people: &[Person],
    doc: &DocRenderUnit,
    inputs: &Inputs,
    accounts: &BTreeMap<String, String>,
) -> NormalizedChat {
    let uuid_of: HashMap<&str, String> = doc
        .messages
        .iter()
        .map(|m| {
            let uuid = ids::event(source_id, &m.native_event_id, m.timestamp_ms).uuid;
            (m.native_event_id.as_str(), uuid)
        })
        .collect();
    let items: Vec<NormalizedChatItem> = doc
        .messages
        .iter()
        .map(|m| to_item(source_id, room, doc, m, &uuid_of))
        .collect();

    // Reactions whose target event is not in the store at all: never
    // downloaded, or in another room.
    let known: std::collections::HashSet<&str> = doc
        .messages
        .iter()
        .map(|m| m.native_event_id.as_str())
        .collect();
    let orphan_reactions: Vec<OrphanReactions> = doc
        .reactions_by_target
        .iter()
        .filter(|(target, _)| !known.contains(target.as_str()))
        .map(|(target, rs)| OrphanReactions {
            target_uuid: ids::absent_event(source_id, target).uuid,
            target_native_id: target.clone(),
            reactions: rs.iter().map(|r| to_reaction(source_id, r)).collect(),
        })
        .collect();

    // Beeper names a Slack channel `#bridge`; Slack's own source names it
    // `bridge`.
    let title = room.title.as_deref().map(|t| match room.network.as_str() {
        "slack" => t.strip_prefix('#').unwrap_or(t),
        _ => t,
    });
    // A room with no name of its own is called by its other people.
    let named_after: Vec<NamedPerson> = match title {
        Some(_) => Vec::new(),
        None => people
            .iter()
            .filter(|p| !p.is_self)
            .map(|p| NamedPerson {
                shown: p.label(),
                handle: p.handle.clone(),
            })
            .collect(),
    };
    let display = title
        .map(str::to_string)
        .or_else(|| {
            let names: Vec<&str> = named_after.iter().map(|p| p.shown.as_str()).collect();
            (!names.is_empty()).then(|| names.join(", "))
        })
        .or_else(|| room.external_room_id.clone())
        .unwrap_or_else(|| room.native_room_id.clone());

    NormalizedChat {
        named_after,
        account_handles: Vec::new(),
        inputs: inputs.declared(),
        id: bundle_key(doc),
        containers: room
            .account_id
            .as_deref()
            .and_then(|a| Some(super::accounts::node(source_id, a, accounts.get(a)?)))
            .into_iter()
            .collect(),
        filed_under: Vec::new(),
        kind: None,
        chat_uuid: ids::room(source_id, &room.native_room_id).uuid,
        display,
        // `None`, so chat-common derives the same
        // "{source_label} · {display}" heading the other chat sources
        // get — here "Beeper:Signal · Bridge Crew".
        title: None,
        author: None,
        // The room's id is minted from its native (Matrix) id.
        external_id: Some(room.native_room_id.clone()),
        upstream_account: None,
        source_url: room.source_url.clone(),
        render_units: vec![NormalizedDoc {
            document_uuid: ids::room(source_id, &room.native_room_id).uuid,
            source_ref: None,
            items,
            orphan_reactions,
        }],
    }
}

/// `uuid_of` is the room's messages' uuids by their event id, so a
/// reply finds the message it answers.
fn to_item(
    source_id: &str,
    room: &Room,
    doc: &DocRenderUnit,
    m: &Event,
    uuid_of: &HashMap<&str, String>,
) -> NormalizedChatItem {
    let reactions: Vec<NormalizedReaction> = doc
        .reactions_by_target
        .get(&m.native_event_id)
        .map(|rs| rs.iter().map(|r| to_reaction(source_id, r)).collect())
        .unwrap_or_default();

    let attachments: Vec<NormalizedAttachment> =
        m.blobs.iter().map(|b| to_attachment(m, b)).collect();

    let reply_to = m
        .reply_to_native_event_id
        .as_deref()
        .and_then(|id| uuid_of.get(id).cloned());
    let body = message_body(
        m.reply_to_native_event_id.as_deref(),
        m.text_content.as_deref(),
    );

    if m.is_hidden() {
        // Membership changes, encryption setup, transcript-exclude
        // marks: real history the desktop app suppresses. Rendered as
        // the small italic line every provider's system events get, and
        // kept out of the chat row's search text.
        return NormalizedChatItem {
            place: None,
            reply_to,
            message_uuid: ids::event(source_id, &m.native_event_id, m.timestamp_ms).uuid,
            author_handle: m.sender_handle.clone(),
            author_kind: AuthorKind::Named,
            author_display: m.sender_label.clone().unwrap_or_default(),
            date_ms: Some(m.timestamp_ms),
            date_offset_secs: None,
            text: Vec::new(),
            kind: ItemKind::System,
            attachments: Vec::new(),
            reactions,
            labels: Vec::new(),
            system_note: Some(hidden_summary(m)),
            source_url: None,
            kind_label: Some(crate::kinds::message(&room.network, &m.event_type)),
            source_ref: Some(UpstreamRef::new(ids::KIND_EVENT, m.native_event_id.clone())),
            is_aside: false,
            message_id_header: None,
            branch: Vec::new(),
            unread: false,
            read_with: None,
            replies: None,
            recipients: Vec::new(),
            mentions: Vec::new(),
            problems: m.problems.clone(),
        };
    }

    NormalizedChatItem {
        place: None,
        reply_to,
        message_uuid: ids::event(source_id, &m.native_event_id, m.timestamp_ms).uuid,
        author_handle: m.sender_handle.clone(),
        author_kind: AuthorKind::Named,
        author_display: m.sender_label.clone().unwrap_or_default(),
        date_ms: Some(m.timestamp_ms),
        date_offset_secs: None,
        text: body,
        kind: if attachments.is_empty() {
            ItemKind::Text
        } else {
            ItemKind::Attachment
        },
        attachments,
        reactions,
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: Some(crate::kinds::message(&room.network, &m.event_type)),
        source_ref: Some(UpstreamRef::new(ids::KIND_EVENT, m.native_event_id.clone())),
        is_aside: false,
        message_id_header: None,
        branch: Vec::new(),
        unread: false,
        read_with: None,
        replies: None,
        recipients: Vec::new(),
        mentions: Vec::new(),
        problems: m.problems.clone(),
    }
}

fn to_attachment(m: &Event, b: &Blob) -> NormalizedAttachment {
    NormalizedAttachment {
        // chat-common fills this in once it has materialized the bytes.
        href: None,
        file_name: Some(b.slot.clone()),
        // The event type is what beeper knows an attachment *is*; fall
        // back to it so an untyped image still renders inline.
        mime_type: b
            .content_type
            .clone()
            .or_else(|| match m.event_type.as_str() {
                "IMAGE" => Some("image/*".to_string()),
                "VIDEO" => Some("video/*".to_string()),
                "AUDIO" | "VOICE" => Some("audio/*".to_string()),
                _ => None,
            }),
        byte_len: b.byte_len,
        source_url: None,
        ref_id: b.blake3.clone(),
        key: b.path.as_deref().map(FileKey::of::<MediaFileRow>),
    }
}

fn to_reaction(source_id: &str, r: &Event) -> NormalizedReaction {
    NormalizedReaction {
        count: 1,
        // Beeper's own event_uuid already collapses sender+target+emoji
        // on the source side, so it is the reaction's identity.
        reaction_uuid: ids::event(source_id, &r.native_event_id, r.timestamp_ms).uuid,
        reactor_handle: r.sender_handle.clone(),
        reactor_kind: match r.sender_label {
            Some(_) => AuthorKind::Named,
            None => AuthorKind::Unknown,
        },
        reactor_display: r.sender_label.clone().unwrap_or_else(|| "?".into()),
        emoji: r.reaction_emoji.clone().unwrap_or_else(|| "?".into()),
        image: None,
        date_ms: Some(r.timestamp_ms),
        source_ref: Some(UpstreamRef::new(ids::KIND_EVENT, r.native_event_id.clone())),
    }
}

/// What was typed, under a line naming the message it replies to, by the
/// id upstream gave it; the reply edge is what links the two.
fn message_body(reply_to: Option<&str>, text: Option<&str>) -> Vec<Block> {
    let reply_line = reply_to.map(|id| {
        let of = Inline::Code(id.to_string());
        Block::Quote(vec![Block::Para(vec![blocks::text("↪ in reply to "), of])])
    });
    let text = typed(text.unwrap_or_default());
    reply_line.into_iter().chain(text).collect()
}

fn hidden_summary(m: &Event) -> String {
    let kind = m.event_type.to_lowercase();
    match m.text_content.as_deref().filter(|s| !s.is_empty()) {
        Some(t) => format!("{kind}: {t}"),
        None => kind,
    }
}

pub fn network_label(network: &str) -> &str {
    match network {
        "signal" => "Signal",
        "googlechat" => "Google Chat",
        "slack" => "Slack",
        "whatsapp" => "WhatsApp",
        "imessage" => "iMessage",
        "telegram" => "Telegram",
        "discord" => "Discord",
        "linkedin" => "LinkedIn",
        "twitter" => "Twitter",
        "instagram" => "Instagram",
        "facebook" => "Facebook",
        "sms" => "SMS",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A render unit whose room the parse did not read was skipped with a
    /// log line; its document now carries why it was not rendered. A
    /// render unit beside it whose room is there renders.
    #[test]
    fn a_render_unit_with_no_room_is_unrendered() {
        let render_unit = |room_uuid: &str| DocRenderUnit {
            room_uuid: room_uuid.into(),
            messages: Vec::new(),
            reactions_by_target: BTreeMap::new(),
        };
        let bridge = Room {
            room_uuid: "!bridge:beeper.local".into(),
            network: "signal".into(),
            native_room_id: "!bridge:beeper.local".into(),
            external_room_id: None,
            external_workspace_id: None,
            account_id: None,
            title: Some("Bridge".into()),
            is_dm: false,
            source_url: None,
        };
        let parsed = ParsedBeeper {
            rooms: [(bridge.room_uuid.clone(), bridge)].into(),
            docs: vec![
                render_unit("!bridge:beeper.local"),
                render_unit("!enterprise:beeper.local"),
            ],
            ..ParsedBeeper::default()
        };
        let (networks, unrendered) = to_networks(&parsed, "beeper");
        assert_eq!(networks.len(), 1);
        assert_eq!(networks[0].chats.len(), 1);
        assert_eq!(unrendered.len(), 1);
        assert_eq!(
            unrendered[0].document_uuid,
            ids::room("beeper", "!enterprise:beeper.local").uuid
        );
    }

    #[test]
    fn a_message_in_markup_renders_escaped_under_its_reply_line() {
        let drawn = |said: Vec<Block>| datalib_etl_render::blocks::draw(&said);
        assert_eq!(
            drawn(message_body(
                Some("$evt`1"),
                Some("<script>x</script> & co")
            )),
            "> ↪ in reply to `` $evt`1 ``\n\n&lt;script&gt;x&lt;/script&gt; &amp; co\n\n"
        );
        assert_eq!(
            drawn(message_body(None, Some("# Engage"))),
            "\\# Engage\n\n"
        );
        assert_eq!(message_body(None, Some("")), Vec::new());
    }
}
