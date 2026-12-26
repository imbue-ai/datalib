//! What a row of Beeper's cache reads as: a message, a reaction, a room, an
//! account.

use anyhow::{Context, Result};
use datalib_etl_beeper::ingest::MediaFileRow;
use datalib_etl_chat_common::organize::Who;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    FileKey, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedReaction, UpstreamRef,
};
use datalib_etl_organize::Row;
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::title::first_line_name;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::network::{login_of, Network};
use crate::{ids, kinds};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 19;

/// Of the source's own nodes; a room's name its network too.
pub const SOURCE_LABEL: &str = "Beeper";

/// The type of an event that is a reaction to another.
pub const REACTION: &str = "REACTION";

pub fn profile(network: Network) -> RenderProfile {
    RenderProfile {
        provider: Provider::Beeper,
        source_label: format!("{SOURCE_LABEL}:{}", network.label()),
        chat_kind: kinds::chat(network),
        message_kind: kinds::message(network, "TEXT"),
        reaction_kind: kinds::reaction(network),
        chat_entity_kind: ids::KIND_ROOM,
        stamp_precision: ids::STAMP_PRECISION,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

pub fn str_at(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer).and_then(Value::as_str).map(String::from)
}

pub fn is_reaction(event: &Row) -> bool {
    event.get("type") == Some(REACTION)
}

pub fn sent_at(row: &Row) -> Result<i64> {
    row.number("timestamp")?.context("no timestamp")
}

pub fn order(event: &Row) -> Result<OrderKey> {
    let on_the_server = event.number("hsOrder")?.unwrap_or(0);
    Ok(OrderKey::default()
        .number(sent_at(event)?)
        .number(on_the_server))
}

/// The message a reply answers, where its room has it.
pub struct Answered {
    pub uuid: String,
    pub by: Who,
    pub text: String,
}

/// What was typed in `event`, `said` being its `message`.
pub fn typed_in(event: &Row, said: &Value) -> String {
    let own = event.get("text_content").map(String::from);
    own.or_else(|| str_at(said, "/text")).unwrap_or_default()
}

/// A message, `said` being its `message`.
pub fn item(
    source_id: &str,
    network: Network,
    event: &Row,
    said: &Value,
    from: Who,
    answered: Option<Answered>,
) -> Result<NormalizedChatItem> {
    let at = sent_at(event)?;
    let id = ids::event(source_id, event.key(), at);
    let mut item = NormalizedChatItem::new(id, Some(at));
    (item.author_handle, item.author_display, item.author_kind) = from.signed();
    let text = typed_in(event, said);
    let kind = event.get("type").context("no type")?;
    item.kind_label = Some(kinds::message(network, kind));
    item.reply_to = answered.as_ref().map(|a| a.uuid.clone());
    let (attachments, problems) = attachments(kind, said);
    item.problems = problems;
    if kind == "HIDDEN" {
        // Membership changes, encryption setup: history the app keeps and
        // does not show.
        item.kind = ItemKind::System;
        let kind = kind.to_lowercase();
        item.system_note = Some(match text.as_str() {
            "" => kind,
            text => format!("{kind}: {text}"),
        });
        return Ok(item);
    }
    if !attachments.is_empty() {
        item.kind = ItemKind::Attachment;
    }
    let quote = event.get("inReplyToID").map(|id| reply_line(id, answered));
    item.text = quote.into_iter().chain(typed(&text)).collect();
    item.attachments = attachments;
    Ok(item)
}

/// The line above a reply: who wrote the message `id` that it answers and
/// how that starts, or the id alone where the room doesn't have it.
fn reply_line(id: &str, answered: Option<Answered>) -> Block {
    let line = match answered {
        Some(Answered { by, text, .. }) => {
            let start = first_line_name(&text).unwrap_or_default();
            let start = blocks::text(format!(" {start}"));
            vec![blocks::text("↪ "), by.drawn(), start]
        }
        None => vec![
            blocks::text("↪ in reply to a message not in this mirror, "),
            Inline::Code(id.to_string()),
        ],
    };
    Block::Quote(vec![Block::Para(line)])
}

/// What a message of type `kind` lists as attached. One this cannot place
/// is a problem on the message.
fn attachments(kind: &str, said: &Value) -> (Vec<NormalizedAttachment>, Vec<Problem>) {
    let (mut out, mut problems) = (Vec::new(), Vec::new());
    let listed = said.pointer("/attachments").and_then(Value::as_array);
    for (i, attached) in listed.into_iter().flatten().enumerate() {
        let name = str_at(attached, "/fileName").unwrap_or_else(|| format!("attachment_{i}"));
        let Some(id) = str_at(attached, "/id") else {
            problems.push(Problem::field("attachments.id", Reason::NoIdentity, &name));
            continue;
        };
        let path = media_path(&id);
        if path.is_none() {
            problems.push(Problem::field("attachments.id", Reason::UncoveredType, &id));
        }
        // The message's type says what an attachment is, where nothing else
        // does.
        let by_kind = match kind {
            "IMAGE" => Some("image/*"),
            "VIDEO" => Some("video/*"),
            "AUDIO" | "VOICE" => Some("audio/*"),
            _ => None,
        };
        let mime_type = str_at(attached, "/mimeType").or_else(|| by_kind.map(String::from));
        out.push(NormalizedAttachment {
            href: None,
            file_name: Some(name),
            mime_type,
            byte_len: None,
            source_url: None,
            ref_id: path.clone(),
            key: path.map(FileKey::of::<MediaFileRow>),
        });
    }
    (out, problems)
}

/// Where Beeper caches the file an attachment's or an avatar's id names,
/// under `media/`. An on-device bridge's ids are `localmxc://<bridge>/…`,
/// and the app files those under `localhost<bridge>`.
pub fn media_path(id: &str) -> Option<String> {
    let (dir_prefix, rest) = if let Some(rest) = id.strip_prefix("mxc://") {
        ("", rest)
    } else {
        ("localhost", id.strip_prefix("localmxc://")?)
    };
    let (server, media_id) = rest.split_once('/')?;
    let media_id = media_id.split('?').next().unwrap_or(media_id);
    Some(format!("{dir_prefix}{server}/{media_id}"))
}

pub fn reaction(
    source_id: &str,
    id: &str,
    at: i64,
    emoji: Option<String>,
    who: Who,
) -> NormalizedReaction {
    let id = ids::event(source_id, id, at);
    let (reactor_handle, reactor_display, reactor_kind) = who.signed();
    NormalizedReaction {
        count: 1,
        reaction_uuid: id.uuid,
        reactor_handle,
        reactor_kind,
        reactor_display,
        emoji: emoji.unwrap_or_else(|| "?".into()),
        image: None,
        date_ms: Some(at),
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
    }
}

/// The room `id`, `thread` being Beeper's JSON of it: by its title, else by
/// the `others` in it.
pub fn room(
    source_id: &str,
    network: Network,
    id: &str,
    thread: &Value,
    others: Vec<NamedPerson>,
) -> NormalizedChat {
    // The network's own id for it: Google Chat's `dm:…`, Slack's
    // `<team>-<channel>`.
    let there = str_at(thread, "/extra/bridge/channel/id");
    let title = str_at(thread, "/title").map(|title| match network {
        // Slack's own source names a channel with no `#`.
        Network::Slack => title.strip_prefix('#').map_or(title.clone(), String::from),
        _ => title,
    });
    let called = others.iter().map(|p| p.shown.as_str());
    let called = called.collect::<Vec<_>>().join(", ");
    let display = title
        .clone()
        .or_else(|| Some(called).filter(|names| !names.is_empty()))
        .or_else(|| there.clone())
        .unwrap_or_else(|| id.to_string());
    let mut chat = NormalizedChat::new(ids::room(source_id, id), display);
    if title.is_none() {
        chat.named_after = others;
    }
    if network == Network::Slack {
        chat.source_url = there.as_deref().and_then(slack_channel_url);
    }
    chat
}

/// Slack's documented link that opens a channel in whichever client the
/// reader has, from the bridge's `<team>-<channel>` id.
fn slack_channel_url(team_channel: &str) -> Option<String> {
    let (team, channel) = team_channel.split_once('-')?;
    (!team.is_empty() && !channel.is_empty())
        .then(|| format!("https://slack.com/app_redirect?channel={channel}&team={team}"))
}

/// The account `id`, the place its rooms are in: named for its network, and
/// for its login too where it is not the only one there.
pub fn account(source_id: &str, network: Network, id: &str, alone: bool) -> DataNodeRow {
    let label = network.label();
    let name = match alone {
        true => label.to_string(),
        false => format!("{label} {}", login_of(id)),
    };
    let minted = ids::account(source_id, id);
    DataNodeRow::new(minted.uuid, source_id, kinds::ACCOUNT)
        .named(Some(name))
        .upstream(minted.entity_kind, minted.natural_key, id.to_string())
        .place()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attachment_id_names_its_cached_file() {
        assert_eq!(
            media_path("mxc://local.beeper.com/abc").as_deref(),
            Some("local.beeper.com/abc")
        );
        assert_eq!(
            media_path("localmxc://local-signal/AwAU").as_deref(),
            Some("localhostlocal-signal/AwAU")
        );
        assert_eq!(
            media_path("mxc://server/abc?encryptedFileInfoJSON=xyz").as_deref(),
            Some("server/abc")
        );
        assert_eq!(media_path("https://example.com/warp.png"), None);
    }

    #[test]
    fn a_slack_room_links_to_its_channel() {
        assert_eq!(
            slack_channel_url("T1701D-C0BRIDGE").as_deref(),
            Some("https://slack.com/app_redirect?channel=C0BRIDGE&team=T1701D")
        );
        assert_eq!(slack_channel_url("C0BRIDGE"), None);
    }

    #[test]
    fn a_reply_quotes_what_it_answers_escaped_or_names_what_is_not_held() {
        let line = |answered| blocks::draw(&[reply_line("$evt`1", answered)]);
        let held = Answered {
            uuid: "held".into(),
            by: Who::Named("Data".into()),
            text: "<script>x</script> & co\nMore.".into(),
        };
        assert_eq!(
            line(Some(held)),
            "> ↪ Data &lt;script&gt;x&lt;/script&gt; &amp; co\n\n"
        );
        assert_eq!(
            line(None),
            "> ↪ in reply to a message not in this mirror, `` $evt`1 ``\n\n"
        );
    }
}
