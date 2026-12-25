//! Messenger: one document per conversation.
//! People are names here, and an account deleted since is `Facebook user`
//! or no name at all; `People` decides who each name is.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedChat, NormalizedChatItem, NormalizedReaction,
    UpstreamRef,
};
use datalib_etl_render::blocks::{self, text, typed, Block};
use datalib_handle::Handle;
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::common::{chat_item, media_attachment, profile, shape_of, str_field, unread_keys};
use crate::ids;
use crate::owner::Owner;

pub fn messenger_profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::MESSENGER_STAMP_PRECISION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
        ..profile(
            crate::kinds::FACEBOOK_CONVERSATION,
            crate::kinds::FACEBOOK_MESSAGE,
            ids::KIND_CONVERSATION,
        )
    }
}

/// What a message carries its files under, beside `sticker`.
const MEDIA_LISTS: &[&str] = &["photos", "videos", "gifs", "audio_files", "files"];

/// Every message key this render reads, or leaves out on purpose (`ip`;
/// the two withheld flags are reported when set).
const MESSAGE_KEYS: &[&str] = &[
    "sender_name",
    "timestamp_ms",
    "content",
    "photos",
    "videos",
    "gifs",
    "audio_files",
    "files",
    "sticker",
    "share",
    "reactions",
    "is_unsent",
    "is_geoblocked_for_viewer",
    "is_unsent_image_by_messenger_kid_parent",
    "ip",
];

/// The conversation file's keys, beside the `messages` the ingest split
/// off.
const THREAD_KEYS: &[&str] = &[
    "participants",
    "title",
    "is_still_participant",
    "thread_path",
    "magic_words",
    "joinable_mode",
    "is_pending",
];
const SHARE_KEYS: &[&str] = &["link", "share_text"];
const REACTION_KEYS: &[&str] = &["reaction", "actor", "timestamp"];
const MEDIA_KEYS: &[&str] = &["uri", "creation_timestamp", "ai_stickers"];

/// How Facebook writes an account deleted since: `Facebook user`, or
/// nothing at all.
fn is_deleted_account(name: &str) -> bool {
    let name = name.trim();
    name.is_empty() || name.eq_ignore_ascii_case("Facebook user")
}

/// Who a name in one conversation is. A deleted account is told apart
/// only where the conversation lists just one: then the conversation's
/// id is the account's handle. Several in one conversation are
/// indistinguishable, and say so; one that left the conversation is not
/// listed, so how many there were is not known.
pub struct People<'a> {
    pub thread_id: &'a str,
    pub deleted: usize,
}

impl<'a> People<'a> {
    pub fn of(thread_id: &'a str, t: &Value) -> Self {
        let names = participants(t);
        People {
            thread_id,
            deleted: names.iter().filter(|n| is_deleted_account(n)).count(),
        }
    }

    fn who(&self, name: &str) -> (String, Option<Handle>, AuthorKind) {
        if !is_deleted_account(name) {
            let name = name.trim();
            return (
                name.to_string(),
                Handle::facebook_name(name),
                AuthorKind::Named,
            );
        }
        let (shown, handle) = match self.deleted {
            0 => ("Facebook user".to_string(), None),
            1 => (
                "Facebook user".to_string(),
                Handle::facebook_deleted(self.thread_id),
            ),
            n => (
                format!("Facebook user (one of {n} deleted accounts here)"),
                None,
            ),
        };
        (shown, handle, AuthorKind::Unknown)
    }
}

/// Everyone the conversation `t` lists, by the name it gives them.
fn participants(t: &Value) -> Vec<&str> {
    let listed = t.pointer("/thread/participants").and_then(Value::as_array);
    let listed = listed.into_iter().flatten();
    listed.map(|p| str_field(p, "name").unwrap_or("")).collect()
}

/// Whether anyone the message `m` names is an account deleted since, who
/// is known only by who else its conversation lists.
pub fn names_a_deleted_account(m: &Value) -> bool {
    let reactions = m.get("reactions").and_then(Value::as_array);
    let actors = reactions.into_iter().flatten().map(|r| r.get("actor"));
    std::iter::once(m.get("sender_name"))
        .chain(actors)
        .any(|name| is_deleted_account(name.and_then(Value::as_str).unwrap_or("")))
}

