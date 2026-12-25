//! The raw rows a render reads, and what it takes from each.

use anyhow::Result;
use datalib_etl_organize::{json, text, value, Table};
use datalib_etl_signal::ingest::keys;
use datalib_etl_signal::ingest::schema_raw::CHAT_ITEMS_BY_SENT;
use datalib_handle::Handle;
use datalib_signal_backup::backup;
use serde_json::Value;

pub static RECIPIENTS: Table = Table {
    name: "recipients",
    key: "id",
    columns: &[text("display_name"), text("phone"), json("payload")],
};
pub static CHATS: Table = Table {
    name: "chats",
    key: "id",
    columns: &[text("recipient_id")],
};
pub static CHAT_ITEMS: Table = Table {
    name: "chat_items",
    key: "id",
    columns: &[
        text("chat_id"),
        text("author_id"),
        text("date_sent"),
        value("sent", &CHAT_ITEMS_BY_SENT),
        json("payload"),
    ],
};
/// Which blob each attachment slot of a message is.
pub static ATTACHMENTS: Table = Table {
    name: "chat_item_attachments",
    key: "id",
    columns: &[text("name"), text("blake3")],
};
/// Whether the account has read a message, by the message.
pub static READ_MARKS: Table = Table {
    name: "read_marks",
    key: "id",
    columns: &[text("read")],
};

#[derive(Debug, Clone, Default)]
pub struct Recipient {
    pub id: String,
    pub display_name: Option<String>,
    /// `+` and the number, where the backup has it.
    pub phone: Option<String>,
    /// The account's id, as a UUID; `None` for a group, the account, or a
    /// contact the backup knows by PNI alone.
    pub aci: Option<String>,
}

impl Recipient {
    /// "Me" for the account; for anyone else the name the backup shows,
    /// else the number, else the ACI as Signal spells it.
    pub fn display(&self) -> String {
        if self.id == keys::ACCOUNT {
            return "Me".to_string();
        }
        let named = self.display_name.as_ref().or(self.phone.as_ref());
        let named = named.or(self.aci.as_ref()).cloned();
        named.unwrap_or_else(|| format!("recipient_{}", self.id))
    }

    /// Their number, where the backup has it, then their ACI. The number
    /// first, so one link covers every app that reaches them by it; a group,
    /// the account and a contact known by PNI alone have none.
    pub fn handles(&self) -> Vec<Handle> {
        let tel = self.phone.as_deref().and_then(Handle::tel);
        let aci = self.aci.as_deref().and_then(Handle::signal_aci);
        [tel, aci].into_iter().flatten().collect()
    }
}

/// The ACI in a stored recipient frame, as a dashed lowercase UUID;
/// `Ok(None)` for a frame that has none (a group, the account, a contact
/// known by PNI alone). Only the one path is read, so a field the proto
/// gains or loses elsewhere costs nothing. `Err` holds what an unreadable
/// ACI looked like.
pub fn aci_of(frame: &Value) -> Result<Option<String>, String> {
    let aci = match frame.pointer("/destination/Contact/aci") {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(aci) => aci,
    };
    let bytes: Option<Vec<u8>> = aci.as_array().and_then(|a| {
        a.iter()
            .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
            .collect()
    });
    match bytes.as_deref().map(uuid_of) {
        Some(Some(uuid)) => Ok(Some(uuid)),
        _ => Err(aci.to_string()),
    }
}

