//! The raw store: one `(id, payload)` table per kind of Google Chat
//! object, the payload the object as the API sent it less what its
//! sidecar keeps. A space, a membership and a person are keyed by the
//! resource name Google gives them, the account by the name latchkey
//! gives it; a message by its space, when it was made and its own id, so a
//! space's messages are one range of the table in the order they were
//! sent.

use datalib_etl::account::AccountRow;
pub use datalib_etl::account::TABLE as ACCOUNT;
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl::raw_index::RawIndex;
use datalib_etl_macros::{CasEdgeRow, WirePayloadRow};
use datalib_etl_web::history_walk;
use datalib_sql::{sql_id, Sql};
use serde_json::{Map, Value};

pub const SPACES: &str = "spaces";
pub const MEMBERS: &str = "members";
pub const USERS: &str = "users";
pub const MESSAGES: &str = "messages";
pub const ATTACHMENTS: &str = "google_chat_attachments";

/// Every table with a bookkeeping sidecar.
pub const DATA_TABLES: &[&str] = &[ACCOUNT, SPACES, MEMBERS, USERS, MESSAGES, ATTACHMENTS];

/// `spaces`: every space the account is in, as last listed.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "spaces")]
pub struct SpaceRow {
    pub id_and_payload: WirePayload,
}

/// `members`: who is in a space, by their membership.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "members")]
pub struct MemberRow {
    pub id_and_payload: WirePayload,
    pub space: String,
    /// The member's `users/<id>`, which a message's sender names.
    pub user: Option<String>,
}

/// `users`: everyone a stored message names as its sender, as that
/// message showed them.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "users")]
pub struct UserRow {
    pub id_and_payload: WirePayload,
}

#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "messages")]
pub struct MessageRow {
    pub id_and_payload: WirePayload,
    pub space: String,
    /// `spaces/<id>/messages/<id>`, which an event names a message by.
    pub name: String,
}

/// `google_chat_attachments`: the edge from a message (`owner_id`, its
/// key) to each file a person uploaded to it (`name`, the file's
/// `attachmentDataRef.resourceName`); `blake3` null until the bytes are
/// held. A Drive file a message links
/// has no edge.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "google_chat_attachments")]
pub struct GoogleChatAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

pub const MEMBERS_BY_SPACE_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS members_by_space ON members(space)";
/// A person's memberships, which render finds their name and address by.
pub const MEMBERS_BY_USER_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS members_by_user ON members(user)";
/// A space's messages, which render reads a space at a time.
pub const MESSAGES_BY_SPACE_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS messages_by_space ON messages(space, id)";
pub const MESSAGES_BY_NAME_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS messages_by_name ON messages(name)";
/// The message that starts each thread, by the thread, for its replies to
/// find.
pub const MESSAGES_BY_THREAD_STARTED: RawIndex = RawIndex::new(
    "messages_by_thread_started",
    MESSAGES,
    "CASE WHEN {payload->$.threadReply} IS NOT 1 THEN {payload->$.thread.name} END",
);
/// The edges with no bytes, and no others: a page's are found by its
/// messages, and every one is a walk of what is owed alone.
pub const ATTACHMENTS_OWED_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS google_chat_attachments_owed \
     ON google_chat_attachments(owner_id) WHERE blake3 IS NULL";

/// `{space}#{createTime}#{message id}`, the time at a fixed width.
pub fn message_key(space: &str, created: u64, message_id: &str) -> String {
    format!("{space}#{}#{message_id}", history_walk::key(created))
}

/// The first key a message of `space` made at `created` or later can
/// have.
pub fn message_key_floor(space: &str, created: u64) -> String {
    format!("{space}#{}", history_walk::key(created))
}

/// The space, the time and the message's own id.
pub fn split_message_key(key: &str) -> Option<(&str, u64, &str)> {
    let mut parts = key.splitn(3, '#');
    let space = parts.next()?;
    let created = history_walk::from_key(parts.next()?)?;
    Some((space, created, parts.next()?))
}

