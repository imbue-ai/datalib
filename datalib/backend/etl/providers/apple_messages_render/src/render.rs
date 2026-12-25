//! What a row of `chat.db` reads as: a message, a tapback, a chat.

use anyhow::Result;
use datalib_etl_chat_common::render::{RenderProfile, ENTITY_KIND_CONVERSATION};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedReaction, Recipient, UpstreamRef,
};
use datalib_etl_organize::Row;
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_handle::Handle;
use datalib_id::{IdNamespace, Identity, Minter};
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;
use datalib_time::RecordStampPrecision;

use crate::raw::{GroupEvent, Message, Tapback};
use crate::typedstream::attributed_body_text;

/// 13: each message is built on its own.
pub const RENDER_VERSION: u32 = 13;

/// What this source keeps of a record's stamp, which every id minted from
/// it carries.
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_MESSAGE: &str = "message";
pub const KIND_REACTION: &str = "reaction";

/// 2001-01-01T00:00:00Z, which Apple counts from.
const APPLE_EPOCH_MS: i64 = 978_307_200_000;

const IDS: Minter = Minter::new(IdNamespace::AppleMessages, STAMP_PRECISION);

pub fn chat_id(source_id: &str, guid: &str) -> Identity {
    IDS.mint(source_id, ENTITY_KIND_CONVERSATION, guid.to_string(), None)
}

pub fn message_id(source_id: &str, m: &Message) -> Identity {
    let sent = apple_date_ms(m.date);
    IDS.mint(source_id, KIND_MESSAGE, m.guid.clone(), sent)
}

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: STAMP_PRECISION,
        provider: Provider::AppleMessages,
        source_label: "Messages".to_string(),
        chat_kind: crate::kinds::MESSAGES_CHAT,
        message_kind: crate::kinds::MESSAGES_MESSAGE,
        reaction_kind: crate::kinds::MESSAGES_TAPBACK,
        chat_entity_kind: ENTITY_KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// Who a row is from, named by their number or address: Messages keeps no
/// other name.
pub enum Who {
    Account,
    Handle(String),
    Unknown,
}

impl Who {
    fn author(&self) -> (Option<Handle>, String, AuthorKind) {
        match self {
            Who::Account => (None, "Me".to_string(), AuthorKind::Account),
            Who::Handle(id) => (handle_of(id), id.clone(), AuthorKind::Named),
            Who::Unknown => (None, "?".to_string(), AuthorKind::Unknown),
        }
    }

    fn actor(&self) -> Inline {
        match self {
            Who::Account => blocks::text("You"),
            Who::Handle(id) => blocks::person(id, handle_of(id).as_ref()),
            Who::Unknown => blocks::text("Someone"),
        }
    }
}

/// `m` as `who` sent it. `other` is whoever a group event was done to.
pub fn item(
    source_id: &str,
    m: &Message,
    who: &Who,
    other: Option<&str>,
    attachments: Vec<NormalizedAttachment>,
) -> NormalizedChatItem {
    let (author_handle, author_display, author_kind) = who.author();
    let mut problems = Vec::new();
    let said = body_text(m.text.as_deref(), m.body.as_deref(), &mut problems);
    let (kind, text) = match &m.event {
        Some(event) => {
            let line = group_event(event, who.actor(), other);
            (ItemKind::System, vec![Block::Para(line)])
        }
        None => {
            let kind = match attachments.is_empty() {
                true => ItemKind::Text,
                false => ItemKind::Attachment,
            };
            (kind, said.map(|t| typed(&t)).unwrap_or_default())
        }
    };
    NormalizedChatItem {
        author_handle,
        author_display,
        author_kind,
        text,
        kind,
        attachments,
        mentions: other.and_then(handle_of).into_iter().collect(),
        recipients: Vec::from_iter((!m.from_me).then(Recipient::the_account)),
        unread: m.unread,
        problems,
        ..NormalizedChatItem::new(message_id(source_id, m), apple_date_ms(m.date))
    }
}

/// A row of `attachment`: a file named and not copied.
pub fn attachment(row: &Row) -> Result<NormalizedAttachment> {
    let own = |column| row.get(column).map(String::from);
    let path = own("filename");
    let base = path.as_deref().and_then(|p| p.rsplit('/').next());
    let size = row.get("total_bytes").map(str::parse).transpose()?;
    Ok(NormalizedAttachment {
        href: None,
        file_name: own("transfer_name").or_else(|| base.map(String::from)),
        mime_type: own("mime_type"),
        byte_len: size.filter(|n| *n > 0),
        source_url: path,
        ref_id: None,
        key: None,
    })
}

