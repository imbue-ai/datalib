//! A Slack message, the thread it is in and the places above that, as the
//! shared chat model: one document per thread, a message no one answered
//! being a thread of one.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact, Photo};
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    own_stamp_ms, unnamed_reactors, AuthorKind, ItemKind, NamedPerson, NormalizedAttachment,
    NormalizedChat, NormalizedChatItem, NormalizedReaction, UpstreamRef,
};
use datalib_etl_chat_common::FileKey;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_render::blocks;
use datalib_etl_render::title::first_line_name;
use datalib_etl_slack::ingest::schema_raw::SlackAttachmentRow;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_schema::sections::ReadWith;
use serde_json::Value;

use crate::ids::{self, ts_to_ms};
use crate::mrkdwn::mentioned_users;
use crate::raw::{said, Channel, Message, Names, User, Workspace};
use crate::{cards, emoji};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 35;

pub const SOURCE_LABEL: &str = "Slack";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Slack,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::SLACK_THREAD,
        message_kind: crate::kinds::SLACK_MESSAGE,
        reaction_kind: crate::kinds::SLACK_REACTION,
        chat_entity_kind: ids::KIND_THREAD,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// A Slack message permalink, in the shape `chat.getPermalink` returns:
/// `<team_url>/archives/<channel>/p<ts without its dot>`, with
/// `thread_ts` and `cid` for a reply in a thread. Only the workspace's own
/// host opens in that workspace; without `team_url` the link is on bare
/// `slack.com` with `?team=`, which opens in whichever workspace the
/// browser is signed into.
pub fn slack_link(
    team_url: Option<&str>,
    team_id: &str,
    channel_id: &str,
    ts: &str,
    thread_ts: Option<&str>,
) -> String {
    let ts_no_dot: String = ts.chars().filter(|c| *c != '.').collect();
    let mut params = Vec::new();
    let origin = match workspace_origin(team_url) {
        Some(origin) => origin,
        None => {
            params.push(format!("team={team_id}"));
            "https://slack.com"
        }
    };
    if let Some(tts) = thread_ts.filter(|tts| *tts != ts) {
        params.push(format!("thread_ts={tts}"));
        params.push(format!("cid={channel_id}"));
    }
    let mut url = format!("{origin}/archives/{channel_id}/p{ts_no_dot}");
    if !params.is_empty() {
        url.push('?');
        url.push_str(&params.join("&"));
    }
    url
}

/// `auth.test`'s `url` (`https://<workspace>.slack.com/`) without its
/// trailing slash, or `None` for anything that is not an https origin.
fn workspace_origin(team_url: Option<&str>) -> Option<&str> {
    let origin = team_url?.trim().trim_end_matches('/');
    let host = origin.strip_prefix("https://")?;
    (!host.is_empty() && !host.contains(['/', '?', '#'])).then_some(origin)
}

pub fn workspace_node(source_id: &str, team_id: &str, name: Option<String>) -> DataNodeRow {
    let id = ids::workspace(source_id, team_id);
    DataNodeRow::new(id.uuid, source_id, crate::kinds::SLACK_WORKSPACE)
        .named(name)
        .upstream(id.entity_kind, id.natural_key, team_id.to_string())
        .place()
}

/// Slack has no record of its own for it, so it names none upstream.
pub fn dms_node(source_id: &str, team_id: &str) -> DataNodeRow {
    let id = ids::dms(source_id, team_id);
    DataNodeRow::new(id.uuid, source_id, crate::kinds::SLACK_DMS)
        .named(Some("DMs".to_string()))
        .place()
}

pub fn channel_node(
    source_id: &str,
    team_id: &str,
    channel_id: &str,
    name: String,
    is_dm: bool,
) -> DataNodeRow {
    let id = ids::channel(source_id, team_id, channel_id);
    let kind = if is_dm {
        crate::kinds::SLACK_DM
    } else {
        crate::kinds::SLACK_CHANNEL
    };
    DataNodeRow::new(id.uuid, source_id, kind)
        .named(Some(name))
        .upstream(id.entity_kind, id.natural_key, team_id.to_string())
        .place()
}