pub fn conversation(row_id: &str, t: &Value, owner: &Owner) -> NormalizedChat {
    let title = t.pointer("/thread/title").and_then(Value::as_str);
    let title = title.unwrap_or("").trim();
    let names = participants(t);
    let id = ids::conversation(&owner.source_id, row_id);
    NormalizedChat {
        named_after: named_after(title, &names, owner, &People::of(row_id, t)),
        account_handles: owner.account_handles(),
        ..NormalizedChat::new(id, display(row_id, title, &names, owner))
    }
}

/// The folder the export files the conversation `t` in.
pub fn folder_of(t: &Value) -> &str {
    str_field(t, "folder").unwrap_or("inbox")
}

/// What render does not read of a whole conversation: a key of the file,
/// a `magic_words` list with something in it.
pub fn conversation_unread(t: &Value) -> Vec<Problem> {
    let thread = t.get("thread").unwrap_or(&Value::Null);
    let mut out = unread_keys(thread, THREAD_KEYS, "/thread");
    if let Some(words) = thread
        .get("magic_words")
        .filter(|w| w.as_array().is_some_and(|a| !a.is_empty()))
    {
        out.push(
            Problem::field("magic_words", Reason::UncoveredType, &shape_of(words))
                .at("/thread/magic_words"),
        );
    }
    out
}

/// `<thread>:<timestamp_ms>:<n>` in time order, then `n`.
pub fn order_in_thread(row_id: &str) -> (i64, i64) {
    let mut parts = row_id.rsplitn(3, ':');
    let n = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let ms = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (ms, n)
}

/// The conversation's title; else who is in it besides the owner. Every
/// deleted account's one-to-one conversation is titled `Facebook user`,
/// so each carries its id to be told apart in a list.
fn display(row_id: &str, title: &str, participants: &[&str], owner: &Owner) -> String {
    if !title.is_empty() && !is_deleted_account(title) {
        return title.to_string();
    }
    let others: Vec<&str> = participants
        .iter()
        .copied()
        .filter(|n| *n != owner.name && !is_deleted_account(n))
        .collect();
    if others.is_empty() {
        format!("Facebook user · {row_id}")
    } else {
        others.join(", ")
    }
}

/// Who a conversation is named after when its name is its people: one
/// with no title, or whose title is only the other people's names, as
/// the export titles a one-to-one conversation. A deleted account is
/// one of them under the handle `People` gives it.
fn named_after(
    title: &str,
    participants: &[&str],
    owner: &Owner,
    people: &People,
) -> Vec<NamedPerson> {
    let others: Vec<&str> = participants
        .iter()
        .copied()
        .filter(|n| *n != owner.name)
        .collect();
    let named: Vec<&str> = others
        .iter()
        .copied()
        .filter(|n| !is_deleted_account(n))
        .collect();
    if !is_deleted_account(title) && title != named.join(", ") {
        return Vec::new();
    }
    others
        .into_iter()
        .map(|n| {
            let (shown, handle, _) = people.who(n);
            NamedPerson { shown, handle }
        })
        .collect()
}

