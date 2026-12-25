//! How a text, a call and a conversation read, each from what its own
//! rows say.

use anyhow::Result;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    Recipient, RecipientRole,
};
use datalib_etl_chat_common::FileKey;
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_etl_sms_backup_restore::ingest::schema_raw::SmsAttachmentRow;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 13;

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::SmsBackupRestore,
        // Drives the grid "Source" column; keep
        // it short so it reads cleanly next to the SMS icon.
        source_label: "SMS".to_string(),
        chat_kind: crate::kinds::SMS_CONVERSATION,
        message_kind: crate::kinds::SMS_MESSAGE,
        reaction_kind: crate::kinds::SMS_REACTION,
        chat_entity_kind: ids::KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// What one text or call says of the conversation it is in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Says {
    /// The number the conversation is keyed by; a group's members' run
    /// together.
    pub conversation: String,
    /// What the phone called the other side: a contact's name or a number.
    pub shown: String,
    /// A group's numbers; none where one person is on the other end.
    pub members: Vec<String>,
    /// The number the account sent it from.
    pub sent_from: Option<String>,
}

impl Says {
    pub fn of(conversation: &str, v: &Value) -> Self {
        let members = numbers(v);
        let members = if members.len() > 1 { members } else { vec![] };
        let from = mms_sender(v).filter(|_| is_me(v));
        Says {
            conversation: conversation.to_string(),
            shown: str_of(v, "conversation_display").unwrap_or("").to_string(),
            members: members.into_iter().map(String::from).collect(),
            sent_from: from.map(|h| h.value().to_string()),
        }
    }

    pub fn to_text(&self) -> String {
        serde_json::json!([self.conversation, self.shown, self.members, self.sent_from]).to_string()
    }

    pub fn parse(text: &str) -> Result<Self> {
        let (conversation, shown, members, sent_from) = serde_json::from_str(text)?;
        Ok(Says {
            conversation,
            shown,
            members,
            sent_from,
        })
    }

    /// Whether the phone shows a contact's name rather than a number.
    fn names_someone(&self) -> bool {
        let first = self.shown.chars().next();
        first.is_some_and(|c| c != '+' && !c.is_ascii_digit())
    }
}

/// The conversation keyed `key`, by all its texts and calls say of it.
pub fn conversation(source_id: &str, key: &str, said: &[Says]) -> NormalizedChat {
    let id = ids::conversation(source_id, key);
    let named = said.iter().find(|s| s.names_someone());
    let shown = named.or_else(|| said.iter().find(|s| !s.shown.is_empty()));
    let display = shown.map_or(id.natural_key.clone(), |s| s.shown.clone());
    let group = said.iter().map(|s| &s.members).find(|m| !m.is_empty());
    // A text conversation has no title: it is named after whoever is on
    // the other end, by number where its key is one.
    let person = |shown: &str, number: &str| NamedPerson {
        shown: shown.to_string(),
        handle: Handle::phone(number),
    };
    let (display, named_after) = match group {
        None => {
            let other = person(&display, key);
            (display, vec![other])
        }
        // A group no contact names shows as its key, which runs its
        // members' numbers together.
        Some(members) if display == key => {
            let each = members.iter().map(|n| person(n, n)).collect();
            (members.join(", "), each)
        }
        // A group's key is no one's number, whatever its digits.
        Some(_) => {
            let shown = display.clone();
            let handle = None;
            (display, vec![NamedPerson { shown, handle }])
        }
    };
    NormalizedChat {
        named_after,
        account_handles: account(said),
        ..NormalizedChat::new(id, display)
    }
}

/// The account, by the numbers it sent an MMS from.
fn account(said: &[Says]) -> Vec<Handle> {
    let mut numbers: Vec<&str> = said.iter().filter_map(|s| s.sent_from.as_deref()).collect();
    numbers.sort_unstable();
    numbers.dedup();
    let mut numbers = numbers.into_iter().filter_map(Handle::phone).peekable();
    match numbers.peek() {
        None => Vec::new(),
        Some(_) => std::iter::once(Handle::me()).chain(numbers).collect(),
    }
}

fn str_of<'v>(v: &'v Value, field: &str) -> Option<&'v str> {
    v.get(field).and_then(Value::as_str)
}