/// Where a channel is: in its workspace, and a DM or group DM in the
/// workspace's `DMs`, so that a workspace's many DMs do not bury its
/// channels in the Library tree.
pub fn above(source_id: &str, team_id: &str, is_dm: bool) -> Lineage {
    let workspace = workspace_node(source_id, team_id, None);
    let above = Lineage::top().below(&workspace);
    match is_dm {
        true => above.below(&dms_node(source_id, team_id).under(&above)),
        false => above,
    }
}

/// The thread `root` opens, all but what is said in it. It is named for the
/// first line its root shows. `root` is none where the store does not hold
/// it, and `first` is then the first message of it that is held.
pub fn thread(
    source_id: &str,
    first: &Message,
    names: Names<'_>,
    channel: &Channel,
    login: &Workspace,
) -> NormalizedChat {
    let (team, ts) = (&first.team_id, first.root_ts());
    let said = cards::says(&first.raw, first.text(), names).0;
    let name = first_line_name(&blocks::words(&said).text);
    let name = name.unwrap_or_else(|| "(empty thread)".to_string());
    let mut chat = NormalizedChat::new(ids::thread(source_id, team, &channel.id, ts), name);
    let node = channel_node(source_id, team, &channel.id, String::new(), channel.is_dm);
    chat.containers = vec![node.under(&above(source_id, team, channel.is_dm))];
    let me = login.self_user_id.as_deref();
    let with = channel.with(me).into_iter().map(|id| NamedPerson {
        shown: names.user(&id).unwrap_or_else(|| id.clone()),
        handle: names.handle(&id),
    });
    chat.named_after = with.collect();
    let url = login.url.as_deref();
    chat.source_url = Some(slack_link(url, team, &channel.id, ts, None));
    chat.upstream_account = Some(team.clone());
    chat
}

/// What `m` says, `login` being the workspace of the account it was read
/// with.
pub fn item(
    source_id: &str,
    m: &Message,
    names: Names<'_>,
    login: &Workspace,
) -> NormalizedChatItem {
    let id = ids::message(source_id, &m.team_id, &m.channel_id, &m.ts);
    // A `ts` is the message's identity as well as its time; one that will
    // not parse is a record with a name and no place in time. It names no
    // clock, and a profile's `tz` is where its author is now, not where
    // they were when they wrote this.
    let mut problems = Vec::new();
    let mut item =
        NormalizedChatItem::new(id, own_stamp_ms(Some(&m.ts), "ts", ts_to_ms, &mut problems));
    (item.author_display, item.author_kind, item.author_handle) = author(m, names);
    let (says, not_shown) = cards::says(&m.raw, m.text(), names);
    item.text = says;
    // What is missing is missing from this page, and is no fault of the
    // sync.
    if !not_shown.is_empty() {
        let parts = not_shown.join(", ");
        let note = blocks::note(format!("Not shown here: {parts}."));
        item.text.push(note);
    }
    item.mentions = mentioned_users(m.text(), names);
    item.attachments = attachments(&m.raw);
    if !item.attachments.is_empty() {
        item.kind = ItemKind::Attachment;
    }
    item.reactions = reactions(source_id, m, names);
    let (url, ts) = (login.url.as_deref(), Some(m.root_ts()));
    let link = slack_link(url, &m.team_id, &m.channel_id, &m.ts, ts);
    item.source_url = Some(link);
    // The account has read its own.
    let own = m.user_id.is_some() && m.user_id == login.self_user_id;
    item.read_with = (!own).then_some(match m.is_top_level {
        true => ReadWith::Place,
        false => ReadWith::Document,
    });
    if m.is_top_level {
        item.replies = reply_count(&m.raw, &mut problems);
    }
    item.problems = problems;
    item
}