/// The tapback `m` is, from `who`.
pub fn reaction(source_id: &str, m: &Message, tapback: &Tapback, who: &Who) -> NormalizedReaction {
    let (reactor_handle, reactor_display, reactor_kind) = who.author();
    let sent = apple_date_ms(m.date);
    let id = IDS.mint(source_id, KIND_REACTION, m.guid.clone(), sent);
    NormalizedReaction {
        count: 1,
        reaction_uuid: id.uuid,
        reactor_handle,
        reactor_kind,
        reactor_display,
        emoji: tapback_emoji(tapback.kind, tapback.emoji.as_deref()),
        image: None,
        date_ms: sent,
        source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
    }
}

/// The tapbacks a message still has once each of `said`, in the order they
/// were sent, was put on it or, where `true`, taken back.
pub fn still_on(said: Vec<(bool, NormalizedReaction)>) -> Vec<NormalizedReaction> {
    let mut on: Vec<NormalizedReaction> = Vec::new();
    for (withdrawn, said) in said {
        let same = |r: &NormalizedReaction| {
            r.reactor_display == said.reactor_display && r.emoji == said.emoji
        };
        match (withdrawn, on.iter().rposition(same)) {
            (false, _) => on.push(said),
            (true, Some(at)) => drop(on.remove(at)),
            (true, None) => {}
        }
    }
    on
}

/// The chat of a `chat` row with `members` in it.
pub fn chat(source_id: &str, guid: &str, row: &Row, members: Vec<String>) -> NormalizedChat {
    let title = row.get("display_name").filter(|s| !s.trim().is_empty());
    let display = match title {
        Some(title) => title.to_string(),
        None if !members.is_empty() => members.join(", "),
        None => row.get("chat_identifier").unwrap_or(guid).to_string(),
    };
    let named = |id: String| NamedPerson {
        handle: handle_of(&id),
        shown: id,
    };
    let named_after = match title {
        Some(_) => Vec::new(),
        None => members.into_iter().map(named).collect(),
    };
    NormalizedChat {
        named_after,
        account_handles: account_handles(row.get("account_login")),
        ..NormalizedChat::new(chat_id(source_id, guid), display)
    }
}

/// The handles the account holding a chat goes by: `me:self`, which its
/// own messages are written under, and the address or number its
/// `account_login` names (`E:` or `P:` before it). None for a login of
/// another shape.
fn account_handles(login: Option<&str>) -> Vec<Handle> {
    let own = login.and_then(|l| match l.split_once(':') {
        Some(("E" | "e", address)) => Handle::email(address),
        Some(("P" | "p", number)) => Handle::phone(number),
        _ => None,
    });
    match own {
        Some(handle) => vec![Handle::me(), handle],
        None => Vec::new(),
    }
}

/// `message.date`: nanoseconds since 2001 in any database written this
/// decade, seconds in one older than that. A zero is "no date".
pub fn apple_date_ms(date: Option<i64>) -> Option<i64> {
    let v = date.filter(|d| *d != 0)?;
    let ms = if v.abs() < 100_000_000_000 {
        v * 1000
    } else {
        v / 1_000_000
    };
    Some(ms + APPLE_EPOCH_MS)
}

