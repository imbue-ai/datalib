//! Google Chat: a space or a direct message is a conversation. A message
//! draws what its `messages.json` entry carries (text, the message it
//! quotes, its thread, link and Drive previews, a call, its attachments,
//! reactions and labels), with its earlier versions folded in above it.
//! Every key this does not read is a problem, by shape: a message's on the
//! message, `group_info.json`'s on the conversation, `user_info.json`'s on
//! its row.

use std::collections::BTreeSet;

use datalib_etl_chat_common::findings::{shape_of, unread_keys};
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, FileKey, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem, NormalizedReaction, UpstreamRef,
};
use datalib_etl_google_takeout::ingest::schema_raw::ChatAttachmentRow;
use datalib_etl_render::blocks::{em, strong, text as plain, typed, Block, Inline};
use datalib_etl_render::order_key::OrderKey;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::render::{attachment, list, marked_link, with_files};
use crate::{ids, kinds};

const MESSAGE_KEYS: &[&str] = &[
    "message_id",
    "topic_id",
    "creator",
    "created_date",
    "updated_date",
    "text",
    "annotations",
    "attached_files",
    "previous_message_versions",
    "quoted_message_metadata",
    "reactions",
    "message_labels",
    // A second id Google gives a message a bot sent; `message_id`
    // already keys the message, and the id says nothing to a reader.
    "secondary_message_key",
];
const PERSON_KEYS: &[&str] = &["name", "email", "user_type"];
const CREATOR_KEYS: &[&str] = &["name", "email", "user_type", "acting_user"];
const ACTING_USER_KEYS: &[&str] = &["name", "user_id", "user_type"];
const VERSION_KEYS: &[&str] = &[
    "text",
    "created_date",
    "updated_date",
    "annotations",
    "attached_files",
];
const QUOTE_KEYS: &[&str] = &["creator", "text", "annotations", "attached_files"];
const FILE_KEYS: &[&str] = &["export_name", "original_name"];
const REACTION_KEYS: &[&str] = &["emoji", "reactor_emails"];
const LABEL_KEYS: &[&str] = &["label_type", "creator", "sort_value"];
/// `start_index` and `length` place an annotation in the text, which the
/// text alone already shows.
const ANNOTATION_KEYS: &[&str] = &[
    "start_index",
    "length",
    "url_metadata",
    "drive_metadata",
    "youtube_metadata",
    "format_metadata",
    "gsuite_integration_metadata",
    "video_call_metadata",
];
/// A preview's picture and blurb are the linked page's, not anything
/// typed here; its title names the link.
const URL_KEYS: &[&str] = &["url", "title", "snippet", "image_url"];
const DRIVE_KEYS: &[&str] = &["id", "title", "thumbnail_url"];
const YOUTUBE_KEYS: &[&str] = &["id", "start_time"];
/// Bold, a colour: how the text looked, which a page of plain text drops.
const FORMAT_KEYS: &[&str] = &["format_type", "font_color"];
const GROUP_KEYS: &[&str] = &["members", "name"];
const USER_KEYS: &[&str] = &[
    "user",
    "membership_info",
    "starred_group_id",
    "starred_message_ids",
];
const MEMBERSHIP_KEYS: &[&str] = &["group_id", "group_name", "membership_state"];

/// The messages the account of `user_info.json` starred.
pub fn starred(user: &Value) -> impl Iterator<Item = &str> {
    list(user, "starred_message_ids").filter_map(Value::as_str)
}

pub fn address(user: &Value) -> Option<Handle> {
    let email = user.pointer("/user/email").and_then(Value::as_str)?;
    Handle::email(email)
}

/// What `user_info.json` holds that nothing shows.
pub fn user_findings(user: &Value) -> Vec<Problem> {
    let mut out = unread_keys(user, USER_KEYS, "/user_info");
    if let Some(user) = user.get("user") {
        out.extend(unread_keys(user, PERSON_KEYS, "/user_info/user"));
    }
    let mut left = BTreeSet::new();
    for (i, g) in list(user, "membership_info").enumerate() {
        let path = format!("/user_info/membership_info/{i}");
        out.extend(unread_keys(g, MEMBERSHIP_KEYS, &path));
        let state = g.get("membership_state").and_then(Value::as_str);
        if state.is_some_and(|s| s != "MEMBER_JOINED") {
            left.extend(g.get("group_id").and_then(Value::as_str));
        }
    }
    let starred: BTreeSet<&str> = list(user, "starred_group_id")
        .filter_map(Value::as_str)
        .collect();
    let not_shown = |field: &str, n: usize, what: &str| {
        (n > 0).then(|| {
            Problem::lossy_explained(
                "not_shown",
                Some(field.to_string()),
                &format!("{n} conversation(s) {what}, which no page says"),
            )
        })
    };
    let joined = "the account is not joined to";
    out.extend(not_shown("membership_state", left.len(), joined));
    let stars = "the account starred";
    out.extend(not_shown("starred_group_id", starred.len(), stars));
    out
}