/// Who wrote `m`: a user by their card; else a bot by the name it posted
/// under (`username`, which an integration sets per message, or its app's
/// `bot_profile`), else by the name `bots.info` gave it; else whichever id
/// the message carries. Nobody, where it carries none.
fn author(m: &Message, names: Names<'_>) -> (String, AuthorKind, Option<Handle>) {
    let user = m.user_id.as_deref();
    if let Some(card) = user.and_then(|u| names.card_of(u)) {
        return (String::new(), AuthorKind::ByHandle, Some(card));
    }
    let bot = said(&m.raw, "bot_id");
    let profile = m.raw.get("bot_profile");
    let posted_as = said(&m.raw, "username").or_else(|| said(profile?, "name"));
    let shown = posted_as
        .map(str::to_string)
        .or_else(|| names.bot(bot?))
        .or_else(|| user.or(bot).map(str::to_string));
    let handle = user.and_then(|u| names.handle(u));
    match shown {
        Some(shown) => (shown, AuthorKind::Named, handle),
        None => ("Unknown".to_string(), AuthorKind::Unknown, None),
    }
}

/// How many replies Slack counts under a thread's root.
fn reply_count(raw: &Value, problems: &mut Vec<Problem>) -> Option<u64> {
    let raw = raw.get("reply_count")?;
    let count = raw.as_u64();
    if count.is_none() {
        let unread = Reason::CoercionFailed;
        problems.push(Problem::field("reply_count", unread, &raw.to_string()));
    }
    count
}