pub fn message(
    source_id: &str,
    row_id: &str,
    m: &Value,
    people: &People<'_>,
) -> NormalizedChatItem {
    let mut problems = unread_keys(m, MESSAGE_KEYS, "/message");
    let date_ms = m
        .get("timestamp_ms")
        .and_then(Value::as_i64)
        .filter(|ms| *ms > 0);
    if date_ms.is_none() {
        let shape = m
            .get("timestamp_ms")
            .map_or("missing".to_string(), shape_of);
        problems.push(
            Problem::field("timestamp_ms", Reason::CoercionFailed, &shape)
                .at("/message/timestamp_ms"),
        );
    }
    for key in ["sender_name", "content"] {
        if let Some(v) = m.get(key).filter(|v| !v.is_string()) {
            problems.push(
                Problem::field(key, Reason::UncoveredType, &shape_of(v))
                    .at(format!("/message/{key}")),
            );
        }
    }
    for flag in [
        "is_geoblocked_for_viewer",
        "is_unsent_image_by_messenger_kid_parent",
    ] {
        if m.get(flag).and_then(Value::as_bool) == Some(true) {
            problems.push(Problem::explained(
                Reason::NotFound,
                Some("content".to_string()),
                &format!("the export withholds it (`{flag}`)"),
            ));
        }
    }
    let author = people.who(m.get("sender_name").and_then(Value::as_str).unwrap_or(""));

    let content = str_field(m, "content");
    let mut body = content.map(typed).unwrap_or_default();
    if let Some(share) = m.get("share") {
        problems.extend(unread_keys(share, SHARE_KEYS, "/message/share"));
        let shared = |link| Block::Para(vec![text("🔗 "), link]);
        match (str_field(share, "share_text"), str_field(share, "link")) {
            (Some(t), Some(l)) => body.push(shared(blocks::link(l, vec![text(t)]))),
            (None, Some(l)) if !content.is_some_and(|c| c.contains(l)) => {
                body.push(shared(blocks::url(l)))
            }
            (Some(t), None) => body.extend(typed(t)),
            _ => {}
        }
    }

    let mut media: Vec<(String, &Value)> = Vec::new();
    for list in MEDIA_LISTS {
        let entries = m.get(*list).and_then(Value::as_array).into_iter().flatten();
        for (i, v) in entries.enumerate() {
            media.push((format!("/message/{list}/{i}"), v));
        }
    }
    if let Some(sticker) = m.get("sticker") {
        media.push(("/message/sticker".to_string(), sticker));
    }
    let mut attachments = Vec::new();
    for (path, v) in media {
        problems.extend(unread_keys(v, MEDIA_KEYS, &path));
        match media_attachment(v) {
            Some(att) => attachments.push(att),
            None => {
                problems.push(Problem::field("uri", Reason::UncoveredType, &shape_of(v)).at(path))
            }
        }
    }

    let unsent = m.get("is_unsent").and_then(Value::as_bool) == Some(true);
    if unsent && !(body.is_empty() && attachments.is_empty()) {
        body.push(Block::Para(vec![blocks::em("Unsent")]));
    }
    let empty = body.is_empty() && attachments.is_empty();
    let id = ids::message(source_id, row_id, date_ms);
    let mut item = chat_item(id, author, date_ms, body, attachments);
    // A message the export carries nothing of still happened: say so
    // rather than draw a bare header.
    if empty {
        item.kind = ItemKind::System;
        let note = if unsent {
            "Unsent"
        } else {
            "No content in the export"
        };
        item.system_note = Some(note.to_string());
    }
    let reactions = m.get("reactions").and_then(Value::as_array);
    for (i, r) in reactions.into_iter().flatten().enumerate() {
        let path = format!("/message/reactions/{i}");
        problems.extend(unread_keys(r, REACTION_KEYS, &path));
        match reaction(source_id, row_id, r, people) {
            Some(reaction) => {
                // The export can list one twice.
                let uuid = &reaction.reaction_uuid;
                if item.reactions.iter().all(|r| r.reaction_uuid != *uuid) {
                    item.reactions.push(reaction);
                }
            }
            None => problems
                .push(Problem::field("reaction", Reason::UncoveredType, &shape_of(r)).at(path)),
        }
    }
    item.problems = problems;
    item
}