/// `MEMBER_JOINED`, `CALL_ENDED`: Google's own word for a state, safe to
/// show where a value typed by a person would not be.
fn is_enum_word(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
}

/// `CALL_ENDED` → `Call ended`.
fn enum_words(s: &str) -> String {
    let lower = s.replace('_', " ").to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What a message needs that its own row does not say.
#[derive(Default)]
pub struct Around<'a> {
    pub starred: bool,
    /// The message that started the thread it is in, where that is another
    /// and held: its id and what it says.
    pub starter: Option<(&'a str, &'a Value)>,
    /// The conversation's `group_info.json`, which names who reacted.
    pub group: Option<&'a Value>,
}

/// The message that started the thread `id` is in, whose own id is its
/// thread's; none for that message.
pub fn starter(id: &str, m: &Value) -> Option<String> {
    let topic = m.get("topic_id").and_then(Value::as_str)?;
    let starter = format!("{}/{topic}/{topic}", space_of(id));
    (starter != id).then_some(starter)
}

/// Whether the conversation `group` is a named space, which is a place;
/// a direct message has no name.
pub fn is_space(group: &Value) -> bool {
    crate::render::str_at(group, "/name").is_some()
}

struct Ctx<'a> {
    source_id: &'a str,
    message_id: &'a str,
    around: &'a Around<'a>,
}

impl Ctx<'_> {
    /// A member's name for an email the group lists, else the email.
    fn name_of(&self, email: &str) -> String {
        let is_theirs = |m: &&Value| {
            let own = m.get("email").and_then(Value::as_str);
            own.is_some_and(|own| own.to_lowercase() == email.to_lowercase())
        };
        let members = self
            .around
            .group
            .into_iter()
            .flat_map(|g| list(g, "members"));
        let named = members.filter(is_theirs).filter_map(|m| m["name"].as_str());
        named.last().unwrap_or(email).to_string()
    }
}

/// The conversation `space`, whose `group_info.json` is `group`, and what
/// of that nothing shows.
pub fn space(
    id: Identity,
    group: Option<&Value>,
    account: Vec<Handle>,
) -> (NormalizedChat, Vec<Problem>) {
    let none = Value::Null;
    let group = group.unwrap_or(&none);
    let mut findings = unread_keys(group, GROUP_KEYS, "/group_info");
    let mut members: Vec<NamedPerson> = Vec::new();
    for (i, m) in list(group, "members").enumerate() {
        let path = format!("/group_info/members/{i}");
        findings.extend(unread_keys(m, PERSON_KEYS, &path));
        let Some(name) = m.get("name").and_then(Value::as_str) else {
            continue;
        };
        let email = m.get("email").and_then(Value::as_str);
        let member = NamedPerson {
            shown: name.to_string(),
            handle: email.and_then(Handle::email),
        };
        if !members.contains(&member) {
            members.push(member);
        }
    }
    let name = crate::render::str_at(group, "/name");
    // A named space is titled; a direct message is named after its people.
    let called = match name {
        Some(name) => name.to_string(),
        None if members.is_empty() => id.natural_key.clone(),
        None => {
            let names: Vec<&str> = members.iter().map(|m| m.shown.as_str()).collect();
            names.join(", ")
        }
    };
    let chat = NormalizedChat {
        kind: name.map(|_| kinds::GOOGLE_CHAT_SPACE),
        title: name.map(str::to_string),
        named_after: match name {
            Some(_) => Vec::new(),
            None => members,
        },
        account_handles: account,
        ..NormalizedChat::new(id, called)
    };
    (chat, findings)
}

fn created_ms(m: &Value) -> Option<i64> {
    m.get("created_date")
        .and_then(Value::as_str)
        .and_then(parse_date_ms)
}

