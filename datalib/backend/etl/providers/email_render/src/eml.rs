//! An RFC 5322 `.eml` read once: who it is from and to, its text, and the
//! parts it carries.

use std::collections::{HashMap, HashSet};

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl_chat_common::types::{Recipient, RecipientRole};
use datalib_handle::Handle;
use mail_parser::{AddressList, MessageParser, MessagePart, PartKind};

use crate::google_talk;

#[derive(Default)]
pub struct Eml {
    /// Empty where it names no one.
    pub from_display: String,
    pub from_handle: Option<Handle>,
    pub recipients: Vec<Recipient>,
    pub text_body: Vec<BodyPart>,
    pub html_body: Vec<BodyPart>,
    pub parts: Vec<Part>,
    /// The lines of the Google Talk chat it holds, where it is one
    /// (`google_talk`), or why they could not be read.
    pub talk: Option<Result<Vec<google_talk::Line>, String>>,
}

/// One text part of a body list, as its Content-Type says it is.
/// mail-parser's lists follow RFC 8621, where a `text/plain` part with
/// no HTML alternative is in the HTML list too: a list is not one kind.
pub enum BodyPart {
    Plain(String),
    Html(String),
}

/// A part that is no text of its body. A page finds it inside the stored
/// `.eml` by the hash of its decoded bytes (`datalib_blob_store::part_of`
/// hashes them the same way).
#[derive(Debug)]
pub struct Part {
    pub blake3: String,
    pub byte_len: u64,
    pub content_type: Option<String>,
    pub name: Option<String>,
    /// Its place among the message's own parts, the root counted as 0.
    pub place: usize,
    /// What the HTML links it by.
    pub cid: Option<String>,
    /// Attached, and not said to belong in the text.
    pub is_attachment: bool,
    /// Bytes with nothing to link them by, so drawn after the text.
    pub is_loose: bool,
}

impl Part {
    pub fn is_image(&self) -> bool {
        let of = self.content_type.as_deref();
        of.is_some_and(|t| t.starts_with("image/"))
    }
}

impl Eml {
    /// A Google Talk chat that Gmail kept as an email.
    pub fn is_chat(&self) -> bool {
        matches!(&self.talk, Some(Ok(lines)) if !lines.is_empty())
    }

    pub fn parse(bytes: &[u8]) -> Self {
        let Some(msg) = MessageParser::default().parse(bytes) else {
            return Self::default();
        };
        let from = msg.from().and_then(|a| a.first());
        let recipients = [
            (RecipientRole::To, msg.to()),
            (RecipientRole::Cc, msg.cc()),
            (RecipientRole::Bcc, msg.bcc()),
        ];
        let recipients = recipients.into_iter().flat_map(|(role, addrs)| {
            let all = addrs.into_iter().flat_map(|a| a.mailboxes());
            all.filter_map(move |a| {
                let address = a.address().unwrap_or_default();
                let name = a.name().unwrap_or_default();
                let display = if name.is_empty() { address } else { name };
                (!display.is_empty()).then(|| Recipient {
                    role,
                    display: display.to_string(),
                    handle: Handle::email(address),
                    drawn: true,
                })
            })
        });
        let xml = msg.parts().filter(|part| {
            part.content_type()
                .is_some_and(|ct| ct.ctype() == "text" && ct.subtype() == Some("xml"))
        });
        let mut chats = xml.filter_map(|part| part.text());
        Self {
            from_display: format_address(msg.from()),
            from_handle: from.and_then(|a| a.address()).and_then(Handle::email),
            recipients: recipients.collect(),
            text_body: body_parts(msg.text_body()),
            html_body: body_parts(msg.html_body()),
            parts: parts(&msg),
            talk: chats
                .find(|xml| google_talk::is_chat(xml))
                .map(|xml| google_talk::lines(&xml)),
        }
    }
}

/// The text parts of a body list. An image in the list is not text: it is
/// one of [`parts`].
fn body_parts<'m>(parts: impl Iterator<Item = MessagePart<'m>>) -> Vec<BodyPart> {
    parts
        .filter_map(|part| {
            let text = part.text()?.into_owned();
            match part.kind() {
                PartKind::Html => Some(BodyPart::Html(text)),
                _ => Some(BodyPart::Plain(text)),
            }
        })
        .collect()
}

