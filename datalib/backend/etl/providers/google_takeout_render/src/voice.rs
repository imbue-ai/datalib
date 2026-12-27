//! Google Voice: a contact, or a set of people, is a conversation, of texts,
//! voicemails, recorded calls and calls.

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, FileKey, ItemKind, NamedPerson, NormalizedChat, NormalizedChatItem,
    Recipient,
};
use datalib_etl_google_takeout::ingest::google_voice::schema_raw::VoiceAttachmentRow;
use datalib_etl_render::blocks::{self, strong, text, Block};
use datalib_handle::Handle;
use datalib_id::Identity;
use serde_json::{json, Value};

use crate::ids;
use crate::raw::Record;
use crate::render::{attachment, list, rfc_3339_ms, str_at, with_files, words, ME, VOICE};

/// The page a message is on. Its key is the phone number, so that exports
/// which name a contact by name and by number are one conversation
/// (`google_voice::derive_channel`).
pub fn page(m: &Value) -> String {
    let key = m.get("conversation_key").and_then(Value::as_str);
    format!("{VOICE}{}", key.unwrap_or("unknown"))
}

pub fn item(source_id: &str, record: &Record) -> NormalizedChatItem {
    let m = &record.payload;
    let mut problems = Vec::new();
    let when = str_at(m, "/when").or_else(|| str_at(m, "/when_raw"));
    let date_ms = own_stamp_ms(when, "when", rfc_3339_ms, &mut problems);
    let id = ids::voice_message(source_id, record.id(), date_ms);
    let is_me = m.get("is_me").and_then(Value::as_bool) == Some(true);
    let kind = str_at(m, "/kind").unwrap_or("text");
    let who = match kind {
        "text" => m.get("sender"),
        _ => m.get("party"),
    };
    let (author_display, author_kind) = match kind == "text" && is_me {
        true => (ME.to_string(), AuthorKind::Account),
        false => shown(who),
    };
    let from = NormalizedChatItem {
        author_handle: handle_of(who).filter(|_| author_kind != AuthorKind::Account),
        author_display,
        author_kind,
        problems,
        ..NormalizedChatItem::new(id, date_ms)
    };
    let to_the_account = || vec![Recipient::the_account()];
    let files = list(m, "attachments").chain(m.get("audio"));
    let files = files.filter_map(Value::as_str).map(|file| {
        let edge = VoiceAttachmentRow::pk_recipe(record.id(), file);
        attachment(edge, file, file, FileKey::of::<VoiceAttachmentRow>(file))
    });
    let files = files.collect();
    match kind {
        "text" => {
            let text = NormalizedChatItem {
                text: words(m.get("body").and_then(Value::as_str)),
                recipients: match is_me {
                    true => Vec::new(),
                    false => to_the_account(),
                },
                ..from
            };
            with_files(text, files)
        }
        "voicemail" => NormalizedChatItem {
            recipients: to_the_account(),
            ..recording("Voicemail", m, with_files(from, files))
        },
        "recorded" => recording("Recorded call", m, with_files(from, files)),
        call => {
            let call = match call {
                "missed" => "Missed call",
                "placed" => "Placed call",
                "received" => "Received call",
                _ => "Call",
            };
            let who = blocks::person(&from.author_display, from.author_handle.as_ref());
            NormalizedChatItem {
                text: vec![Block::Para(vec![text(format!("{call} — ")), who])],
                kind: ItemKind::System,
                ..from
            }
        }
    }
}

/// `from` as something to listen to, with what was heard in it.
fn recording(label: &str, m: &Value, from: NormalizedChatItem) -> NormalizedChatItem {
    let transcript = m.get("transcript").and_then(Value::as_str);
    let said = match transcript.filter(|t| !t.trim().is_empty()) {
        Some(transcript) => {
            let mut said = vec![strong(format!("{label}:")), text(" ")];
            said.extend(blocks::lines(transcript));
            said
        }
        None => vec![strong(label)],
    };
    NormalizedChatItem {
        text: vec![Block::Para(said)],
        kind: ItemKind::Attachment,
        ..from
    }
}

/// A text's sender or the other party of a call: their name, else their
/// number, else an "Unknown" that names nobody.
fn shown(who: Option<&Value>) -> (String, AuthorKind) {
    let said = |key: &str| {
        let said = who?.get(key)?.as_str()?;
        (!said.is_empty()).then(|| said.to_string())
    };
    match said("name").or_else(|| said("tel")) {
        Some(name) => (name, AuthorKind::Named),
        None => ("Unknown".to_string(), AuthorKind::Unknown),
    }
}

fn handle_of(who: Option<&Value>) -> Option<Handle> {
    Handle::phone(who?.get("tel")?.as_str()?)
}

/// What a message says of its conversation, which nothing else does: what
/// the export calls it, and for a group it gives no name, who wrote.
pub fn about(m: &Value) -> Value {
    let called = str_at(m, "/conversation_display");
    let is_untitled = called.is_some_and(is_untitled_group) && page(m).starts_with("voice:group:");
    let who = m.get("sender").or_else(|| m.get("party"));
    let is_me = m.get("is_me").and_then(Value::as_bool) == Some(true);
    let who = who.filter(|_| is_untitled && !is_me);
    json!({ "called": called, "who": who })
}

/// `Group (2 people)`, as `google_voice::derive_channel` writes it.
fn is_untitled_group(called: &str) -> bool {
    called.starts_with("Group (")
}