/// The message's earlier versions, oldest first, then the message, each
/// with where it comes in its conversation: by when the message was sent,
/// those with no date first.
pub fn message(
    source_id: &str,
    message_id: &str,
    m: &Value,
    around: &Around<'_>,
) -> Vec<(OrderKey, NormalizedChatItem)> {
    let ctx = &Ctx {
        source_id,
        message_id,
        around,
    };
    let mut problems = unread_keys(m, MESSAGE_KEYS, "/message");
    let creator = m.get("creator");
    if let Some(c) = creator {
        problems.extend(unread_keys(c, CREATOR_KEYS, "/message/creator"));
        if let Some(a) = c.get("acting_user") {
            problems.extend(unread_keys(
                a,
                ACTING_USER_KEYS,
                "/message/creator/acting_user",
            ));
        }
    }
    let name = creator.and_then(|c| c.get("name")).and_then(Value::as_str);
    let handle = creator
        .and_then(|c| c.get("email"))
        .and_then(Value::as_str)
        .and_then(Handle::email);
    let date_ms = own_stamp_ms(
        m.get("created_date").and_then(Value::as_str),
        "created_date",
        parse_date_ms,
        &mut problems,
    );

    let mut parts: Vec<Block> = Vec::new();
    if let Some((_, first)) = around.starter {
        let who = first
            .get("creator")
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("someone");
        let thread = em(format!("In the thread {who} started"));
        parts.push(Block::Para(vec![plain("↪ "), thread]));
    }
    if let Some(q) = m.get("quoted_message_metadata") {
        parts.push(quote(q, &mut problems));
    }
    let text = m.get("text").and_then(Value::as_str).unwrap_or("");
    parts.extend(typed(text));
    let shown = Shown::read(
        m.get("annotations"),
        text,
        "/message/annotations",
        &mut problems,
    );
    parts.extend(shown.lines);

    let files = files(
        ctx,
        m.get("attached_files"),
        "/message/attached_files",
        &mut problems,
    );

    let edited = m
        .get("updated_date")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty());
    if let Some(u) = edited {
        let ms = own_stamp_ms(Some(u), "updated_date", parse_date_ms, &mut problems);
        let at = ms.and_then(|ms| {
            datalib_time::IsoOffsetTimestamp::from_unix_millis_at(ms, parse_date_offset_secs(u))
        });
        let edited = match at {
            Some(t) => Inline::Em(vec![plain("Edited "), Inline::Time(t.to_rfc9557_secs())]),
            None => em("Edited"),
        };
        parts.push(Block::Para(vec![edited]));
    }
    if let Some(acting) = creator
        .and_then(|c| c.get("acting_user"))
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
    {
        parts.push(Block::Para(vec![em(format!("Sent via {acting}"))]));
    }

    let mut labels = Vec::new();
    let listed = m.get("message_labels").and_then(Value::as_array);
    for (i, l) in listed.into_iter().flatten().enumerate() {
        let path = format!("/message/message_labels/{i}");
        problems.extend(unread_keys(l, LABEL_KEYS, &path));
        match l.get("label_type").and_then(Value::as_str) {
            Some(t) if is_enum_word(t) => labels.push(enum_words(t)),
            _ => problems
                .push(Problem::field("label_type", Reason::UncoveredType, &shape_of(l)).at(path)),
        }
    }
    if around.starred {
        labels.push("Starred".to_string());
    }

    let id = ids::message(source_id, message_id, date_ms);
    let mut item = with_files(
        NormalizedChatItem {
            reply_to: around
                .starter
                .map(|(id, first)| ids::message(source_id, id, created_ms(first)).uuid),
            author_handle: handle,
            author_kind: match name {
                Some(_) => AuthorKind::Named,
                None => AuthorKind::Unknown,
            },
            author_display: name.unwrap_or("Unknown").to_string(),
            date_offset_secs: m
                .get("created_date")
                .and_then(Value::as_str)
                .and_then(parse_date_offset_secs),
            text: parts,
            labels,
            ..NormalizedChatItem::new(id, date_ms)
        },
        files,
    );
    if let Some(call) = shown.call {
        // A call with nothing else to show is a system note; one with a
        // text, a link or a file says so under them.
        if item.text.is_empty() && item.attachments.is_empty() {
            item.kind = ItemKind::System;
            item.system_note = Some(call);
        } else {
            item.text.push(Block::Para(vec![em(call)]));
        }
    }
    if item.text.is_empty() && item.attachments.is_empty() && item.system_note.is_none() {
        item.kind = ItemKind::System;
        item.system_note = Some("No content in the export".to_string());
    }

    let reactions = m.get("reactions").and_then(Value::as_array);
    for (i, r) in reactions.into_iter().flatten().enumerate() {
        let path = format!("/message/reactions/{i}");
        problems.extend(unread_keys(r, REACTION_KEYS, &path));
        let emoji = r.get("emoji");
        if let Some(e) = emoji {
            problems.extend(unread_keys(e, &["unicode"], &format!("{path}/emoji")));
        }
        let Some(unicode) = emoji.and_then(|e| e.get("unicode")).and_then(Value::as_str) else {
            problems.push(Problem::field("emoji", Reason::UncoveredType, &shape_of(r)).at(path));
            continue;
        };
        let reactors = r.get("reactor_emails").and_then(Value::as_array);
        for email in reactors.into_iter().flatten().filter_map(Value::as_str) {
            let rid = ids::message_reaction(ctx.source_id, ctx.message_id, email, unicode);
            item.reactions.push(NormalizedReaction {
                count: 1,
                reaction_uuid: rid.uuid,
                reactor_handle: Handle::email(email),
                reactor_display: ctx.name_of(email),
                reactor_kind: AuthorKind::Named,
                emoji: unicode.to_string(),
                image: None,
                date_ms: None,
                source_ref: Some(UpstreamRef::new(rid.entity_kind, rid.natural_key)),
            });
        }
    }
    item.problems = problems;

    let mut items = versions(ctx, m, &item);
    items.push(item);
    let at = OrderKey::default().number(date_ms.unwrap_or(i64::MIN));
    let at = at.text(message_id);
    let items = items.into_iter().enumerate();
    items
        .map(|(n, item)| (at.clone().number(n as i64), item))
        .collect()
}