/// RFC 8621 lists an image shown in the body there and not again among the
/// attachments, so all three lists are read.
fn parts(msg: &mail_parser::Message<'_>) -> Vec<Part> {
    let root = msg.root();
    let place: HashMap<_, usize> = root.parts().enumerate().map(|(i, p)| (p.id(), i)).collect();
    let listed = msg.attachments().chain(msg.text_body());
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in listed.chain(msg.html_body()) {
        if !seen.insert(part.id()) {
            continue;
        }
        let is_binary = matches!(part.kind(), PartKind::Binary | PartKind::InlineBinary);
        let cid = part.content_id().map(str::to_string);
        let in_body = part.in_text_body() || part.in_html_body();
        let is_nameless_text = part.is_text() && part.attachment_name().is_none();
        let is_attached = cid.is_some() || !(in_body || is_nameless_text);
        if !(is_binary || is_attached) {
            continue;
        }
        let bytes = match part.kind() {
            PartKind::Binary | PartKind::InlineBinary | PartKind::Message(_) => {
                part.decoded().into_owned()
            }
            PartKind::Text | PartKind::Html => {
                part.text().unwrap_or_default().into_owned().into_bytes()
            }
            _ => continue,
        };
        let is_inline = part
            .content_disposition()
            .is_some_and(|d| d.ctype() == "inline");
        let forwarded = || part.is_message().then(|| "attached-email.eml".to_string());
        out.push(Part {
            blake3: blake3_hex(&bytes),
            byte_len: bytes.len() as u64,
            content_type: part.content_type().map(|ct| match ct.subtype() {
                Some(sub) => format!("{}/{}", ct.ctype(), sub),
                None => ct.ctype().to_string(),
            }),
            name: part
                .attachment_name()
                .map(str::to_string)
                .or_else(forwarded),
            place: place.get(&part.id()).copied().unwrap_or_default(),
            is_attachment: is_attached && cid.is_none() && !is_inline,
            is_loose: is_binary && cid.is_none(),
            cid,
        });
    }
    out
}

/// Who sent an email as a person reads it: each sender's name, else their
/// address. The address itself is `from_handle`.
fn format_address(addr: Option<AddressList<'_>>) -> String {
    let senders = addr.iter().flat_map(|a| a.mailboxes()).map(|a| {
        let email = a.address().unwrap_or_default();
        let name = a.name().unwrap_or_default();
        // Gmail writes a Google Talk chat's sender as `"addr" <addr>`.
        let is_named = !name.is_empty() && !name.eq_ignore_ascii_case(email);
        if is_named { name } else { email }.to_string()
    });
    let senders: Vec<String> = senders.filter(|s| !s.is_empty()).collect();
    senders.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An email attached to an email, a forward or a bounce, was skipped:
    /// the page showed the outer one with no sign it held another.
    #[test]
    fn an_email_attached_to_an_email_is_an_attachment() {
        let inner = "From: Data <data@enterprise.ufp>\r\n\
                     Subject: Warp core report\r\n\r\nAll nominal.\r\n";
        let eml = format!(
            "From: Picard <picard@enterprise.ufp>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n\
             --b\r\nContent-Type: message/rfc822\r\n\r\n{inner}\r\n--b--\r\n"
        );
        let parts = Eml::parse(eml.as_bytes()).parts;
        assert_eq!(parts.len(), 1, "{parts:?}");
        assert_eq!(parts[0].name.as_deref(), Some("attached-email.eml"));
        assert_eq!(parts[0].content_type.as_deref(), Some("message/rfc822"));
        assert!(parts[0].is_attachment && parts[0].byte_len > 0);
    }

    /// An image placed between two text parts is in RFC 8621's body
    /// lists and not among its attachments; it still has to reach the
    /// page.
    #[test]
    fn an_image_between_two_text_parts_is_a_loose_part() {
        let eml = b"From: Data <data@enterprise.ufp>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nBefore.\r\n\
--b\r\nContent-Type: image/png\r\nContent-Disposition: inline\r\n\
Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nAfter.\r\n\
--b--\r\n";
        let parts = Eml::parse(eml).parts;
        let [image] = parts.as_slice() else {
            panic!("one image: {parts:?}")
        };
        assert_eq!(image.blake3, blake3_hex(b"\x89PNG\r\n\x1a\n"));
        assert!(image.is_image() && image.is_loose && !image.is_attachment);
    }

    /// A sender is shown by name, and a sender whose name is their
    /// address, as Gmail writes a chat's `From`, by the address once.
    #[test]
    fn a_sender_is_shown_by_name_else_once_by_address() {
        let shown = |header: &str| {
            Eml::parse(format!("From: {header}\r\n\r\nbody").as_bytes()).from_display
        };
        assert_eq!(
            shown("\"riker@enterprise.example\" <riker@enterprise.example>"),
            "riker@enterprise.example"
        );
        assert_eq!(
            shown("William Riker <riker@enterprise.example>"),
            "William Riker"
        );
    }
}