fn is_me(v: &Value) -> bool {
    v.get("is_me").and_then(Value::as_bool).unwrap_or(false)
}

/// Missing or non-numeric is "we don't know when", not the epoch.
fn date_ms(v: &Value) -> Option<i64> {
    v.get("date").and_then(Value::as_i64)
}

fn attachment_refs(v: &Value) -> impl Iterator<Item = &str> {
    let refs = v.get("attachments").and_then(Value::as_array);
    refs.into_iter().flatten().filter_map(Value::as_str)
}

/// An MMS `<addr>`'s `type` for its sender (the PDU's `From` header).
const PDU_FROM: i64 = 137;

/// The number an MMS records as its sender. Android's
/// `insert-address-token` names no one.
fn mms_sender(v: &Value) -> Option<Handle> {
    let addrs = v.get("addrs").and_then(Value::as_array)?;
    let from = addrs
        .iter()
        .find(|a| a.get("type").and_then(Value::as_i64) == Some(PDU_FROM))?;
    Handle::phone(from.get("address")?.as_str()?)
}

pub fn call(source_id: &str, row_id: &str, v: &Value) -> NormalizedChatItem {
    let date_ms = date_ms(v);
    let display = str_of(v, "conversation_display").unwrap_or("Unknown");
    let call_type = str_of(v, "call_type").unwrap_or("call");
    let duration = v.get("duration").and_then(Value::as_i64).unwrap_or(0);
    let handle = Handle::phone(str_of(v, "number").unwrap_or(""));
    let line = call_line(call_type, duration, display, handle.as_ref());
    NormalizedChatItem {
        author_handle: handle,
        author_kind: AuthorKind::Named,
        author_display: display.to_string(),
        text: vec![Block::Para(line)],
        kind: ItemKind::System,
        ..NormalizedChatItem::new(ids::call(source_id, row_id, date_ms), date_ms)
    }
}

/// A text or a multimedia message.
pub fn message(source_id: &str, row_id: &str, v: &Value, unread: bool) -> NormalizedChatItem {
    let date_ms = date_ms(v);
    let is_me = is_me(v);
    let display = str_of(v, "conversation_display").unwrap_or("Unknown");
    let sent_from = mms_sender(v);
    let address = str_of(v, "address").unwrap_or("");
    let (author_handle, author_display) = match (is_me, Handle::phone(address), sent_from) {
        (true, _, sent_from) => (sent_from, "Me".to_string()),
        (false, Some(theirs), _) => (Some(theirs), display.to_string()),
        // A group MMS joins its numbers with `~`, which is no number;
        // its `addrs` say which one sent it.
        (false, None, Some(sender)) => {
            let shown = sender.value().to_string();
            (Some(sender), shown)
        }
        (false, None, None) => (None, display.to_string()),
    };
    // SMS body lives in `body`; MMS body in `text`.
    let text = str_of(v, "body").or_else(|| str_of(v, "text"));
    let attachments: Vec<_> = attachment_refs(v).map(attachment).collect();
    NormalizedChatItem {
        author_handle,
        author_kind: match is_me {
            true => AuthorKind::Account,
            false => AuthorKind::Named,
        },
        author_display,
        text: text.map(typed).unwrap_or_default(),
        kind: match attachments.is_empty() {
            true => ItemKind::Text,
            false => ItemKind::Attachment,
        },
        attachments,
        unread: unread && !is_me,
        recipients: match is_me {
            true => sent_to(v, display),
            false => vec![Recipient::the_account()],
        },
        ..NormalizedChatItem::new(ids::message(source_id, row_id, date_ms), date_ms)
    }
}

fn attachment(ref_name: &str) -> NormalizedAttachment {
    let base = ref_name.rsplit_once('/').map_or(ref_name, |(_, n)| n);
    NormalizedAttachment {
        mime_type: mime_for(base),
        file_name: Some(base.to_string()),
        href: None,
        byte_len: None,
        source_url: None,
        key: Some(FileKey::of::<SmsAttachmentRow>(ref_name)),
        ref_id: Some(ref_name.to_string()),
    }
}

/// The other side's numbers: a group MMS joins its members' with `~`.
fn numbers(v: &Value) -> Vec<&str> {
    let address = str_of(v, "address").unwrap_or("");
    address
        .split('~')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect()
}