/// Earlier versions as items of their own, oldest first, folded together
/// just above the message they became.
fn versions(ctx: &Ctx, m: &Value, now: &NormalizedChatItem) -> Vec<NormalizedChatItem> {
    let branch = format!("versions:{}", ctx.message_id);
    let mut out = Vec::new();
    for (n, v) in list(m, "previous_message_versions").enumerate() {
        let path = format!("/message/previous_message_versions/{n}");
        let mut problems = unread_keys(v, VERSION_KEYS, &path);
        // A version is dated by when it was saved; the first, never
        // edited before, by when the message was sent.
        let stamp = v
            .get("updated_date")
            .or_else(|| v.get("created_date"))
            .and_then(Value::as_str);
        let date_ms = own_stamp_ms(stamp, "updated_date", parse_date_ms, &mut problems);
        let text = v.get("text").and_then(Value::as_str).unwrap_or("");
        let mut parts = typed(text);
        let shown = Shown::read(
            v.get("annotations"),
            text,
            &format!("{path}/annotations"),
            &mut problems,
        );
        parts.extend(shown.lines);
        let files = files(
            ctx,
            v.get("attached_files"),
            &format!("{path}/attached_files"),
            &mut problems,
        );
        let id = ids::message_version(ctx.source_id, ctx.message_id, n, date_ms);
        let version = NormalizedChatItem {
            date_offset_secs: stamp.and_then(parse_date_offset_secs),
            author_handle: now.author_handle.clone(),
            author_kind: now.author_kind,
            author_display: now.author_display.clone(),
            text: parts,
            kind_label: Some(kinds::GOOGLE_CHAT_MESSAGE_VERSION),
            branch: vec![branch.clone()],
            problems,
            ..NormalizedChatItem::new(id, date_ms)
        };
        out.push(with_files(version, files));
    }
    out
}

/// The message a reply quotes, as a quote block above the reply.
fn quote(q: &Value, problems: &mut Vec<Problem>) -> Block {
    let path = "/message/quoted_message_metadata";
    problems.extend(unread_keys(q, QUOTE_KEYS, path));
    let creator = q.get("creator");
    if let Some(c) = creator {
        problems.extend(unread_keys(c, PERSON_KEYS, &format!("{path}/creator")));
    }
    let who = creator
        .and_then(|c| c.get("name"))
        .and_then(Value::as_str)
        .or_else(|| creator.and_then(|c| c.get("email")).and_then(Value::as_str))
        .unwrap_or("Unknown");
    let text = q.get("text").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![Block::Para(vec![strong(who), plain(":")])];
    lines.extend(typed(text));
    // The quoted message's own previews and files are drawn where it is;
    // here they only need counting.
    let mut ignored = Vec::new();
    let shown = Shown::read(
        q.get("annotations"),
        text,
        &format!("{path}/annotations"),
        &mut ignored,
    );
    problems.extend(ignored);
    lines.extend(shown.lines);
    let n_files = q
        .get("attached_files")
        .and_then(Value::as_array)
        .map_or(0, |a| {
            for (i, f) in a.iter().enumerate() {
                problems.extend(unread_keys(
                    f,
                    FILE_KEYS,
                    &format!("{path}/attached_files/{i}"),
                ));
            }
            a.len()
        });
    if n_files > 0 {
        let s = if n_files == 1 { "" } else { "s" };
        let files = em(format!("{n_files} attached file{s}"));
        lines.push(Block::Para(vec![files]));
    }
    Block::Quote(lines)
}