/// The body: `text` where the row still has one, else the string inside
/// `attributedBody`. An attachment's placeholder character is not text.
fn body_text(
    text: Option<&str>,
    body: Option<&[u8]>,
    problems: &mut Vec<Problem>,
) -> Option<String> {
    let raw = match text.filter(|t| !t.is_empty()) {
        Some(t) => t.to_string(),
        None => {
            let body = body?;
            attributed_body_text(body).or_else(|| {
                problems.push(Problem::field(
                    "attributedBody",
                    Reason::CoercionFailed,
                    &format!("{} bytes, not a typedstream archive", body.len()),
                ));
                None
            })?
        }
    };
    let cleaned = raw.replace('\u{fffc}', "").trim().to_string();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn tapback_emoji(kind: i64, custom: Option<&str>) -> String {
    match kind {
        0 => "❤️",
        1 => "👍",
        2 => "👎",
        3 => "😂",
        4 => "‼️",
        5 => "❓",
        _ => return custom.unwrap_or("?").to_string(),
    }
    .to_string()
}

/// A Messages handle is a phone number or an Apple ID's address.
fn handle_of(id: &str) -> Option<Handle> {
    Handle::phone(id).or_else(|| Handle::email(id))
}

/// `actor` did it, to `other` where it was done to someone.
fn group_event(event: &GroupEvent, actor: Inline, other: Option<&str>) -> Vec<Inline> {
    let other = other.map_or_else(
        || blocks::text("someone"),
        |id| blocks::person(id, handle_of(id).as_ref()),
    );
    let plain = |did: &str| vec![blocks::text(did)];
    let did = match (event.item_type, event.action) {
        (1, 0) => vec![
            blocks::text(" added "),
            other,
            blocks::text(" to the group"),
        ],
        (1, 1) => vec![
            blocks::text(" removed "),
            other,
            blocks::text(" from the group"),
        ],
        (2, _) => {
            let title = event.title.as_deref().unwrap_or_default();
            plain(&format!(" named the group “{title}”"))
        }
        (3, _) => plain(" left the group"),
        (other, _) => return plain(&format!("Messages event (item_type {other})")),
    };
    std::iter::once(actor).chain(did).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_apple_epoch_in_nanoseconds_or_seconds() {
        // 2026-04-05T09:15:00Z, as a modern row and as a pre-2011 one.
        assert_eq!(
            apple_date_ms(Some(797_073_300_000_000_000)),
            Some(1_775_380_500_000)
        );
        assert_eq!(apple_date_ms(Some(797_073_300)), Some(1_775_380_500_000));
        assert_eq!(apple_date_ms(Some(0)), None);
        assert_eq!(apple_date_ms(None), None);
    }

    #[test]
    fn a_group_event_names_who_did_it_and_to_whom() {
        let worf = || blocks::person("+12025550102", handle_of("+12025550102").as_ref());
        let drawn = |item_type, action, other| {
            let event = GroupEvent {
                item_type,
                action,
                title: None,
                other: None,
            };
            let line = group_event(&event, worf(), other);
            blocks::draw(&[Block::Para(line)]).trim_end().to_string()
        };
        let chip = "[+12025550102](tel:+12025550102 \"+12025550102\")";
        assert_eq!(drawn(3, 0, None), format!("{chip} left the group"));
        assert_eq!(
            drawn(1, 0, Some("q@continuum.test")),
            format!(
                "{chip} added [q@continuum.test](mailto:q@continuum.test \"q@continuum.test\") \
                 to the group"
            )
        );
        assert_eq!(
            drawn(1, 1, None),
            format!("{chip} removed someone from the group")
        );
    }

    #[test]
    fn the_account_login_names_the_account() {
        let names = |login| -> Vec<String> {
            account_handles(login)
                .iter()
                .map(|h| h.as_str().to_string())
                .collect()
        };
        assert_eq!(
            names(Some("E:picard@enterprise.example")),
            ["me:self", "email:picard@enterprise.example"]
        );
        assert_eq!(
            names(Some("P:+12025550101")),
            ["me:self", "tel:+12025550101"]
        );
        assert!(names(Some("picard")).is_empty());
        assert!(names(None).is_empty());
    }

    #[test]
    fn a_tapback_is_one_of_six_or_an_emoji_of_its_own() {
        assert_eq!(tapback_emoji(0, None), "❤️");
        assert_eq!(tapback_emoji(6, Some("🖖")), "🖖");
    }

    #[test]
    fn a_placeholder_only_body_is_no_text() {
        let mut problems = Vec::new();
        assert_eq!(body_text(Some("\u{fffc}"), None, &mut problems), None);
        assert_eq!(
            body_text(Some(" hi "), None, &mut problems).as_deref(),
            Some("hi")
        );
        assert_eq!(body_text(None, None, &mut problems), None);
        assert_eq!(problems, vec![], "none of these lost anything");
    }

    /// A body that cannot be decoded is a problem on its message, not only
    /// a log line. Its size is reported, not its bytes.
    #[test]
    fn a_body_that_cannot_be_decoded_is_a_problem_on_its_message() {
        let mut problems = Vec::new();
        assert_eq!(
            body_text(None, Some(b"not an archive"), &mut problems),
            None
        );
        assert_eq!(
            problems,
            vec![Problem::field(
                "attributedBody",
                Reason::CoercionFailed,
                "14 bytes, not a typedstream archive",
            )]
        );
    }
}