/// Map a Slack message's `files[]` into [`NormalizedAttachment`]s. The
/// real `mimetype` flows through so chat-common picks `<img>` / `<audio>`
/// / `<video>` / generic per attachment. Local bytes resolve via
/// `ref_id` (the Slack `file_id`) against what is held; externals
/// / tombstones carry no `ref_id` and fall back to the upstream URL.
fn attachments(raw: &Value) -> Vec<NormalizedAttachment> {
    raw.get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|f| {
                    let filetype = f.get("filetype").and_then(|v| v.as_str()).unwrap_or("");
                    let mime_type = f
                        .get("mimetype")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .or_else(|| image_mime_for(filetype));
                    let file_name = f
                        .get("title")
                        .and_then(|v| v.as_str())
                        .or_else(|| f.get("name").and_then(|v| v.as_str()))
                        .map(str::to_string);
                    let external = f
                        .get("is_external")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        || f.get("mode").and_then(|v| v.as_str()) == Some("tombstone");
                    let source_url = f
                        .get("url_private")
                        .or_else(|| f.get("permalink"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let ref_id = if external {
                        None
                    } else {
                        f.get("id").and_then(|v| v.as_str()).map(str::to_string)
                    };
                    NormalizedAttachment {
                        href: None,
                        file_name,
                        mime_type,
                        byte_len: f.get("size").and_then(|v| v.as_i64()),
                        source_url,
                        key: ref_id.as_deref().map(FileKey::of::<SlackAttachmentRow>),
                        ref_id,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn image_mime_for(filetype: &str) -> Option<String> {
    let m = match filetype {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    };
    Some(m.to_string())
}

/// One reaction for each person Slack names of each emoji, and one, keyed
/// with an empty user, for those it only counts.
fn reactions(source_id: &str, m: &Message, names: Names<'_>) -> Vec<NormalizedReaction> {
    let mut out = Vec::new();
    let listed = m.raw.get("reactions").and_then(Value::as_array);
    for r in listed.into_iter().flatten() {
        let Some(name) = r.get("name").and_then(Value::as_str) else {
            continue;
        };
        let (emoji, image) = emoji::reaction(name, Some(names));
        let mut push = |user: &str, display: String, kind, handle, count: u64| {
            let id = ids::reaction(source_id, &m.team_id, &m.channel_id, &m.ts, name, user);
            out.push(NormalizedReaction {
                count: u32::try_from(count).unwrap_or(u32::MAX),
                reaction_uuid: id.uuid,
                reactor_handle: handle,
                reactor_kind: kind,
                reactor_display: display,
                emoji: emoji.clone(),
                image: image.clone(),
                date_ms: ts_to_ms(&m.ts),
                source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
            });
        };
        let users = r.get("users").and_then(Value::as_array);
        let users = users.into_iter().flatten().filter_map(Value::as_str);
        let mut named = 0;
        for user in users {
            named += 1;
            let (shown, kind, handle) = match names.card_of(user) {
                Some(card) => (String::new(), AuthorKind::ByHandle, Some(card)),
                None => (user.to_string(), AuthorKind::Named, names.handle(user)),
            };
            push(user, shown, kind, handle, 1);
        }
        let count = r.get("count").and_then(Value::as_u64).unwrap_or(1);
        let others = count.saturating_sub(named);
        if others > 0 {
            let shown = unnamed_reactors(others, named > 0);
            push("", shown, AuthorKind::NoAuthor, None, others);
        }
    }
    out
}

/// The person as Slack's profile describes them: every name it shows,
/// their Slack user and, where the scope served it, their email, the one
/// place Slack ties a person to anything else. It sits in the login
/// workspace's `People`, someone from another organization (a Slack Connect
/// partner) too: their own team's workspace is not one the render writes.
pub fn card(source_id: &str, user: &User, team_id: &str, me: Option<&str>) -> Option<ContactDoc> {
    let handle = Handle::slack(&user.team_id, &user.id)?;
    let mut contact = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
    let label = Some(user.label());
    let own = [&label, &user.real_name, &user.display_name, &user.name];
    for name in own.into_iter().flatten() {
        if !name.trim().is_empty() && !contact.names.contains(name) {
            contact.names.push(name.clone());
        }
    }
    contact.handles.push(ContactHandle::of(handle));
    let email = user.email.clone().map(|e| ContactHandle::email(None, e));
    contact.handles.extend(email);
    contact.title = user.title.clone();
    contact.photo = user.avatar_url.clone().map(Photo::Url);
    contact.account = Some(user.id.as_str()) == me;
    Some(ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::user(source_id, &user.team_id, &contact.key).uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(people(source_id, team_id)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: Some(user.team_id.clone()),
        inputs: Vec::new(),
        problems: Vec::new(),
    })
}

/// The place everyone's card is in.
pub fn people(source_id: &str, team_id: &str) -> DataNodeRow {
    let people = people_node(source_id, ids::people(source_id, team_id).uuid);
    people.under(&above(source_id, team_id, false))
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Slack,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

#[cfg(test)]
mod slack_link_tests {
    use super::slack_link;

    const WS: Option<&str> = Some("https://enterprise-d.slack.com/");

    /// The regression: a link on bare slack.com opened in whichever
    /// workspace the browser was signed into, not the one that holds
    /// the message.
    #[test]
    fn a_known_workspace_links_on_its_own_host() {
        assert_eq!(
            slack_link(WS, "T1", "C1", "12604000100.000100", None),
            "https://enterprise-d.slack.com/archives/C1/p12604000100000100"
        );
    }

    #[test]
    fn a_reply_names_its_thread_as_slack_does() {
        assert_eq!(
            slack_link(WS, "T1", "C1", "2.000200", Some("1.000100")),
            "https://enterprise-d.slack.com/archives/C1/p2000200?thread_ts=1.000100&cid=C1"
        );
        assert_eq!(
            slack_link(WS, "T1", "C1", "1.000100", Some("1.000100")),
            "https://enterprise-d.slack.com/archives/C1/p1000100"
        );
    }

    #[test]
    fn an_unknown_workspace_keeps_the_team_parameter() {
        for unknown in [
            None,
            Some(""),
            Some("enterprise-d.slack.com"),
            Some("https://enterprise-d.slack.com/archives/"),
        ] {
            assert_eq!(
                slack_link(unknown, "T1", "C1", "2.000200", Some("1.000100")),
                "https://slack.com/archives/C1/p2000200?team=T1&thread_ts=1.000100&cid=C1"
            );
        }
    }
}