/// What a message's annotations add to its text: a link, a Drive file or
/// a video the text does not already show, a Meet link, a call.
#[derive(Default)]
struct Shown {
    lines: Vec<Block>,
    call: Option<String>,
}

impl Shown {
    fn read(
        annotations: Option<&Value>,
        text: &str,
        path: &str,
        problems: &mut Vec<Problem>,
    ) -> Self {
        let mut out = Shown::default();
        let listed = annotations.and_then(Value::as_array);
        for (i, a) in listed.into_iter().flatten().enumerate() {
            let path = format!("{path}/{i}");
            problems.extend(unread_keys(a, ANNOTATION_KEYS, &path));
            if let Some(u) = a.get("url_metadata") {
                problems.extend(unread_keys(u, URL_KEYS, &format!("{path}/url_metadata")));
                let url = u.get("url").and_then(only_string);
                let title = u
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                if let Some(url) = url.filter(|url| !text.contains(url)) {
                    out.lines.push(marked_link("🔗", url, title.unwrap_or(url)));
                }
            }
            if let Some(d) = a.get("drive_metadata") {
                problems.extend(unread_keys(
                    d,
                    DRIVE_KEYS,
                    &format!("{path}/drive_metadata"),
                ));
                if let Some(id) = d
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !text.contains(id))
                {
                    let title = d
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .unwrap_or("A Drive file");
                    let url = format!("https://drive.google.com/open?id={id}");
                    out.lines.push(marked_link("📄", &url, title));
                }
            }
            if let Some(y) = a.get("youtube_metadata") {
                problems.extend(unread_keys(
                    y,
                    YOUTUBE_KEYS,
                    &format!("{path}/youtube_metadata"),
                ));
                if let Some(id) = y
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !text.contains(id))
                {
                    let url = format!("https://www.youtube.com/watch?v={id}");
                    out.lines.push(marked_link("▶", &url, &url));
                }
            }
            if let Some(f) = a.get("format_metadata") {
                problems.extend(unread_keys(
                    f,
                    FORMAT_KEYS,
                    &format!("{path}/format_metadata"),
                ));
            }
            if let Some(g) = a.get("gsuite_integration_metadata") {
                let p = format!("{path}/gsuite_integration_metadata");
                problems.extend(unread_keys(g, &["call_data"], &p));
                if let Some(c) = g.get("call_data") {
                    problems.extend(unread_keys(c, &["call_status"], &format!("{p}/call_data")));
                    let status = c.get("call_status").and_then(Value::as_str);
                    out.call = Some(match status.filter(|s| is_enum_word(s)) {
                        Some(s) => enum_words(s),
                        None => "A call".to_string(),
                    });
                }
            }
            if let Some(v) = a.get("video_call_metadata") {
                let p = format!("{path}/video_call_metadata");
                problems.extend(unread_keys(v, &["meeting_space"], &p));
                if let Some(space) = v.get("meeting_space") {
                    problems.extend(unread_keys(
                        space,
                        &["meeting_url"],
                        &format!("{p}/meeting_space"),
                    ));
                    if let Some(url) = space
                        .get("meeting_url")
                        .and_then(Value::as_str)
                        .filter(|u| !text.contains(u))
                    {
                        out.lines.push(marked_link("📹", url, url));
                    }
                }
            }
        }
        out
    }
}

/// The one string an object holds: Chat wraps a preview's URL in an
/// object whose single key says not to use it directly.
fn only_string(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Object(m) if m.len() == 1 => m.values().next()?.as_str(),
        _ => None,
    }
}

