//! A TNG account's Google Chat, as the worlds the synthesizer turns into
//! playback tapes. Field names are as the live API answered them
//! (2026-12-09); the values are made up.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datalib_etl_google_chat::ingest::{events, times};
use datalib_etl_google_chat::synthesize::write_world;
use datalib_time::IsoOffsetTimestamp;
use serde_json::{json, Value};

pub const PICARD: &str = "users/1701";
pub const RIKER: &str = "users/1702";
pub const TROI: &str = "users/1703";
pub const DATA: &str = "users/1704";
/// Tasha Yar's account, deleted: Google names it and nothing resolves it.
pub const YAR: &str = "users/1705";

pub const BRIDGE: &str = "spaces/AAAABridge";
pub const RIKER_DM: &str = "spaces/RikerDM01";
pub const YAR_DM: &str = "spaces/YarDM0001";

/// Messages in the bridge, more than two pages of them.
pub const BRIDGE_MESSAGES: usize = 230;
/// The bridge message two replies answer in its thread.
pub const THREAD_START: u64 = 100;
pub const REPLIES: [u64; 2] = [102, 104];
/// The bridge message a person uploaded a file to, and one that links a
/// Drive file.
pub const UPLOAD: u64 = 200;
pub const DRIVE_LINK: u64 = 201;
pub const LOG_FILE: &str = "AAAABridge/log-txt";

pub fn now() -> IsoOffsetTimestamp {
    datalib_time::parse_with_assumed_utc("2364-06-01T00:00:00Z").unwrap()
}

/// A day after [`now`], when the changes are due again.
pub fn later() -> IsoOffsetTimestamp {
    datalib_time::parse_with_assumed_utc("2364-06-02T00:00:00Z").unwrap()
}

pub fn micros(t: &IsoOffsetTimestamp) -> u64 {
    times::from_millis(t.to_unix_millis())
}

/// When something happened `minutes` after 2364-05-01, with a few
/// microseconds as Google writes them.
pub fn at(minutes: u64) -> u64 {
    let start = datalib_time::parse_with_assumed_utc("2364-05-01T00:00:00Z").unwrap();
    micros(&start) + minutes * 60_000_000 + 123_456
}

pub fn stamp(t: u64) -> String {
    times::rfc3339(t)
}

fn person(user: &str) -> (&'static str, &'static str) {
    match user {
        PICARD => ("Jean-Luc Picard", "picard@enterprise.starfleet"),
        RIKER => ("William Riker", "riker@enterprise.starfleet"),
        TROI => ("Deanna Troi", "troi@enterprise.starfleet"),
        DATA => ("Data", "data@enterprise.starfleet"),
        _ => ("Deleted User", ""),
    }
}

/// The OpenID userinfo answer for `user`, whose `sub` is their Chat id.
pub fn userinfo(user: &str) -> Value {
    let (name, email) = person(user);
    let (given, family) = name.split_once(' ').unwrap_or((name, ""));
    json!({"sub": user.trim_start_matches("users/"), "name": name, "given_name": given,
           "family_name": family, "picture": "https://lh3.googleusercontent.com/a/x=s96-c",
           "email": email, "email_verified": true, "hd": "enterprise.starfleet"})
}

pub fn sender(user: &str) -> Value {
    json!({"name": user, "displayName": person(user).0, "type": "HUMAN",
           "avatarUrl": format!("https://lh3.googleusercontent.com/a/{}", user.len())})
}

pub fn member(space: &str, user: &str) -> Value {
    let (name, email) = person(user);
    let id = user.trim_start_matches("users/");
    json!({"name": format!("{space}/members/{id}"), "state": "JOINED",
           "member": {"name": user, "displayName": name, "email": email, "type": "HUMAN",
                      "domainId": "enterprise", "avatarUrl": "https://lh3.googleusercontent.com/a/x"},
           "createTime": stamp(at(0)), "role": "ROLE_MEMBER", "affiliation": "MEMBER"})
}

pub fn message_name(space: &str, minute: u64) -> String {
    format!("{space}/messages/m{minute}.m{minute}")
}

pub fn message(space: &str, minute: u64, user: &str, text: &str) -> Value {
    json!({"name": message_name(space, minute), "sender": sender(user),
           "createTime": stamp(at(minute)), "text": text, "formattedText": text,
           "argumentText": text, "thread": {"name": format!("{space}/threads/t{minute}")},
           "space": {"name": space}})
}

pub fn space(name: &str, shown: Option<&str>, newest: u64, members: usize) -> Value {
    let mut s = json!({"name": name, "spaceThreadingState": "THREADED_MESSAGES",
                       "spaceHistoryState": "HISTORY_ON", "lastActiveTime": stamp(newest),
                       "membershipCount": {"joinedDirectHumanUserCount": members}});
    match shown {
        Some(shown) => {
            s["displayName"] = json!(shown);
            s["type"] = json!("ROOM");
            s["spaceType"] = json!("SPACE");
        }
        None => {
            s["type"] = json!("DM");
            s["spaceType"] = json!("DIRECT_MESSAGE");
            s["singleUserBotDm"] = json!(false);
            s["spaceThreadingState"] = json!("UNTHREADED_MESSAGES");
        }
    }
    s
}

/// The change feed of `space` a run at `now` reads, after one at `last`.
pub fn feed(
    space: &str,
    last: &IsoOffsetTimestamp,
    now: &IsoOffsetTimestamp,
    happened: Vec<Value>,
) -> Value {
    json!({"space": space, "from": stamp(events::read_to(micros(last))),
           "to": stamp(events::read_to(micros(now))), "events": happened})
}

