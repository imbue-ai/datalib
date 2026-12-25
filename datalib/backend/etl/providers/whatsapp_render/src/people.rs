//! Who a jid is, and the card of everyone the phone's address book
//! (`wa.db`) or WhatsApp itself has a name for.

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_chat_common::organize::Who;
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids;
use crate::render::{RENDER_VERSION, SOURCE_LABEL};

/// Everything the backup says of a jid. Most people in a current one are a
/// linked id (`…@lid`), an opaque number. `jid_map` may say which phone
/// number it stands for and `lid_display_name` what WhatsApp calls it;
/// neither knows them all.
#[derive(Debug, Clone, Default)]
pub struct Person {
    pub jid: String,
    /// The jid of the number a linked id stands for.
    pub phone: Option<String>,
    pub linked_name: Option<String>,
    /// The address book's entries for the jid, then for the number.
    pub book: Vec<Value>,
}

/// Whoever `jid` is, `phone` being the jid of the number it stands for.
pub fn who(jid: &str, phone: Option<&str>) -> Who {
    let known_as = phone.unwrap_or(jid);
    let handle = Handle::whatsapp_jid(known_as).or_else(|| Handle::whatsapp_lid(jid));
    Who::new(handle, || label_from_jid(known_as))
}

impl Person {
    pub fn who(&self) -> Who {
        let who = who(&self.jid, self.phone.as_deref());
        Who::new(who.handle().cloned(), || self.label())
    }

    /// Each entry's `field`, one that says nothing left out.
    fn entries<'a>(&'a self, field: &'a str) -> impl Iterator<Item = &'a str> {
        let said = self.book.iter().filter_map(move |e| e.get(field)?.as_str());
        said.map(str::trim).filter(|said| !said.is_empty())
    }

    /// The address book's name, as the phone shows; then WhatsApp's; then
    /// the one the person set.
    pub fn label(&self) -> String {
        let linked = self.linked_name.as_deref();
        let linked = linked.filter(|name| !name.trim().is_empty());
        let named = self.entries("display_name").next().or(linked);
        let named = named.or_else(|| self.entries("wa_name").next());
        let known_as = self.phone.as_deref().unwrap_or(&self.jid);
        named.map_or_else(|| label_from_jid(known_as), String::from)
    }

    /// Every name there is for them, the one to show first.
    fn names(&self) -> Vec<String> {
        let full = self.book.iter().filter_map(|entry| {
            let part = |field: &str| Some(entry.get(field)?.as_str()?.trim());
            let parts = [part("given_name"), part("family_name")];
            let parts: Vec<&str> = parts.into_iter().flatten().collect();
            Some(parts.join(" ").trim().to_string()).filter(|name| !name.is_empty())
        });
        let linked = self.linked_name.iter().map(|name| name.trim().to_string());
        self.entries("display_name")
            .map(String::from)
            .chain(full)
            .chain(linked.filter(|name| !name.is_empty()))
            .chain(self.entries("wa_name").map(String::from))
            .collect()
    }
}

/// The card of `handle`: a number and the linked ids that stand for it are
/// one person. None where nothing names them.
pub fn card(source_id: &str, handle: Handle, known_by: &[Person]) -> Option<ContactDoc> {
    let mut contact = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
    for name in known_by.iter().flat_map(Person::names) {
        if !contact.names.contains(&name) {
            contact.names.push(name);
        }
    }
    if contact.names.is_empty() && known_by.iter().all(|p| p.book.is_empty()) {
        return None;
    }
    let first = |field| known_by.iter().find_map(|p| p.entries(field).next());
    contact.org = first("company").map(String::from);
    contact.title = first("title").map(String::from);
    contact.handles.push(ContactHandle::of(handle));
    Some(ContactDoc {
        differs_in: Vec::new(),
        doc_uuid: ids::contact(source_id, &contact.key).uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(people_node(source_id, ids::people(source_id).uuid)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    })
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Whatsapp,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_CONTACT,
        render_version: RENDER_VERSION,
    }
}

/// `text` with each person it mentions as a chip, and who they are, each
/// once. WhatsApp writes a mention as `@` and the digits of the person's
/// jid; `who` says whose those are, and digits that are nobody's are left as
/// typed.
pub fn with_mentions(
    text: &str,
    who: impl Fn(&str) -> Option<Handle>,
) -> (Vec<Block>, Vec<Handle>) {
    let mut line: Vec<Inline> = Vec::new();
    let mut mentioned: Vec<Handle> = Vec::new();
    let mut typed_from = 0;
    for (at, digits) in at_numbers(text) {
        let Some(handle) = who(digits) else { continue };
        line.extend(blocks::typed_runs(&text[typed_from..=at]));
        line.push(blocks::by_handle(&handle));
        typed_from = at + 1 + digits.len();
        if !mentioned.contains(&handle) {
            mentioned.push(handle);
        }
    }
    if line.is_empty() {
        return (typed(text), mentioned);
    }
    line.extend(blocks::typed_runs(&text[typed_from..]));
    (vec![Block::Para(line)], mentioned)
}

/// Each `@` that starts a word and is followed by a whole number, with
/// where it is and the number's digits.
pub fn at_numbers(text: &str) -> Vec<(usize, &str)> {
    text.match_indices('@')
        .filter(|(at, _)| !text[..*at].ends_with(char::is_alphanumeric))
        .filter_map(|(at, _)| {
            let rest = &text[at + 1..];
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            let whole = end > 0 && !rest[end..].starts_with(char::is_alphanumeric);
            whole.then(|| (at, &rest[..end]))
        })
        .collect()
}