fn files(
    ctx: &Ctx,
    listed: Option<&Value>,
    path: &str,
    problems: &mut Vec<Problem>,
) -> Vec<NormalizedAttachment> {
    let mut out = Vec::new();
    for (i, f) in listed
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let path = format!("{path}/{i}");
        problems.extend(unread_keys(f, FILE_KEYS, &path));
        let Some(export) = f
            .get("export_name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        else {
            problems
                .push(Problem::field("export_name", Reason::UncoveredType, &shape_of(f)).at(path));
            continue;
        };
        let shown = f
            .get("original_name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .unwrap_or(export);
        out.push(attachment(
            ChatAttachmentRow::edge_id(ctx.message_id, export),
            shown,
            export,
            FileKey::of::<ChatAttachmentRow>(ChatAttachmentRow::attachment(ctx.message_id, export)),
        ));
    }
    out
}

/// The owning space id for a message. Takeout `message_id`s are
/// `"<space>/<topic>/<message>"`, so the first path segment is the
/// space. Falls back to the whole id when there's no `/`.
pub fn space_of(message_id: &str) -> &str {
    let first = message_id.split('/').next();
    first.filter(|s| !s.is_empty()).unwrap_or(message_id)
}

/// The space id in a `chat_groups` directory name (`"DM <id>"`, `"Space
/// <id>"`) or a `membership_info` group id (`"Space <id>"`): its last
/// word, the value [`space_of`] parses out of a `message_id`.
pub fn space_of_dir(dir: &str) -> &str {
    let last = dir.rsplit(' ').next();
    last.filter(|s| !s.is_empty()).unwrap_or(dir)
}

/// The offset a chat date was written in (`CET` is `+01:00`), in
/// seconds east of UTC.
pub fn parse_date_offset_secs(s: &str) -> Option<i32> {
    datalib_time::written_offset_secs(
        &datalib_etl_google_takeout::ingest::time::parse_chat_long_form(s)?,
    )
}