/// Whom a text the account sent went to: the thread's other side, by
/// number. Drawn on no message, since the conversation already says who.
fn sent_to(v: &Value, display: &str) -> Vec<Recipient> {
    let numbers = numbers(v);
    // A group's contact name is its members' together, so each number
    // shows as itself.
    let shown = |number: &str| if numbers.len() == 1 { display } else { number }.to_string();
    numbers
        .iter()
        .map(|number| Recipient {
            role: RecipientRole::To,
            display: shown(number),
            handle: Handle::phone(number),
            drawn: false,
        })
        .collect()
}

/// `Outgoing call — Worf (0:42)`, the other side a chip where their number
/// is a handle.
fn call_line(
    call_type: &str,
    duration_s: i64,
    display: &str,
    handle: Option<&Handle>,
) -> Vec<Inline> {
    let label = match call_type {
        "incoming" => "Incoming call",
        "outgoing" => "Outgoing call",
        "missed" => "Missed call",
        "voicemail" => "Voicemail",
        "rejected" => "Rejected call",
        "blocked" => "Blocked call",
        _ => "Call",
    };
    let mut line = vec![
        blocks::text(format!("{label} — ")),
        blocks::person(display, handle),
    ];
    if duration_s > 0 {
        line.push(blocks::text(format!(" ({})", fmt_duration(duration_s))));
    }
    line
}