fn uuid_of(bytes: &[u8]) -> Option<String> {
    if bytes.len() != 16 {
        return None;
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    datalib_uuid_text::canonical(&hex)
}

/// A message that says something, by the columns that name it.
pub struct Message {
    pub chat_id: String,
    pub author_id: String,
    pub date_sent: i64,
    pub said: Said,
}

/// What render takes from one stored chat item.
#[derive(Debug, Default)]
pub struct Said {
    pub text: Option<String>,
    pub outgoing: bool,
    /// One per `StandardMessage.attachments` slot, in order.
    pub attachments: Vec<AttachmentMeta>,
    /// The ACI of each person the text mentions, in the order of the
    /// `U+FFFC` placeholders that stand for them in `text`; `None` for
    /// one whose ACI this build could not read, so the rest keep their
    /// places.
    pub mentions: Vec<Option<String>>,
    /// The `date_sent` of the message this one quotes, where it quotes one.
    pub quotes_sent: Option<i64>,
}

/// What a message's payload says about one attachment slot.
#[derive(Debug, Default)]
pub struct AttachmentMeta {
    pub content_type: Option<String>,
    pub file_name: Option<String>,
}

/// What a `Frame::ChatItem` as the download stored it says: nothing, for
/// one that is no standard message.
pub fn decode(payload: Value) -> Result<Said> {
    use backup::chat_item::{DirectionalDetails, Item};
    let item: backup::ChatItem = serde_json::from_value(payload)?;
    let outgoing = matches!(
        item.directional_details,
        Some(DirectionalDetails::Outgoing(_))
    );
    let Some(Item::StandardMessage(m)) = item.item else {
        return Ok(Said {
            outgoing,
            ..Said::default()
        });
    };
    let quoted = m.quote.and_then(|q| q.target_sent_timestamp);
    Ok(Said {
        outgoing,
        mentions: m.text.as_ref().map(mentioned_acis).unwrap_or_default(),
        text: m.text.map(|t| t.body).filter(|body| !body.is_empty()),
        attachments: m.attachments.iter().map(attachment_meta).collect(),
        quotes_sent: quoted.and_then(|t| i64::try_from(t).ok()),
    })
}

/// The ACIs a message's text mentions, in the order they appear: each
/// is a `mentionAci` body range over the `U+FFFC` that stands for it.
fn mentioned_acis(text: &backup::Text) -> Vec<Option<String>> {
    use backup::body_range::AssociatedValue;
    let mut ranges: Vec<&backup::BodyRange> = text
        .body_ranges
        .iter()
        .filter(|r| matches!(r.associated_value, Some(AssociatedValue::MentionAci(_))))
        .collect();
    ranges.sort_by_key(|r| r.start);
    ranges
        .into_iter()
        .map(|r| match &r.associated_value {
            Some(AssociatedValue::MentionAci(bytes)) => uuid_of(bytes),
            _ => None,
        })
        .collect()
}

fn attachment_meta(att: &backup::MessageAttachment) -> AttachmentMeta {
    let file = att.pointer.as_ref();
    AttachmentMeta {
        content_type: file.and_then(|f| f.content_type.clone()),
        file_name: file.and_then(|f| f.file_name.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backup::chat_item::{DirectionalDetails, IncomingMessageDetails, OutgoingMessageDetails};

    fn stored(directional: DirectionalDetails) -> Value {
        serde_json::to_value(&backup::ChatItem {
            directional_details: Some(directional),
            item: Some(backup::chat_item::Item::StandardMessage(
                backup::StandardMessage {
                    text: Some(backup::Text {
                        body: "Hailing frequencies open, sir.".into(),
                        body_ranges: vec![],
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        })
        .unwrap()
    }

    /// The stored frame carries no `read`: the ingest keeps it as a read
    /// mark. A frame stored with its `read` still decodes, the `read`
    /// ignored.
    #[test]
    fn a_stored_frame_holds_no_read_flag_and_one_with_it_still_decodes() {
        let unread = stored(DirectionalDetails::Incoming(IncomingMessageDetails {
            read: false,
            ..Default::default()
        }));
        let details = &unread["directional_details"]["Incoming"];
        assert!(
            details.is_object() && details.get("read").is_none(),
            "{unread}"
        );
        assert!(!decode(unread.clone()).unwrap().outgoing);

        let mut before = unread;
        before["directional_details"]["Incoming"]["read"] = serde_json::json!(false);
        let decoded = decode(before).unwrap();
        assert_eq!(
            decoded.text.as_deref(),
            Some("Hailing frequencies open, sir.")
        );
        let outgoing = decode(stored(DirectionalDetails::Outgoing(
            OutgoingMessageDetails::default(),
        )))
        .unwrap();
        assert!(outgoing.outgoing);
    }

    /// The mentions come in the order of their placeholders whatever the
    /// order of the ranges, a style range is none, and an ACI that is not
    /// one keeps its place as `None`.
    #[test]
    fn a_messages_mentions_are_its_mention_ranges_in_text_order() {
        use backup::body_range::AssociatedValue;
        let range = |start, value| backup::BodyRange {
            start,
            length: 1,
            associated_value: Some(value),
        };
        let aci = |last: u8| {
            let mut b = vec![0u8; 16];
            b[15] = last;
            b
        };
        let payload = serde_json::to_value(&backup::ChatItem {
            item: Some(backup::chat_item::Item::StandardMessage(
                backup::StandardMessage {
                    text: Some(backup::Text {
                        body: "\u{FFFC}, \u{FFFC} and \u{FFFC}".into(),
                        body_ranges: vec![
                            range(6, AssociatedValue::MentionAci(vec![1, 2, 3])),
                            range(0, AssociatedValue::Style(1)),
                            range(10, AssociatedValue::MentionAci(aci(0xb))),
                            range(0, AssociatedValue::MentionAci(aci(0xa))),
                        ],
                    }),
                    ..Default::default()
                },
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            decode(payload).unwrap().mentions,
            [
                Some("00000000-0000-0000-0000-00000000000a".to_string()),
                None,
                Some("00000000-0000-0000-0000-00000000000b".to_string()),
            ]
        );
    }
}

#[cfg(test)]
mod recipient_tests {
    use super::{aci_of, Recipient};
    use datalib_signal_backup::backup::{self, recipient::Destination};

    fn frame(destination: Option<Destination>) -> serde_json::Value {
        serde_json::to_value(&backup::Recipient { id: 7, destination }).unwrap()
    }

    /// Only the ACI's path is read: a frame written by an older proto,
    /// lacking a field this build's requires, or carrying one it does not
    /// know, still gives its ACI; an ACI that is not one says what it
    /// looked like instead of vanishing. Decoding the whole `Recipient`
    /// would drop every ACI once the proto gains a required field.
    #[test]
    fn the_aci_is_read_alone_and_a_bad_one_is_said() {
        let aci: Vec<u8> = (0..16).collect();
        let mut v = frame(Some(Destination::Contact(backup::Contact {
            aci: Some(aci),
            ..Default::default()
        })));
        v["destination"]["Contact"]["field_added_upstream"] = serde_json::json!(true);
        v["destination"]["Contact"]
            .as_object_mut()
            .unwrap()
            .remove("blocked")
            .expect("the frame carries `blocked`");
        v.as_object_mut().unwrap().remove("id").expect("and `id`");
        assert_eq!(
            aci_of(&v),
            Ok(Some("00010203-0405-0607-0809-0a0b0c0d0e0f".to_string()))
        );
        v["destination"]["Contact"]["aci"] = serde_json::json!([1, 2, 3]);
        assert_eq!(aci_of(&v), Err("[1,2,3]".to_string()));
        v["destination"]["Contact"]["aci"] = serde_json::json!("not bytes");
        assert!(aci_of(&v).is_err());
    }

    /// A recipient with no name reads as its number, else the ACI Signal
    /// spells; the account reads as "Me", which the backup does not store.
    #[test]
    fn a_nameless_recipient_reads_as_its_number_else_its_aci() {
        let r = |phone: Option<&str>, aci: Option<&str>| Recipient {
            id: "8".into(),
            display_name: None,
            phone: phone.map(String::from),
            aci: aci.map(String::from),
        };
        let dashed = "0195683a-d140-87f9-bdf6-234da6d6880f";
        assert_eq!(r(None, Some(dashed)).display(), dashed);
        assert_eq!(
            r(Some("+17015550101"), Some(dashed)).display(),
            "+17015550101"
        );
        assert_eq!(r(None, None).display(), "recipient_8");
        let account = Recipient {
            id: datalib_etl_signal::ingest::keys::ACCOUNT.into(),
            ..r(None, None)
        };
        assert_eq!(account.display(), "Me");
    }

    /// The ACI is read from the frame the download stored whole, so a
    /// recipient with no number still names a person.
    #[test]
    fn the_aci_is_read_from_the_stored_frame() {
        let aci: Vec<u8> = (0..16).map(|i| 0x10 * i as u8 + i as u8).collect();
        let contact = |aci: Option<Vec<u8>>, pni: Option<Vec<u8>>| {
            frame(Some(Destination::Contact(backup::Contact {
                aci,
                pni,
                ..Default::default()
            })))
        };
        assert_eq!(
            aci_of(&contact(Some(aci.clone()), None)),
            Ok(Some("00112233-4455-6677-8899-aabbccddeeff".to_string()))
        );
        assert_eq!(
            aci_of(&contact(None, Some(aci.clone()))),
            Ok(None),
            "a PNI is no ACI"
        );
        assert!(
            aci_of(&contact(Some(vec![1, 2, 3]), None)).is_err(),
            "not a UUID, and said so"
        );
        assert_eq!(
            aci_of(&frame(Some(Destination::Self_(backup::Self_::default())))),
            Ok(None)
        );
        assert_eq!(aci_of(&frame(None)), Ok(None));
    }
}