/// Google Chat's `Tuesday, February 11, 2025 at 11:33:35 AM UTC`, read as
/// the ingest reads it, so a zone it knows is one this knows.
pub fn parse_date_ms(s: &str) -> Option<i64> {
    let read = datalib_etl_google_takeout::ingest::time::parse_chat_long_form(s)?;
    crate::render::rfc_3339_ms(&read)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    const SENT: &str = "Tuesday, February 11, 2364 at 11:33:35 AM UTC";
    const EDITED: &str = "Tuesday, February 11, 2364 at 11:40:00 AM UTC";
    const ID: &str = "AAAA-BRIDGE/t1/t1";

    fn group() -> Value {
        json!({"name": "Bridge crew", "members": [
            {"name": "Jean-Luc Picard", "email": "picard@enterprise.starfleet", "user_type": "Human"},
            {"name": "Data", "email": "data@enterprise.starfleet", "user_type": "Human"},
        ]})
    }

    fn msg(extra: Value) -> Value {
        let mut m = json!({
            "creator": {"name": "Data", "email": "data@enterprise.starfleet", "user_type": "Human"},
            "created_date": SENT,
            "text": "Spot is well.",
            "topic_id": "t1",
            "message_id": ID,
        });
        let extra = extra.as_object().unwrap().clone();
        m.as_object_mut().unwrap().extend(extra);
        m
    }

    fn items(m: &Value, around: &Around<'_>) -> Vec<NormalizedChatItem> {
        let said = message("src", ID, m, around);
        assert!(said.is_sorted_by_key(|(order, _)| order.clone()));
        said.into_iter().map(|(_, item)| item).collect()
    }

    fn only(extra: Value) -> NormalizedChatItem {
        let mut all = items(&msg(extra), &Around::default());
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    #[test]
    fn a_space_is_titled_and_a_direct_message_is_named_after_its_people() {
        let id = || ids::feed_item("src", ids::KIND_SPACE, "AAAA", None);
        let (chat, findings) = space(id(), Some(&group()), Vec::new());
        assert_eq!(chat.title.as_deref(), Some("Bridge crew"));
        assert!(chat.named_after.is_empty());
        assert!(findings.is_empty());

        let mut unnamed = group();
        unnamed["name"].take();
        unnamed["motto"] = json!("Boldly");
        let (chat, findings) = space(id(), Some(&unnamed), Vec::new());
        assert_eq!(chat.title, None);
        assert_eq!(chat.display, "Jean-Luc Picard, Data");
        assert_eq!(chat.named_after.len(), 2);
        assert_eq!(findings.len(), 1);

        let (chat, _) = space(id(), None, Vec::new());
        assert_eq!(chat.display, "AAAA");
    }

    /// Earlier versions fold in above the message, oldest first, and the
    /// message says it was edited.
    #[test]
    fn earlier_versions_fold_in_above_the_message() {
        let m = msg(json!({
            "text": "Spot is well fed.",
            "updated_date": EDITED,
            "previous_message_versions": [
                {"text": "Spot is well.", "created_date": SENT},
            ],
        }));
        let got = items(&m, &Around::default());
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].branch, [format!("versions:{ID}")]);
        assert_eq!(draw(&got[0].text).trim_end(), "Spot is well.");
        assert!(got[1].branch.is_empty());
        assert!(draw(&got[1].text).contains("*Edited <time datetime=\"2364-02-11T"));
        assert!(got.iter().all(|i| i.problems.is_empty()), "{got:?}");
    }

    #[test]
    fn a_reply_quotes_and_a_thread_reply_says_whose_thread() {
        let first = msg(json!({}));
        assert_eq!(starter(ID, &first), None, "it started the thread");
        let reply = msg(json!({
            "text": "Make it so.",
            "quoted_message_metadata": {
                "creator": {"name": "Data", "email": "data@enterprise.starfleet", "user_type": "Human"},
                "text": "Shall I feed Spot?",
            },
        }));
        assert_eq!(starter("AAAA-BRIDGE/t1/m2", &reply).as_deref(), Some(ID));
        let around = Around {
            starter: Some((ID, &first)),
            ..Around::default()
        };
        let item = items(&reply, &around).remove(0);
        let started = ids::message("src", ID, parse_date_ms(SENT)).uuid;
        assert_eq!(item.reply_to, Some(started));
        let text = draw(&item.text);
        assert!(text.starts_with("↪ *In the thread Data started*"), "{text}");
        let quoted = "> **Data**:\n>\n> Shall I feed Spot?";
        assert!(text.contains(quoted), "{text}");
        assert!(text.ends_with("Make it so.\n\n"));
    }

    #[test]
    fn reactions_are_one_per_reactor_named_from_the_members() {
        let m = msg(
            json!({"reactions": [{"emoji": {"unicode": "🖖"}, "reactor_emails": ["picard@enterprise.starfleet", "q@continuum.example"]}]}),
        );
        let group = group();
        let around = Around {
            group: Some(&group),
            ..Around::default()
        };
        let r = items(&m, &around).remove(0).reactions;
        let who: Vec<&str> = r.iter().map(|r| r.reactor_display.as_str()).collect();
        assert_eq!(who, ["Jean-Luc Picard", "q@continuum.example"]);
    }

    #[test]
    fn a_link_the_text_does_not_show_is_drawn_and_a_call_is_a_system_item() {
        let link = only(json!({"text": "Briefing notes", "annotations": [
            {"start_index": 0, "length": 8, "url_metadata": {
                "url": {"private_do_not_access_or_else_safe_url_do_not_use": "https://memory-alpha.example/wiki/Spot"},
                "title": "Spot", "snippet": "A cat.", "image_url": ""}},
            {"start_index": 9, "length": 5, "drive_metadata": {"id": "1DRIVEID", "title": "Duty roster", "thumbnail_url": ""}},
            {"start_index": 0, "length": 8, "format_metadata": {"format_type": "BOLD"}},
        ]}));
        let text = draw(&link.text);
        assert!(
            text.contains("🔗 [Spot](https://memory-alpha.example/wiki/Spot)"),
            "{text}"
        );
        assert!(text.contains("📄 [Duty roster](https://drive.google.com/open?id=1DRIVEID)"));
        assert!(link.problems.is_empty(), "{:?}", link.problems);

        let call = only(
            json!({"text": "", "annotations": [{"start_index": 0, "length": 1,
                "gsuite_integration_metadata": {"call_data": {"call_status": "CALL_ENDED"}}}]}),
        );
        assert_eq!(call.kind, ItemKind::System);
        assert_eq!(call.system_note.as_deref(), Some("Call ended"));
    }

    /// A call that names its Meet link is a message, so the link shows.
    #[test]
    fn a_call_with_a_meet_link_keeps_the_link() {
        let item = only(json!({"text": "", "annotations": [
            {"start_index": 0, "length": 1, "gsuite_integration_metadata": {"call_data": {"call_status": "CALL_ENDED"}}},
            {"start_index": 0, "length": 1, "video_call_metadata": {"meeting_space": {"meeting_url": "https://meet.google.com/tng-tenf-wrd"}}},
        ]}));
        assert_eq!(item.kind, ItemKind::Text);
        assert_eq!(
            draw(&item.text).trim_end(), "📹 [https://meet.google.com/tng-tenf-wrd](https://meet.google.com/tng-tenf-wrd)\n\n*Call ended*"
        );
    }

    #[test]
    fn a_starred_message_is_labelled_and_an_unread_key_is_reported_by_shape() {
        let user = json!({"user": {"name": "Data", "email": "data@enterprise.starfleet", "user_type": "Human"},
                          "starred_message_ids": [ID], "unsent_drafts": [1, 2]});
        assert_eq!(starred(&user).collect::<Vec<_>>(), [ID]);
        let around = Around {
            starred: true,
            ..Around::default()
        };
        let item = items(&msg(json!({"future_field": {"a": 1}})), &around).remove(0);
        assert_eq!(item.labels, ["Starred"]);
        let shapes = |found: &[Problem]| -> Vec<(String, String)> {
            let of = |p: &Problem| (p.field.clone().unwrap(), p.sample.clone());
            found.iter().map(of).collect()
        };
        let unread = [("future_field".into(), "object{a}".into())];
        assert_eq!(shapes(&item.problems), unread);
        let unread = [("unsent_drafts".into(), "array(2)".into())];
        assert_eq!(shapes(&user_findings(&user)), unread);
    }

    /// A message a bot sent carries `secondary_message_key`, a second id
    /// for it; it was reported as a key the render left unread.
    #[test]
    fn a_bots_second_message_id_is_no_problem() {
        let item = only(json!({
            "creator": {"name": "Ship's Computer", "email": "computer@enterprise.starfleet", "user_type": "Bot"},
            "secondary_message_key": "INT:PN-170100000000000000001:0123456789abcdef",
        }));
        assert!(item.problems.is_empty(), "{:?}", item.problems);
    }

    #[test]
    fn attachments_name_their_edge() {
        let item = only(
            json!({"attached_files": [{"original_name": "spot.png", "export_name": "spot.png"}]}),
        );
        assert_eq!(item.kind, ItemKind::Attachment);
        let a = &item.attachments[0];
        assert_eq!(a.file_name.as_deref(), Some("spot.png"));
        assert_eq!(a.mime_type.as_deref(), Some("image/png"));
        let edge = ChatAttachmentRow::edge_id(ID, "spot.png");
        assert_eq!(a.ref_id, Some(edge));
    }

    #[test]
    fn spaces_are_read_out_of_ids_and_dirs() {
        assert_eq!(space_of("AAAA/abc/def"), "AAAA");
        assert_eq!(space_of("no-slash"), "no-slash");
        assert_eq!(space_of_dir("DM AAAA"), "AAAA");
        assert_eq!(space_of_dir("Space BBBB"), "BBBB");
    }

    #[test]
    fn a_date_with_a_narrow_no_break_space_parses() {
        let feb = parse_date_ms("Tuesday, February 11, 2025 at 11:33:35\u{202f}AM UTC");
        assert_eq!(feb, Some(1_739_273_615_000));
    }

    /// A Chat message dated in a zone outside North America got its time
    /// from the ingest and none from the render, which read only `UTC`.
    #[test]
    fn a_date_in_any_zone_the_ingest_reads_parses() {
        assert_eq!(
            parse_date_ms("Tuesday, February 11, 2025 at 11:33:35 AM CET"),
            parse_date_ms("Tuesday, February 11, 2025 at 10:33:35 AM UTC"),
        );
        assert!(parse_date_ms("Tuesday, February 11, 2025 at 11:33:35 AM GMT+5:30").is_some());
    }

    /// A shape we don't recognize must produce no timestamp, never the
    /// epoch: a row dated `0` sorts into the grid as a real 1970 record.
    #[test]
    fn unparseable_dates_yield_none_not_the_epoch() {
        for bad in [
            "",
            "not a date",
            // Right words, wrong shape (no weekday, no "at").
            "February 11, 2025 11:33:35 AM UTC",
            // A zone name two zones share: refusing is the point.
            "Tuesday, February 11, 2025 at 11:33:35 AM IST",
        ] {
            assert_eq!(parse_date_ms(bad), None, "{bad:?} got a stamp");
        }
    }
}
