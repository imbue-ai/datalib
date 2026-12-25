//! One email, and one thread, as chat-common's types.

use std::collections::{HashMap, HashSet};
use std::ops::Not;

use datalib_blob_store::ref_part_address;
use datalib_etl::blob_cas::{BlobBundle, Described};
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, NamedPerson, NormalizedChat, NormalizedChatItem, Recipient,
    RecipientRole,
};
use datalib_etl_email::ingest::schema_raw::EmlBlobRow;
use datalib_etl_organize::Row;
use datalib_etl_render::blocks::{self, link, name, Block, Inline};
use datalib_etl_render::html::without_bidi_controls;
use datalib_etl_render::order_key::OrderKey;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;

use crate::body::{folded, said, split_quoted, Said};
use crate::eml::{Eml, Part};
use crate::mentions::mention_chips;
use crate::{google_talk, ids, kinds, labels};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 34;

/// What a person calls the source, on every row.
pub const SOURCE_LABEL: &str = "Mail";

/// The title of a thread whose first email has no subject.
const NO_SUBJECT: &str = "(no subject)";
const NO_SENDER: &str = "(unknown sender)";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Email,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: kinds::EMAIL_THREAD,
        message_kind: kinds::EMAIL,
        reaction_kind: kinds::EMAIL_REACTION,
        chat_entity_kind: ids::KIND_THREAD,
        render_version: RENDER_VERSION,
        layout: datalib_etl_chat_common::Layout::Conversation,
        remote_media: None,
    }
}

/// Which webmail to build each email's `↗` outlink for. Mirrors
/// `datalib_etl_email_config::EmailOutlink`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlinkFormat {
    Gmail,
    Fastmail,
}

impl OutlinkFormat {
    /// `mailboxes` are the names of those the email is in.
    pub fn link(self, email: &Row, mailboxes: &[String]) -> Option<String> {
        match self {
            OutlinkFormat::Gmail => gmail_outlink(email.get("message_id")?),
            OutlinkFormat::Fastmail => {
                let inbox = mailboxes.iter().find(|n| n.eq_ignore_ascii_case("inbox"));
                let mailbox = inbox.or(mailboxes.first()).map_or("Inbox", String::as_str);
                Some(format!(
                    "https://app.fastmail.com/mail/{}/{}.{}",
                    percent_encode(mailbox),
                    email.get("thread_id")?,
                    email.key()
                ))
            }
        }
    }
}