fn fmt_duration(s: i64) -> String {
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

fn mime_for(name: &str) -> Option<String> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    let ct = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "mp3" => "audio/mpeg",
        "amr" => "audio/amr",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/x-wav",
        "3gp" | "3gpp" => "video/3gpp",
        "mp4" => "video/mp4",
        "vcf" => "text/vcard",
        _ => return None,
    };
    Some(ct.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::stamp_of;
    use serde_json::json;

    const AT: i64 = 1778277198761;

    fn text(row: Value) -> NormalizedChatItem {
        message("sms", "m1", &row, false)
    }

    fn handle_of(item: &NormalizedChatItem) -> Option<&str> {
        item.author_handle.as_ref().map(|h| h.as_str())
    }

    fn conversation_of(key: &str, rows: &[Value]) -> NormalizedChat {
        let said: Vec<Says> = rows.iter().map(|v| Says::of(key, v)).collect();
        for says in &said {
            assert_eq!(&Says::parse(&says.to_text()).unwrap(), says);
        }
        conversation("sms", key, &said)
    }

    /// A row with no usable `date` must carry no timestamp, not the epoch.
    #[test]
    fn undated_row_has_no_timestamp() {
        for date in [Value::Null, json!("not-a-number")] {
            let item = text(json!({"date": date, "is_me": false, "body": "When?"}));
            assert_eq!(item.date_ms, None);
            assert_eq!(stamp_of(&item.message_uuid), None);
        }
    }

    /// Only a message someone else sent can be unread: a flag on the
    /// account's own is not its reading.
    #[test]
    fn a_message_the_account_sent_is_never_unread() {
        let unread = |is_me: bool| {
            let row = json!({"date": AT, "is_me": is_me, "body": "Report"});
            message("sms", "m1", &row, true).unread
        };
        assert!(unread(false));
        assert!(!unread(true));
    }

    /// An incoming text names its sender's number as a `tel:` handle, so
    /// a contact linked in WhatsApp or Messages reaches it too. Mine and
    /// a group MMS name nobody; a number without its country code is a
    /// handle that says so.
    #[test]
    fn an_incoming_message_carries_its_senders_number() {
        let by = |address: &str, is_me: bool| {
            let item = text(json!({"date": AT, "is_me": is_me, "address": address, "body": "x"}));
            handle_of(&item).map(String::from)
        };
        assert_eq!(
            by("+1 (555) 012-3456", false).as_deref(),
            Some("tel:+15550123456")
        );
        assert_eq!(by("+15550123456", true), None);
        assert_eq!(
            by("5550123456", false).as_deref(),
            Some("tel_local:5550123456")
        );
        assert_eq!(by("+15550123456~+15550109876", false), None);
    }

    /// The account is every number it sent an MMS from, tied to its "Me";
    /// a received MMS's sender is the other side, and the
    /// `insert-address-token` Android writes for the phone names no one.
    #[test]
    fn the_numbers_the_account_sent_from_are_its_own() {
        let mms = |is_me: bool, from: &str| {
            json!({"is_me": is_me, "address": "+12025550101",
                   "addrs": [{"address": from, "type": 137},
                             {"address": "+12025550101", "type": 151}]})
        };
        let rows = [
            mms(true, "+12025550100"),
            mms(true, "+1 (202) 555-0198"),
            mms(true, "+12025550100"),
            mms(true, "insert-address-token"),
            mms(false, "+12025550101"),
        ];
        let account = |rows: &[Value]| -> Vec<String> {
            let chat = conversation_of("+12025550101", rows);
            let handles = chat.account_handles.iter();
            handles.map(|h| h.as_str().to_string()).collect()
        };
        assert_eq!(
            account(&rows),
            ["me:self", "tel:+12025550100", "tel:+12025550198"]
        );
        assert!(account(&rows[3..]).is_empty(), "a token and a received MMS");
    }

    /// `from:<number>` means sent from that number: an MMS is by the
    /// sender its `addrs` name, the account's own still shown as "Me", and
    /// a group MMS by the one member who sent it. A plain text records no
    /// sender number, so the account's is by no number.
    #[test]
    fn an_mms_is_by_the_number_it_was_sent_from() {
        let mms = |address: &str, is_me: bool, from: &str| {
            text(
                json!({"conversation_display": "Away team", "date": AT, "is_me": is_me,
                        "address": address, "text": "x", "addrs": [{"address": from, "type": 137}]}),
            )
        };
        let plain = json!({"conversation_display": "Geordi La Forge", "date": AT, "is_me": true,
                           "address": "+12025550104", "body": "text"});
        let of = |item: NormalizedChatItem| {
            let handle = handle_of(&item).map(String::from);
            (handle, item.author_display, item.author_kind)
        };
        let by = |handle: Option<&str>, shown: &str, kind| {
            (handle.map(String::from), shown.to_string(), kind)
        };
        assert_eq!(
            of(mms("+12025550104", true, "+12025550100")),
            by(Some("tel:+12025550100"), "Me", AuthorKind::Account)
        );
        assert_eq!(
            of(mms("+12025550104", true, "insert-address-token")),
            by(None, "Me", AuthorKind::Account)
        );
        assert_eq!(
            of(mms("+12025550104~+12025550105", false, "+12025550105")),
            by(Some("tel:+12025550105"), "+12025550105", AuthorKind::Named)
        );
        assert_eq!(of(text(plain)), by(None, "Me", AuthorKind::Account));
    }

    /// A text the account sent is addressed to the thread's other side,
    /// so a thread only the account wrote in still names them. The
    /// conversation already says who, so no To line is drawn.
    #[test]
    fn a_sent_text_is_addressed_to_the_threads_other_side() {
        let recipients = |address: &str, is_me: bool| -> Vec<(String, Option<String>, bool)> {
            let item = text(
                json!({"conversation_display": "Geordi La Forge", "date": AT,
                                   "is_me": is_me, "address": address, "body": "x"}),
            );
            let each = item.recipients.into_iter().map(|r| {
                assert_eq!(r.role, RecipientRole::To);
                (r.display, r.handle.map(|h| h.as_str().to_string()), r.drawn)
            });
            each.collect()
        };
        let to =
            |display: &str, handle: &str| (display.to_string(), Some(handle.to_string()), false);
        assert_eq!(
            recipients("+1 (202) 555-0104", true),
            [to("Geordi La Forge", "tel:+12025550104")]
        );
        assert_eq!(recipients("+12025550104", false), [to("Me", "me:self")]);
        assert_eq!(
            recipients("2025550104", true),
            [to("Geordi La Forge", "tel_local:2025550104")]
        );
        assert_eq!(
            recipients("+12025550104~+12025550105", true),
            [
                to("+12025550104", "tel:+12025550104"),
                to("+12025550105", "tel:+12025550105"),
            ]
        );
    }

    #[test]
    fn mms_with_image_is_attachment_item() {
        let it = text(json!({"date": AT, "is_me": false, "text": "Happy Thurs",
                             "attachments": ["m1/image000001.gif"]}));
        assert_eq!(it.kind, ItemKind::Attachment);
        assert_eq!(it.text, typed("Happy Thurs"));
        let [file] = it.attachments.as_slice() else {
            panic!("{:?}", it.attachments)
        };
        assert_eq!(file.file_name.as_deref(), Some("image000001.gif"));
        assert_eq!(file.mime_type.as_deref(), Some("image/gif"));
        assert_eq!(file.ref_id.as_deref(), Some("m1/image000001.gif"));
    }

    fn call_to(number: &str, shown: &str, call_type: &str, duration: i64) -> Value {
        json!({"conversation_display": shown, "date": AT, "call_type": call_type,
               "number": number, "duration": duration})
    }

    /// The line a call is drawn as is the only place its page names the
    /// other side, so their chip is in it.
    #[test]
    fn a_calls_line_names_the_other_side_as_a_chip() {
        let drawn = |row: Value, handle: &str| {
            let it = call("sms", "c1", &row);
            assert_eq!(it.kind, ItemKind::System);
            assert_eq!(handle_of(&it), Some(handle));
            blocks::draw(&it.text).trim_end().to_string()
        };
        assert_eq!(
            drawn(
                call_to("+1 (202) 555-0103", "Deanna Troi", "outgoing", 240),
                "tel:+12025550103"
            ),
            "Outgoing call — [Deanna Troi](tel:+12025550103 \"Deanna Troi (+12025550103)\") (4:00)"
        );
        assert_eq!(
            drawn(
                call_to("+12025550103", "+12025550103", "missed", 0),
                "tel:+12025550103"
            ),
            "Missed call — [+12025550103](tel:+12025550103 \"+12025550103\")"
        );
        assert_eq!(
            drawn(
                call_to("2025550103", "2025550103", "outgoing", 0),
                "tel_local:2025550103"
            ),
            "Outgoing call — [2025550103](datalib:handle/tel_local/2025550103 \"2025550103\")",
        );
    }

    /// The conversation's name is the other side, by number: a chat's id
    /// is `sms:` before the number, which is no part of it. A name the
    /// phone knew wins over a number, whichever text says it.
    #[test]
    fn a_conversation_is_named_after_its_number() {
        let named = |number: &str| {
            let rows = [number, "Deanna Troi"].map(|shown| call_to(number, shown, "missed", 0));
            conversation_of(number, &rows).named_after
        };
        let handle = Handle::tel("+12025550103");
        assert!(handle.is_some());
        assert_eq!(
            named("+12025550103"),
            [NamedPerson {
                shown: "Deanna Troi".to_string(),
                handle
            }]
        );
        assert_eq!(
            named("2025550103")[0].handle,
            Handle::tel_local("2025550103")
        );
        assert_eq!(named("VERIZON")[0].handle, None);
    }

    /// A group no contact names was called by its members' digits run
    /// together, and by nobody.
    #[test]
    fn a_group_text_is_named_after_its_members() {
        let group = |key: &str, shown: &str, address: &str| {
            let row = json!({"conversation_display": shown, "is_me": true, "address": address});
            conversation_of(key, &[row])
        };
        let key = "+1202555010412025550105";
        let address = "+12025550104~+12025550105";
        let unnamed = group(key, key, address);
        assert_eq!(unnamed.display, "+12025550104, +12025550105");
        let handles: Vec<_> = unnamed
            .named_after
            .iter()
            .map(|p| p.handle.as_ref().map(|h| h.as_str()))
            .collect();
        assert_eq!(
            handles,
            [Some("tel:+12025550104"), Some("tel:+12025550105")]
        );
        assert_eq!(group(key, "Geordi, Data", address).display, "Geordi, Data");
        // Two seven-digit numbers run together read as one long number.
        let short = group("55501045550105", "Geordi, Data", "5550104~5550105");
        assert_eq!(short.named_after[0].handle, None);
    }

    #[test]
    fn a_calls_length_is_minutes_and_seconds() {
        assert_eq!(fmt_duration(42), "0:42");
        assert_eq!(fmt_duration(125), "2:05");
        assert_eq!(fmt_duration(3661), "1:01:01");
    }
}