/// The id Google gives a message: the last part of its name.
pub fn message_id(name: &str) -> Option<&str> {
    let (space, id) = name.split_once("/messages/")?;
    (space.starts_with("spaces/") && !id.is_empty() && !id.contains('/')).then_some(id)
}

/// The space a message, a membership or a reaction belongs to.
pub fn space_of(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("spaces/")?;
    let id = rest.split('/').next().filter(|id| !id.is_empty())?;
    Some(&name[..("spaces/".len() + id.len())])
}

/// The `coverage` scope of one space's messages, its spans over the
/// times they were made (`history_walk::key`).
pub fn history_scope(space: &str) -> String {
    format!("history:{space}")
}

/// The `coverage` scope of one space's change feed, its spans over the
/// times of what happened.
pub fn events_scope(space: &str) -> String {
    format!("events:{space}")
}

// What an object gives up to its sidecar.

fn split_by(payload: &Value, paths: &[Vec<&str>]) -> (Value, Option<Value>) {
    let paths: Vec<&[&str]> = paths.iter().map(Vec::as_slice).collect();
    dr::split_volatile(payload, &paths)
}

fn keys_but<'a>(object: &'a Value, keep: &[&str]) -> Vec<&'a str> {
    object
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .map(String::as_str)
        .filter(|k| !keep.contains(k))
        .collect()
}

/// A space's newest message and its count of members move with every
/// message sent and every person who joins; what the space is does not.
pub fn split_space(space: &Value) -> (Value, Option<Value>) {
    split_by(space, &[vec!["lastActiveTime"], vec!["membershipCount"]])
}

/// A picture's link is signed anew from one answer to the next.
pub fn split_member(member: &Value) -> (Value, Option<Value>) {
    split_by(member, &[vec!["member", "avatarUrl"]])
}

/// The fields of a person that say who they are.
const PERSON: &[&str] = &["name", "displayName", "type", "domainId", "isAnonymous"];

pub fn split_user(user: &Value) -> (Value, Option<Value>) {
    let paths: Vec<Vec<&str>> = keys_but(user, PERSON)
        .into_iter()
        .map(|k| vec![k])
        .collect();
    split_by(user, &paths)
}

/// What a message keeps of its sender; the sender is in `users`.
const NAMED: &[&str] = &["name", "type"];

/// A message keeps the name of who sent it, not their profile, which
/// Google fills in with the person's name of the moment; and not a file's
/// links, which Google may sign anew.
pub fn split_message(message: &Value) -> (Value, Option<Value>) {
    let mut paths: Vec<Vec<&str>> = message
        .get("sender")
        .map(|s| keys_but(s, NAMED))
        .into_iter()
        .flatten()
        .map(|k| vec!["sender", k])
        .collect();
    for field in ["thumbnailUri", "downloadUri"] {
        paths.push(vec!["attachment", "*", field]);
    }
    split_by(message, &paths)
}

pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "account: the latchkey account the download signs in as",
    apply: |conn| {
        Box::pin(async move {
            // Made here rather than by the open, which would clear the
            // store's cursors for a table that holds none of their rows.
            for ddl in [AccountRow::ddl(), dr::bookkeeping_ddl_for(ACCOUNT)] {
                // Audited: the derive's own DDL; nothing from upstream.
                Sql::dynamic(sql_id!("google_chat.migrate.create_account"), ddl)
                    .query()
                    .execute(&mut *conn)
                    .await?;
            }
            Ok(())
        })
    },
}];

pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = vec![
        AccountRow::ddl(),
        SpaceRow::ddl(),
        MemberRow::ddl(),
        MEMBERS_BY_SPACE_INDEX_DDL.to_string(),
        MEMBERS_BY_USER_INDEX_DDL.to_string(),
        UserRow::ddl(),
        MessageRow::ddl(),
        MESSAGES_BY_SPACE_INDEX_DDL.to_string(),
        MESSAGES_BY_THREAD_STARTED.create_sql(),
        MESSAGES_BY_NAME_INDEX_DDL.to_string(),
        datalib_etl_web::coverage::DDL.to_string(),
    ];
    out.extend(GoogleChatAttachmentRow::all_ddl());
    out.push(ATTACHMENTS_OWED_INDEX_DDL.to_string());
    out.extend(DATA_TABLES.iter().map(|t| dr::bookkeeping_ddl_for(t)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(display_name: &str, thumbnail: &str) -> Value {
        json!({
            "name": "spaces/AAAA/messages/m1.m1",
            "sender": {"name": "users/1701", "displayName": display_name, "type": "HUMAN",
                       "avatarUrl": "https://lh3.googleusercontent.com/a/x"},
            "createTime": "2364-03-21T17:03:12.345678Z",
            "text": "Make it so.",
            "attachment": [{"name": "spaces/AAAA/messages/m1.m1/attachments/a1",
                            "contentName": "warp.png", "contentType": "image/png",
                            "attachmentDataRef": {"resourceName": "r1"},
                            "thumbnailUri": thumbnail, "source": "UPLOADED_CONTENT"}],
        })
    }

    /// A person who changed their name, and a file whose thumbnail was
    /// signed again, leave the message as it was.
    #[test]
    fn a_profile_and_a_signature_do_not_move_a_message() {
        let (a, av) = split_message(&message("Jean-Luc Picard", "https://x/1"));
        let (b, bv) = split_message(&message("Captain Picard", "https://x/2"));
        assert_eq!(a, b);
        assert_ne!(av, bv, "what moved belongs in the sidecar, not dropped");
        assert_eq!(a["sender"], json!({"name": "users/1701", "type": "HUMAN"}));
        assert_eq!(a["attachment"][0]["contentName"], "warp.png");
        let whole = dr::overlay(&a, &av.unwrap());
        assert_eq!(whole["sender"]["displayName"], "Jean-Luc Picard");
    }

    #[test]
    fn a_new_message_does_not_move_its_space() {
        let at = |t: &str, n: i64| {
            json!({"name": "spaces/AAAA", "displayName": "Bridge Officers", "lastActiveTime": t,
                   "membershipCount": {"joinedDirectHumanUserCount": n}})
        };
        let (a, av) = split_space(&at("2364-01-01T00:00:00Z", 4));
        let (b, _) = split_space(&at("2364-01-02T00:00:00Z", 5));
        assert_eq!(a, b);
        assert_eq!(av.unwrap()["lastActiveTime"], "2364-01-01T00:00:00Z");
    }

    #[test]
    fn a_message_key_comes_apart_again() {
        let key = message_key("spaces/AAAA", 1_701, "m1.m1");
        assert_eq!(key, "spaces/AAAA#00000000000000001701#m1.m1");
        assert_eq!(
            split_message_key(&key),
            Some(("spaces/AAAA", 1_701, "m1.m1"))
        );
        assert!(message_key_floor("spaces/AAAA", 1_701) < key);
        assert!(message_key_floor("spaces/AAAA", 1_702) > key);
        assert_eq!(split_message_key("spaces/AAAA"), None);
    }

    #[test]
    fn a_name_says_its_space_and_its_message() {
        let name = "spaces/AAAA/messages/m1.m1";
        assert_eq!(message_id(name), Some("m1.m1"));
        assert_eq!(space_of(name), Some("spaces/AAAA"));
        assert_eq!(
            space_of("spaces/AAAA/messages/m1/reactions/r"),
            Some("spaces/AAAA")
        );
        assert_eq!(message_id("spaces/AAAA/messages/m1/reactions/r"), None);
        assert_eq!(space_of("users/1701"), None);
    }
}