fn gmail_outlink(message_id: &str) -> Option<String> {
    let id = message_id.trim().trim_start_matches('<');
    let id = id.trim_end_matches('>').trim();
    id.is_empty().not().then(|| {
        format!(
            "https://mail.google.com/mail/u/0/#search/rfc822msgid:{}",
            percent_encode(id)
        )
    })
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A `Message-ID` as a key: the first id in the header, without its
/// angle brackets, which JMAP leaves off and a header keeps.
pub fn message_id_key(header: &str) -> Option<&str> {
    let id = header.split_whitespace().next()?.trim_matches(['<', '>']);
    (!id.is_empty()).then_some(id)
}

/// When an email arrived, and what its node is called by.
pub fn identity(source_id: &str, email: &Row) -> (Identity, Option<i64>) {
    let received = email.get("received_at").and_then(iso_to_ms);
    let account = email.get("account_id").unwrap_or_default();
    let id = ids::email(source_id, account, email.key(), received);
    (id, received)
}

/// Where an email comes in its thread, or the `line`th, from 1, of the
/// chat it holds.
pub fn order(email: &Row, received: Option<i64>, line: usize) -> OrderKey {
    let at = OrderKey::default().number(received.unwrap_or(i64::MIN));
    at.text(email.key()).number(line as i64)
}

/// What the rows beside an email's own say of it.
#[derive(Default)]
pub struct Beside {
    /// The names of the mailboxes it is in.
    pub mailboxes: Vec<String>,
    pub flags: Vec<String>,
    pub is_unread: bool,
    pub reply_to: Option<String>,
    pub outlink: Option<OutlinkFormat>,
    /// The key of its `.eml` in the blob store.
    pub eml_key: String,
    /// Its bytes are held no more.
    pub is_eml_lost: bool,
}

/// An email, and after it each line of the Google Talk chat it holds; and
/// the parts its text links.
pub fn items(
    source_id: &str,
    files_in: &str,
    row: &Row,
    eml: &Eml,
    beside: Beside,
) -> (Vec<NormalizedChatItem>, BlobBundle) {
    let mut problems = Vec::new();
    // No date, or one that does not read, is none and not the epoch.
    own_stamp_ms(
        row.get("received_at"),
        "received_at",
        iso_to_ms,
        &mut problems,
    );
    if beside.is_eml_lost {
        let what = Problem::field("eml", Reason::BlobMissing, &beside.eml_key);
        problems.push(what);
    }
    let (id, received) = identity(source_id, row);
    let mut item = NormalizedChatItem::new(id, received);
    let mut files = BlobBundle::default();
    let edge = (EmlBlobRow::TABLE, beside.eml_key.as_str());
    for part in &eml.parts {
        // Two may be the same bytes, only one of them named.
        if part.name.is_none() && files.get(&part.blake3).is_some() {
            continue;
        }
        let held = Described {
            blake3: part.blake3.clone(),
            byte_len: part.byte_len,
            content_type: part.content_type.clone(),
        };
        let shown = part.name.as_deref().map(without_bidi_controls);
        files.add_part(&part.blake3, files_in, edge, held, shown);
        item.carries.push(part.blake3.clone());
    }
    let href = |part: &Part| ref_part_address(files_in, edge.0, edge.1, &part.blake3);

    let mut talk = Vec::new();
    match &eml.talk {
        // Its own body is a copy of them in HTML.
        Some(Ok(lines)) => {
            item.text = vec![blocks::note(format!(
                "A Google Talk chat of {} message{}.",
                lines.len(),
                if lines.len() == 1 { "" } else { "s" }
            ))];
            let line = |(i, line)| talk_item(source_id, row, received, i, line);
            talk = lines.iter().enumerate().map(line).collect();
        }
        other => {
            if let Some(Err(why)) = other {
                problems.push(Problem::field("text/xml", Reason::CoercionFailed, why));
            }
            let mut text = Text::of(eml, &href, files_in, &mut problems);
            item.mentions = text.mentions();
            item.text = text.blocks(eml, &href, &files);
        }
    }
    item.problems = problems;
    item.reply_to = beside.reply_to;
    item.unread = beside.is_unread;
    item.author_kind = AuthorKind::Named;
    item.author_handle = eml.from_handle.clone();
    item.author_display = sender(&eml.from_display);
    item.recipients = eml.recipients.clone();
    // The sender's clock: Fastmail's `receivedAt` is the server's UTC, and
    // its `sentAt` keeps the `Date:` header's offset.
    item.date_offset_secs = [row.get("sent_at"), row.get("received_at")]
        .into_iter()
        .flatten()
        .find_map(datalib_time::written_offset_secs);
    item.message_id_header = row
        .get("message_id")
        .and_then(message_id_key)
        .map(String::from);
    let outlink = beside.outlink;
    item.source_url = outlink.and_then(|to| to.link(row, &beside.mailboxes));
    item.labels = beside.flags;
    item.labels.extend(beside.mailboxes);
    (std::iter::once(item).chain(talk).collect(), files)
}

fn sender(shown: &str) -> String {
    let known = Some(shown).filter(|s| !s.is_empty());
    known.unwrap_or(NO_SENDER).to_string()
}

/// An email's text, what it quotes of the ones before it apart.
struct Text {
    fresh: Vec<Said>,
    quoted: Vec<Said>,
}

impl Text {
    fn of(
        eml: &Eml,
        href: &impl Fn(&Part) -> String,
        files_in: &str,
        problems: &mut Vec<Problem>,
    ) -> Self {
        let linked = eml
            .parts
            .iter()
            .filter_map(|p| Some((p.cid.as_deref()?, href(p))));
        let linked: HashMap<&str, String> = linked.collect();
        let (fresh, quoted) = split_quoted(said(eml, &linked, files_in, problems));
        Text { fresh, quoted }
    }

    /// Whom it names, each drawn as their chip. Only what is new in it: a
    /// quoted reply repeats the mentions of the message it quotes.
    fn mentions(&mut self) -> Vec<Handle> {
        let mut out: Vec<Handle> = Vec::new();
        for said in &mut self.fresh {
            if let Said::Markdown(md) = said {
                let new = mention_chips(md);
                out.extend(
                    new.into_iter()
                        .filter(|h| !out.contains(h))
                        .collect::<Vec<_>>(),
                );
            }
        }
        out
    }

    /// With each part it does not link after it, and its attachments last.
    fn blocks(&self, eml: &Eml, href: &impl Fn(&Part) -> String, files: &BlobBundle) -> Vec<Block> {
        let mut out: Vec<Block> = self.fresh.iter().flat_map(Said::blocks).collect();
        out.extend(folded(&self.quoted));
        let attached = |b3: &str| {
            let mut all = eml.parts.iter().filter(|p| p.is_attachment);
            all.any(|p| p.blake3 == b3)
        };
        let mut drawn = HashSet::new();
        for part in eml.parts.iter().filter(|p| p.is_loose) {
            let href = href(part);
            let all = self.fresh.iter().chain(&self.quoted);
            let is_linked = all.into_iter().any(|said| said.written().contains(&href));
            // A calendar invite comes twice, in the text and attached: one
            // link is enough. A picture is better seen.
            let is_listed = !part.is_image() && attached(&part.blake3);
            if is_linked || is_listed || !drawn.insert(&part.blake3) {
                continue;
            }
            let shown = files.filename_for(&part.blake3).unwrap_or_default();
            out.push(Block::Para(vec![match part.is_image() {
                true => Inline::Image {
                    alt: String::new(),
                    src: href,
                },
                false => link(&href, vec![name(format!("[file] {shown}"))]),
            }]));
        }
        let attachments: Vec<Vec<Inline>> = eml
            .parts
            .iter()
            .filter(|p| p.is_attachment)
            .map(|p| {
                let shown = p.name.clone().unwrap_or_else(|| format!("p{}", p.place));
                vec![link(&href(p), vec![name(shown)])]
            })
            .collect();
        if !attachments.is_empty() {
            out.push(Block::Heading(3, vec![blocks::text("Attachments")]));
            out.push(blocks::bullets(attachments));
        }
        out
    }
}

/// A line of a Google Talk chat as a message of its email's thread: said by
/// its sender to its recipient, at Google's stamp, an instant with no clock
/// of its own, or at the email's where it has none.
fn talk_item(
    source_id: &str,
    email: &Row,
    received: Option<i64>,
    index: usize,
    line: &google_talk::Line,
) -> NormalizedChatItem {
    let mut problems = Vec::new();
    let read = |ms: &str| ms.parse().ok();
    let at = own_stamp_ms(line.ms.as_deref(), "time", read, &mut problems).or(received);
    let account = email.get("account_id").unwrap_or_default();
    let id = ids::talk_message(source_id, account, email.key(), index, at);
    let mut item = NormalizedChatItem::new(id, at);
    item.kind_label = Some(kinds::GOOGLE_TALK_MESSAGE);
    item.author_kind = AuthorKind::Named;
    item.author_handle = Handle::email(&line.from);
    item.author_display = sender(&line.from);
    item.text = blocks::typed(&line.text);
    item.recipients = Vec::from_iter((!line.to.is_empty()).then(|| Recipient {
        role: RecipientRole::To,
        display: line.to.clone(),
        handle: Handle::email(&line.to),
        drawn: true,
    }));
    item.problems = problems;
    item
}

/// The account a thread is in, and the place its labels hang from.
pub fn account(source_id: &str, account_id: &str, row: Option<&Row>) -> DataNodeRow {
    let id = ids::account(source_id, account_id);
    DataNodeRow::new(id.uuid, source_id, kinds::EMAIL_ACCOUNT)
        .named(account_label(account_id, row))
        .upstream(id.entity_kind, id.natural_key, account_id.to_string())
        .place()
}

/// Only an mbox and Gmail say an address; JMAP's `name` is, per RFC 8620,
/// "the email address representing the owner of the account".
fn account_label(account_id: &str, row: Option<&Row>) -> Option<String> {
    let says = |column| row.and_then(|row| row.get(column));
    datalib_etl_chat_common::account_label(account_id, says("email_address"), says("name"))
}

pub fn has_subject(email: &Row) -> bool {
    email.get("subject").is_some_and(|s| !s.is_empty())
}

/// The thread whose first email is `first`, named by its subject, or, where
/// it has none and every email is a Google Talk chat, after `talked`, who the
/// account talked with.
pub fn thread(
    source_id: &str,
    first: &Row,
    account_row: Option<&Row>,
    mailboxes: impl IntoIterator<Item = String>,
    talked: Vec<NamedPerson>,
) -> NormalizedChat {
    let account_id = first.get("account_id").unwrap_or_default();
    let id = ids::thread(
        source_id,
        account_id,
        first.get("thread_id").unwrap_or_default(),
    );
    let subject = first.get("subject").filter(|s| !s.is_empty());
    let subject = subject.unwrap_or(NO_SUBJECT).to_string();
    let named: Vec<&str> = talked.iter().map(|p| p.shown.as_str()).collect();
    let mut chat = match named.as_slice() {
        [] => {
            let mut chat = NormalizedChat::new(id, subject.clone());
            chat.title = Some(subject);
            chat
        }
        names => NormalizedChat::new(id, names.join(", ")),
    };
    let account = account(source_id, account_id, account_row);
    let label = |id: String| vec![account.clone(), labels::node(source_id, account_id, &id)];
    chat.filed_under = mailboxes.into_iter().map(label).collect();
    let address = account.name.as_deref().and_then(Handle::email);
    chat.account_handles = address.into_iter().collect();
    chat.containers = vec![account];
    chat.named_after = talked;
    chat.upstream_account = Some(account_id.to_string());
    chat
}

/// Whoever sent these chats, once each: Gmail writes a chat's `From` as the
/// other person and its `To` as the account.
pub fn talked_with(chats: &[Eml]) -> Vec<NamedPerson> {
    let mut seen = HashSet::new();
    let from = chats.iter().map(|eml| NamedPerson {
        shown: match &eml.from_handle {
            Some(handle) => handle.value().to_string(),
            None => sender(&eml.from_display),
        },
        handle: eml.from_handle.clone(),
    });
    from.filter(|p| seen.insert(p.shown.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{ACCOUNTS, EMAILS};
    use datalib_etl::blob_cas::blake3_hex;

    #[test]
    fn gmail_is_searched_for_the_message_id() {
        assert_eq!(
            gmail_outlink("<abc.123@mail.example.com>").as_deref(),
            Some("https://mail.google.com/mail/u/0/#search/rfc822msgid:abc.123%40mail.example.com")
        );
        assert!(gmail_outlink("   ").is_none());
    }

    /// Fastmail opens an email in a mailbox it is in, the Inbox first.
    #[test]
    fn a_fastmail_link_is_mailbox_thread_email() {
        let email = EMAILS.row("E").set("thread_id", "T".to_string());
        let link = |mailboxes: &[&str]| {
            let names: Vec<String> = mailboxes.iter().map(|m| m.to_string()).collect();
            OutlinkFormat::Fastmail.link(&email, &names).unwrap()
        };
        let base = "https://app.fastmail.com/mail";
        assert_eq!(link(&["Archive", "Inbox"]), format!("{base}/Inbox/T.E"));
        assert_eq!(link(&["Sent Items"]), format!("{base}/Sent%20Items/T.E"));
        assert_eq!(link(&[]), format!("{base}/Inbox/T.E"));
    }

    #[test]
    fn a_message_id_key_drops_its_brackets_and_anything_after_the_first() {
        assert_eq!(message_id_key(" <a@x> <b@x>"), Some("a@x"));
        assert_eq!(message_id_key("a@x"), Some("a@x"));
        assert_eq!(message_id_key("<>"), None);
        assert_eq!(message_id_key(""), None);
    }

    /// The three shapes the `accounts` table holds. A JMAP account's
    /// address is in its `name`; a label that is no address gives no handle.
    #[test]
    fn an_account_is_its_address_where_it_has_one() {
        let row = |name: &str, address: Option<&str>| {
            let row = ACCOUNTS.row("A").set("name", name.to_string());
            row.set("email_address", address.map(String::from))
        };
        let label = |row: &Row| account_label("A", Some(row)).unwrap();
        assert_eq!(label(&row("me@fastmail.test", None)), "me@fastmail.test");
        assert_eq!(label(&row("Takeout", Some("me@x.test"))), "me@x.test");
        assert_eq!(account_label("A", None).as_deref(), Some("A"));
        let email = EMAILS.row("E").set("account_id", "A".to_string());
        let handles = |row: &Row| -> Vec<String> {
            let chat = thread("mail", &email, Some(row), [], Vec::new());
            let all = chat.account_handles.iter();
            all.map(|h| h.as_str().to_string()).collect()
        };
        assert_eq!(
            handles(&row("Me@Fastmail.test", None)),
            ["email:me@fastmail.test"]
        );
        assert!(handles(&row("Takeout", None)).is_empty());
    }

    /// An email carries each image in it once, inline and attached alike, as
    /// a part of its stored `.eml`. What `embed_images` reads of mail.
    #[test]
    fn an_email_carries_its_images() {
        let png = "Content-Type: image/png; name=\"a.png\"\r\n\r\nbytes are bytes\r\n";
        let eml = format!(
            "From: q@x.test\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Disposition: inline\r\n{png}\
             --b\r\nContent-Disposition: attachment\r\n{png}\
             --b\r\nContent-Type: application/ics; name=\"a.ics\"\r\n\r\nBEGIN\r\n--b--\r\n"
        );
        let row = EMAILS.row("E").set("account_id", "A".to_string());
        let beside = Beside {
            eml_key: "B".into(),
            ..Beside::default()
        };
        let eml = Eml::parse(eml.as_bytes());
        let (mut items, files) = items("mail", "mail/ingest", &row, &eml, beside);
        let profile = profile();
        let chat = datalib_etl_chat_common::render::InChat {
            profile: &profile,
            source_id: "mail",
            files_in: "mail/ingest",
            document_uuid: "thread".into(),
            place_uuid: "account".into(),
            upstream_account: None,
        };
        let nodes = chat.message(items.remove(0), order(&row, None, 0), &files);
        let nodes = nodes.unwrap();
        let [image] = nodes[0].images.as_slice() else {
            panic!("one image: {:?}", nodes[0].images)
        };
        assert_eq!(image.blake3, blake3_hex(b"bytes are bytes"));
        assert_eq!(image.blob_step, "mail/ingest");
        let part_of = image.part_of.as_ref().unwrap();
        assert_eq!((&*part_of.edge, &*part_of.message), ("email_blobs", "B"));
    }
}