/// WhatsApp's own account, which sends its feature tips.
const WHATSAPP_ACCOUNT: &str = "0@s.whatsapp.net";

/// A person no name was found for: WhatsApp's own account by its name,
/// anyone else by their number, or for a linked id with none, its last
/// digits, which tell two strangers apart; the chip's tooltip has the
/// whole id.
fn label_from_jid(jid: &str) -> String {
    if jid == WHATSAPP_ACCOUNT {
        return "WhatsApp".to_string();
    }
    if let Some((user, server)) = jid.split_once('@') {
        let digits = !user.is_empty() && user.chars().all(|c| c.is_ascii_digit());
        if (server.starts_with("s.whatsapp.net") || server.starts_with("c.us")) && digits {
            return format!("+{user}");
        }
        if server == "lid" && digits {
            let tail = &user[user.len().saturating_sub(4)..];
            return format!("WhatsApp user …{tail}");
        }
    }
    jid.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn person(jid: &str, phone: Option<&str>, book: Vec<Value>) -> Person {
        Person {
            jid: jid.into(),
            phone: phone.map(String::from),
            linked_name: None,
            book,
        }
    }

    const RIKER: &str = "17015550101@s.whatsapp.net";

    /// Every name its entries give, reached through a linked id too, on the
    /// one card of the number.
    #[test]
    fn a_number_and_its_linked_id_are_one_card() {
        let entry = json!({"display_name": "William Riker", "given_name": "William",
            "family_name": "Riker", "wa_name": "Number One", "company": "Starfleet",
            "title": " First Officer "});
        let other = json!({"display_name": "Will Riker (Starfleet)", "wa_name": "Number One"});
        let own = json!({"wa_name": "Bill"});
        let number = person(RIKER, None, vec![entry.clone(), other.clone()]);
        let mut linked = person("8@lid", Some(RIKER), vec![own, entry, other]);
        linked.linked_name = Some("Will".into());
        assert_eq!(number.who(), linked.who());
        let handle = Handle::tel("+17015550101").unwrap();
        let card = card("wa", handle.clone(), &[number, linked]).expect("a card");
        assert_eq!(card.contact.key, "tel:+17015550101");
        assert_eq!(
            card.contact.names,
            [
                "William Riker",
                "Will Riker (Starfleet)",
                "Number One",
                "Will",
                "Bill"
            ]
        );
        assert_eq!(card.contact.org.as_deref(), Some("Starfleet"));
        assert_eq!(card.contact.title.as_deref(), Some("First Officer"));
        let stranger = person(RIKER, None, Vec::new());
        assert!(super::card("wa", handle, &[stranger]).is_none(), "no name");
    }

    /// The phone's own order: its address book over what WhatsApp calls a
    /// linked id, that over the name someone set, and a number over the
    /// linked id that stands for it.
    #[test]
    fn a_person_is_called_what_the_phone_calls_them() {
        let book = json!({"display_name": "Data"});
        let own = json!({"wa_name": "Commander Data"});
        let mut data = person("7@lid", Some(RIKER), vec![own.clone(), book]);
        data.linked_name = Some("Mr. Data".into());
        assert_eq!(data.label(), "Data");
        data.book.pop();
        assert_eq!(data.label(), "Mr. Data");
        data.linked_name = Some(" ".into());
        assert_eq!(data.label(), "Commander Data");
        data.book.clear();
        assert_eq!(data.label(), "+17015550101");
        let nobody = |jid: &str| person(jid, None, Vec::new()).label();
        assert_eq!(nobody("100000000000108@lid"), "WhatsApp user …0108");
        assert_eq!(nobody("0@s.whatsapp.net"), "WhatsApp");
        assert_eq!(nobody("bridge-crew@g.us"), "bridge-crew@g.us");
    }

    #[test]
    fn a_person_with_no_number_is_their_linked_id() {
        let handle = |jid, phone| who(jid, phone).handle().cloned();
        let number = Handle::tel("+17015550101");
        assert_eq!(handle("1@lid", Some(RIKER)), number);
        assert_eq!(handle(RIKER, None), number);
        assert_eq!(handle("3@lid", None), Handle::whatsapp_lid("3@lid"));
        assert_eq!(handle("bridge-crew@g.us", None), None);
    }

    /// WhatsApp stores a mention as digits.
    #[test]
    fn a_mention_is_a_chip_for_whoever_its_digits_are() {
        let riker = Handle::tel("+17015550101").unwrap();
        let known = |digits: &str| {
            let is_riker = ["17015550101", "8"].contains(&digits);
            is_riker.then(|| riker.clone())
        };
        let (text, mentioned) = with_mentions("@17015550101, report. @8!", known);
        let chip = || blocks::by_handle(&riker);
        let [Block::Para(line)] = text.as_slice() else {
            panic!("{text:?}");
        };
        let chips = line.iter().filter(|run| **run == chip()).count();
        assert_eq!((chips, mentioned), (2, vec![riker.clone()]));
        for plain in [
            "@17015550199 is nobody here",
            "riker@17015550101",
            "@17015550101st",
            "@ 17015550101",
            "17015550101",
        ] {
            assert_eq!(with_mentions(plain, known), (typed(plain), Vec::new()));
        }
    }
}