pub fn event(kind: &str, data: &str, body: Value) -> Value {
    json!({"name": "spaces/x/spaceEvents/e", "eventTime": stamp(at(0)),
           "eventType": format!("google.workspace.chat.{kind}"), (data): body})
}

pub struct World {
    pub value: Value,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl World {
    /// Picard's account. The bridge, a busy space with a thread and two
    /// files; a direct message with Riker; and Tasha Yar's direct
    /// message, her account deleted: her one message reads, from
    /// "Deleted User", and the space refuses everything else.
    pub fn before() -> Self {
        let mut bridge: Vec<Value> = (0..BRIDGE_MESSAGES as u64)
            .map(|n| message(BRIDGE, n, RIKER, &format!("Log entry {n}.")))
            .collect();
        let thread = bridge[THREAD_START as usize]["thread"].clone();
        for reply in REPLIES {
            let m = &mut bridge[reply as usize];
            m["sender"] = sender(TROI);
            m["thread"] = thread.clone();
            m["threadReply"] = json!(true);
        }
        bridge[UPLOAD as usize]["attachment"] = json!([{
            "name": format!("{}/attachments/a1", message_name(BRIDGE, UPLOAD)),
            "contentName": "log.txt", "contentType": "text/plain",
            "attachmentDataRef": {"resourceName": LOG_FILE},
            "thumbnailUri": "https://chat.google.com/api/get_attachment_url?x=1",
            "downloadUri": "https://chat.google.com/api/get_attachment_url?x=2",
            "source": "UPLOADED_CONTENT"}]);
        bridge[DRIVE_LINK as usize]["attachment"] = json!([{
            "name": format!("{}/attachments/a2", message_name(BRIDGE, DRIVE_LINK)),
            "contentName": "Warp core schematics", "contentType": "application/vnd.google-apps.document",
            "driveDataRef": {"driveFileId": "1WarpCoreSchematics"}, "source": "DRIVE_FILE"}]);
        let value = json!({
            "account": userinfo(PICARD),
            "spaces": [
                space(BRIDGE, Some("Bridge Officers"), at(BRIDGE_MESSAGES as u64 - 1), 3),
                space(RIKER_DM, None, at(301), 2),
                {"name": YAR_DM, "type": "DM", "spaceType": "DIRECT_MESSAGE",
                 "singleUserBotDm": false, "spaceThreadingState": "UNTHREADED_MESSAGES",
                 "spaceHistoryState": "HISTORY_ON", "lastActiveTime": stamp(at(500)),
                 "membershipCount": {}},
            ],
            "members": {
                (BRIDGE): [member(BRIDGE, PICARD), member(BRIDGE, RIKER), member(BRIDGE, TROI)],
                (RIKER_DM): [member(RIKER_DM, PICARD), member(RIKER_DM, RIKER)],
            },
            "messages": {
                (BRIDGE): bridge,
                (RIKER_DM): [
                    message(RIKER_DM, 300, RIKER, "Poker tonight?"),
                    message(RIKER_DM, 301, PICARD, "I'll be there."),
                ],
                (YAR_DM): [message(YAR_DM, 500, YAR, "Security drill at 0800, Captain.")],
            },
            "refused": [YAR_DM],
        });
        let files = [(LOG_FILE.to_string(), b"Stardate.".to_vec())].into();
        World { value, files }
    }

    /// A day later: one bridge message edited, one deleted, one new, a
    /// reaction on another, and Data joins; the direct messages quiet.
    /// The feeds are the ones a run at [`later`] reads after one at
    /// [`now`].
    pub fn after() -> Self {
        let mut w = Self::before();
        let newest = 31 * 24 * 60 + 720;
        let bridge = w.value["messages"][BRIDGE].as_array_mut().unwrap();
        bridge[220]["text"] = json!("Log entry 220, corrected.");
        bridge[220]["lastUpdateTime"] = json!(stamp(at(newest - 1)));
        bridge[10]["emojiReactionSummaries"] =
            json!([{"emoji": {"unicode": "🖖"}, "reactionCount": 2}]);
        let edited = bridge[220].clone();
        let reacted = bridge[10].clone();
        let deleted = bridge.remove(225);
        let new = message(BRIDGE, newest, TROI, "I sense something.");
        bridge.push(new.clone());
        w.value["spaces"][0]["lastActiveTime"] = json!(stamp(at(newest)));
        w.value["members"][BRIDGE]
            .as_array_mut()
            .unwrap()
            .push(member(BRIDGE, DATA));
        let reaction = json!({"name": format!("{}/reactions/r1", reacted["name"].as_str().unwrap()),
                              "user": {"name": TROI, "type": "HUMAN"}, "emoji": {"unicode": "🖖"}});
        let happened = vec![
            event(
                "message.v1.updated",
                "messageUpdatedEventData",
                json!({"message": edited}),
            ),
            event(
                "message.v1.deleted",
                "messageDeletedEventData",
                json!({"message": {"name": deleted["name"], "createTime": deleted["createTime"]}}),
            ),
            event(
                "message.v1.created",
                "messageCreatedEventData",
                json!({"message": new}),
            ),
            event(
                "reaction.v1.created",
                "reactionCreatedEventData",
                json!({"reaction": reaction}),
            ),
            event(
                "membership.v1.created",
                "membershipCreatedEventData",
                json!({"membership": member(BRIDGE, DATA)}),
            ),
        ];
        w.value["feeds"] = json!([
            feed(BRIDGE, &now(), &later(), happened),
            feed(RIKER_DM, &now(), &later(), vec![]),
            feed(YAR_DM, &now(), &later(), vec![]),
        ]);
        w
    }

    pub fn tape(&self, root: &Path, name: &str) -> PathBuf {
        let out = root.join(name);
        write_world(&self.value, &self.files, &out).unwrap();
        out
    }
}