/// The conversation `key`, of which its messages say `about`.
pub fn conversation(id: Identity, key: &str, about: &[Value]) -> NormalizedChat {
    let names = || about.iter().filter_map(|a| str_at(a, "/called"));
    // A name rather than a bare number, where one message has it.
    let called = names().find(|n| !n.starts_with('+'));
    let called = called.or(names().next()).unwrap_or(&id.natural_key);
    let mut named_after: Vec<NamedPerson> = Vec::new();
    if let Some(handle) = Handle::phone(key) {
        named_after.push(NamedPerson {
            shown: called.to_string(),
            handle: Some(handle),
        });
    } else if is_untitled_group(called) {
        for who in about.iter().map(|a| a.get("who")) {
            let handle = handle_of(who);
            if handle.is_some() && !named_after.iter().any(|p| p.handle == handle) {
                let shown = shown(who).0;
                named_after.push(NamedPerson { shown, handle });
            }
        }
    }
    let called = called.to_string();
    NormalizedChat {
        named_after,
        ..NormalizedChat::new(id, called)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::VOICE_MESSAGES;
    use datalib_etl_render::blocks::draw;

    fn drawn(m: Value) -> NormalizedChatItem {
        let id = m["id"].as_str().unwrap_or("").to_string();
        item("gt", &Record::holding(VOICE_MESSAGES.row(id), m))
    }

    fn called(key: &str, messages: &[Value]) -> NormalizedChat {
        let about: Vec<Value> = messages.iter().map(about).collect();
        let id = ids::feed_item("gt", ids::KIND_VOICE_CONVERSATION, "voice:k", None);
        conversation(id, key, &about)
    }

    #[test]
    fn a_message_with_no_date_that_reads_has_none() {
        let date_ms = |m: Value| drawn(m).date_ms;
        assert_eq!(date_ms(json!({})), None);
        assert_eq!(date_ms(json!({"when": ""})), None);
        assert_eq!(date_ms(json!({"when": "yesterday"})), None);
        assert_eq!(
            date_ms(json!({"when": "2364-03-01T09:00:00.742-08:00"})),
            Some(12_438_637_200_742),
        );
    }

    #[test]
    fn a_conversation_has_a_contacts_name_over_their_number() {
        let said =
            |called: &str| json!({"conversation_key":"+12025550102","conversation_display":called});
        let chat = called(
            "+12025550102",
            &[said("+12025550102"), said("William Riker")],
        );
        assert_eq!(chat.display, "William Riker");
        assert_eq!(
            chat.named_after,
            vec![NamedPerson {
                shown: "William Riker".into(),
                handle: Handle::tel("+12025550102"),
            }]
        );
    }

    /// An untitled group is named after the people in it, a titled one
    /// after nobody: its title is its name.
    #[test]
    fn a_group_is_named_after_its_members_until_it_has_a_title() {
        let msg = |display: &str, tel: &str, name: &str, is_me: bool| {
            json!({"kind":"text","conversation_key":"group:aaaa","conversation_display":display,
                   "sender":{"tel":tel,"name":name},"is_me":is_me})
        };
        let untitled = "Group (2 people)";
        let chat = called(
            "group:aaaa",
            &[
                msg(untitled, "+12025550102", "William Riker", false),
                msg(untitled, "+12025550103", "Data", false),
                msg(untitled, "+12025550102", "William Riker", false),
                msg(untitled, "+12025550104", "Me", true),
            ],
        );
        let names: Vec<&str> = chat.named_after.iter().map(|p| p.shown.as_str()).collect();
        assert_eq!(names, ["William Riker", "Data"]);
        let titled = msg("Poker night", "+12025550102", "William Riker", false);
        let chat = called("group:aaaa", &[titled]);
        assert!(chat.named_after.is_empty());
    }

    /// A text and a transcript are what was said; the bold label around
    /// the transcript is ours.
    #[test]
    fn text_in_markup_renders_escaped() {
        let said = "<script>x</script> & co";
        let text = drawn(json!({"kind":"text","sender":{"tel":"+1555","name":"Q"},"body":said}));
        assert_eq!(
            draw(&text.text).trim_end(),
            "&lt;script&gt;x&lt;/script&gt; &amp; co"
        );
        let call = drawn(json!({"kind":"voicemail","party":{"name":"Q"},"transcript":said}));
        assert_eq!(
            draw(&call.text).trim_end(),
            "**Voicemail:** &lt;script&gt;x&lt;/script&gt; &amp; co"
        );
    }

    #[test]
    fn a_voicemail_is_a_file_under_its_transcript() {
        let item = drawn(json!({
            "id":"v1","kind":"voicemail","party":{"tel":"+1555","name":"Jean-Luc Picard"},
            "transcript":"Make it so.","duration":"PT13S","audio":"vm.mp3"
        }));
        assert_eq!(item.kind, ItemKind::Attachment);
        assert_eq!(draw(&item.text).trim_end(), "**Voicemail:** Make it so.");
        let [file] = item.attachments.as_slice() else {
            panic!("{:?}", item.attachments)
        };
        let edge = VoiceAttachmentRow::pk_recipe("v1", "vm.mp3");
        assert_eq!(file.ref_id, Some(edge));
        assert_eq!(file.mime_type.as_deref(), Some("audio/mpeg"));
    }

    #[test]
    fn a_missed_call_names_the_caller_as_a_chip() {
        let item = drawn(json!({"kind":"missed","party":{"tel":"+12025550199","name":"Q"}}));
        assert_eq!(item.kind, ItemKind::System);
        assert_eq!(
            draw(&item.text).trim_end(),
            "Missed call — [Q](tel:+12025550199 \"Q (+12025550199)\")"
        );
    }

    #[test]
    fn a_text_with_a_picture_is_a_file() {
        let item = drawn(json!({"kind":"text","sender":{"tel":"+1202","name":null},
            "body":"pic","attachments":["+1202 - Text - x-1-1.jpg"]}));
        assert_eq!(item.kind, ItemKind::Attachment);
        assert_eq!(item.attachments[0].mime_type.as_deref(), Some("image/jpeg"));
    }
}