fn reaction(
    source_id: &str,
    message_row_id: &str,
    r: &Value,
    people: &People<'_>,
) -> Option<NormalizedReaction> {
    let emoji = str_field(r, "reaction")?;
    let actor = r.get("actor").and_then(Value::as_str).unwrap_or("");
    let date_ms = r
        .get("timestamp")
        .and_then(Value::as_i64)
        .filter(|s| *s > 0)
        .map(|s| s * 1000);
    let id = ids::message_reaction(source_id, message_row_id, actor, emoji, date_ms);
    let (reactor_display, reactor_handle, reactor_kind) = people.who(actor);
    Some(NormalizedReaction {
        count: 1,
        reaction_uuid: id.uuid,
        reactor_handle,
        reactor_kind,
        reactor_display,
        emoji: emoji.to_string(),
        image: None,
        date_ms,
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::picard;
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    fn thread(participants: &[&str], title: &str) -> Value {
        let listed: Vec<Value> = participants.iter().map(|n| json!({"name": n})).collect();
        json!({"folder": "inbox", "thread": {"title": title, "participants": listed}})
    }

    fn author(t: &Value, id: &str, name: &str) -> (String, Option<String>) {
        let m = json!({"sender_name": name, "content": "hi", "timestamp_ms": 1});
        let item = message("fb", "2:1:0", &m, &People::of(id, t));
        let handle = item.author_handle.map(|h| h.to_string());
        (item.author_display, handle)
    }

    /// One deleted account in a conversation is told apart by the
    /// conversation; two cannot be, and are not given a handle that
    /// would merge them.
    #[test]
    fn a_deleted_account_has_a_handle_only_where_it_is_the_only_one() {
        let one = thread(&["Facebook user", "Jean-Luc Picard"], "Facebook user");
        let called = conversation("2", &one, &picard()).display;
        assert_eq!(called, "Facebook user · 2");
        assert_eq!(
            author(&one, "2", "Facebook user"),
            ("Facebook user".into(), Some("facebook:deleted/2".into()))
        );
        assert_eq!(
            author(&one, "2", "Jean-Luc Picard"),
            (
                "Jean-Luc Picard".into(),
                Some("facebook:name/Jean-Luc Picard".into())
            )
        );

        let several = ["Jean-Luc Picard", "Worf", "Facebook user", ""];
        let group = thread(&several, "Ten Forward");
        assert_eq!(conversation("4", &group, &picard()).display, "Ten Forward");
        let deleted = author(&group, "4", "");
        assert_eq!(
            deleted,
            (
                "Facebook user (one of 2 deleted accounts here)".into(),
                None
            )
        );
        assert_eq!(author(&group, "4", "Facebook user"), deleted);
        let worf = author(&group, "4", "Worf");
        assert_eq!(worf.1.as_deref(), Some("facebook:name/Worf"));
    }

    #[test]
    fn a_message_or_a_reaction_can_name_a_deleted_account() {
        let named = |m: Value| names_a_deleted_account(&m);
        assert!(!named(json!({"sender_name": "Worf"})));
        assert!(named(json!({"sender_name": "Facebook user"})));
        assert!(named(json!({"content": "by no one"})));
        assert!(named(
            json!({"sender_name": "Worf", "reactions": [{"actor": ""}]})
        ));
    }

    #[test]
    fn two_in_one_millisecond_keep_their_order() {
        let ids = [
            "1:0000000000009:1",
            "1:0000000000010:0",
            "1:0000000000009:0",
        ];
        let mut sorted = ids;
        sorted.sort_by_key(|id| order_in_thread(id));
        assert_eq!(sorted, [ids[2], ids[0], ids[1]]);
    }

    #[test]
    fn a_share_unsent_message_and_reactions() {
        let shown = |m: Value| {
            let people = People {
                thread_id: "1",
                deleted: 0,
            };
            message("fb", "1:1:0", &m, &people)
        };
        let share = shown(json!({"sender_name": "Jean-Luc Picard", "content": "Look",
            "share": {"link": "https://risa.example/", "share_text": "Risa"}}));
        assert_eq!(
            draw(&share.text).trim_end(),
            "Look\n\n🔗 [Risa](https://risa.example/)"
        );
        let unsent = shown(json!({"sender_name": "William Riker", "is_unsent": true}));
        assert_eq!(unsent.kind, ItemKind::System);
        assert_eq!(unsent.system_note.as_deref(), Some("Unsent"));
        let love = json!({"reaction": "❤", "actor": "Jean-Luc Picard", "timestamp": 4});
        let tea = shown(json!({"sender_name": "William Riker", "content": "Tea?",
            "reactions": [love, {"reaction": "😆", "actor": "William Riker"}, love]}));
        let [first, second] = tea.reactions.as_slice() else {
            panic!("one listed twice is one: {:?}", tea.reactions)
        };
        assert_eq!(first.emoji, "❤");
        assert_eq!(first.date_ms, Some(4_000));
        let handle = first.reactor_handle.as_ref().map(|h| h.as_str());
        assert_eq!(handle, Some("facebook:name/Jean-Luc Picard"));
        assert_eq!(second.date_ms, None);
        assert_ne!(first.reaction_uuid, second.reaction_uuid);
    }
}
