//! The cards in a vCard's text.

use datalib_contact_schema::{ContactHandle, ContactKind, Detail, Photo};
use datalib_etl_contacts::ingest::api::{
    cards_of, vcard_all, vcard_categories, vcard_created, vcard_is_group, vcard_members,
    vcard_n_family_given, vcard_rev, vcard_uid, VcardProp,
};
use datalib_etl_contacts::ingest::photo::card_photo;
use datalib_etl_contacts::ingest::schema_raw::member_uid;

use crate::card::{field_label, name_from_the_rest, nonblank, Card};

/// A vCard, and what it says of groups.
pub struct Vcard {
    pub card: Card,
    /// For a group, each member as the card writes it, and the `UID` that
    /// names, if it names one.
    pub members: Vec<(String, Option<String>)>,
    /// The groups it is in that have no card of their own.
    pub categories: Vec<String>,
}

/// The cards `text` holds: one, but for a server's object that holds
/// several. `row_uid` is the id the download gave the row, for a card that
/// carries none.
pub fn parse(text: &str, row_uid: &str) -> Vec<Vcard> {
    let cards = cards_of(text).into_iter().enumerate();
    cards.map(|(n, card)| one(&card, row_uid, n)).collect()
}

fn one(text: &str, row_uid: &str, n: usize) -> Vcard {
    let own = vcard_uid(text).filter(|uid| !uid.is_empty());
    let (is_its_own, uid) = match own {
        Some(uid) => (true, uid),
        None if n == 0 => (false, row_uid.to_string()),
        None => (false, format!("{row_uid}:{n}")),
    };
    let kind = match vcard_is_group(text) {
        true => ContactKind::Group,
        false => ContactKind::Person,
    };
    let mut card = Card::new(uid, is_its_own, kind);
    let says = &mut card.says;
    let emails = vcard_all(text, "EMAIL");
    let emails = emails
        .iter()
        .map(|e| ContactHandle::email(e.label(), e.value.clone()));
    let phones = vcard_all(text, "TEL");
    let phones = phones
        .iter()
        .map(|p| ContactHandle::phone(p.label(), phone_number(&p.value)));
    says.handles = emails.chain(phones).collect();
    let org = vcard_all(text, "ORG");
    let org = org.first().map(|p| p.text_list(';').join(" — "));
    says.org = org.filter(|org| !org.is_empty());
    let name = says_once(text, "FN").and_then(|name| nonblank(&name));
    let name = name.or_else(|| {
        let (family, given) = vcard_n_family_given(text)?;
        nonblank(&[given, family].join(" "))
    });
    let name = name.or_else(|| name_from_the_rest(&says.handles, says.org.as_deref()));
    says.names = name.into_iter().collect();
    says.title = says_once(text, "TITLE");
    says.note = says_once(text, "NOTE");
    says.details = vcard_all(text, "ADR").iter().map(address).collect();
    // Fastmail writes these in *basic* ISO 8601 (`20260605T191839Z`),
    // which a node's stamp may not be.
    let stamp = |s: Option<String>| s.as_deref().and_then(datalib_time::coerce_record_stamp);
    says.created_at = stamp(vcard_created(text));
    says.modified_at = stamp(vcard_rev(text));
    says.photo = card_photo(text).1.map(Photo::Url);
    let members = match kind {
        ContactKind::Group => vcard_members(text),
        ContactKind::Person => Vec::new(),
    };
    let named = |member: String| {
        let uid = member_uid(&member).map(str::to_string);
        (member, uid)
    };
    Vcard {
        card,
        members: members.into_iter().map(named).collect(),
        categories: vcard_categories(text)
            .iter()
            .filter_map(|c| category_name(c))
            .collect(),
    }
}

/// How a `CATEGORIES` name reads on the card. Google files every contact
/// in the address book under `myContacts`, which says nothing on one
/// card; `starred` is its star. Any other name is the person's own.
fn category_name(category: &str) -> Option<String> {
    match category {
        "myContacts" => None,
        "starred" => Some("Starred".to_string()),
        other => Some(other.to_string()),
    }
}

/// A vCard 4 `TEL;VALUE=uri:tel:+1-…` carries the number as a URI; the
/// card means the number.
fn phone_number(value: &str) -> String {
    let v = value.trim();
    match v.get(..4) {
        Some(scheme) if scheme.eq_ignore_ascii_case("tel:") => v[4..].to_string(),
        _ => v.to_string(),
    }
}

/// `ADR` is `;`-separated: PO box; ext; street; locality; region;
/// postcode; country. Most cards leave most of them empty.
fn address(a: &VcardProp) -> Detail {
    let parts = a.text_list(';');
    let parts: Vec<String> = parts.iter().filter_map(|p| nonblank(p)).collect();
    Detail::new(
        field_label("Address", a.label().as_deref()),
        parts.join(", "),
    )
}

fn says_once(text: &str, name: &str) -> Option<String> {
    vcard_all(text, name).first().map(VcardProp::text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(text: &str) -> Vcard {
        one(text, "made-up", 0)
    }

    /// A row's cards after the first are told apart by their place in it,
    /// and one with a `UID` keeps it. A row's made-up id may hold a `#`.
    #[test]
    fn a_card_without_a_uid_takes_its_rows() {
        let hugh = "BEGIN:VCARD\r\nFN:Hugh\r\nEND:VCARD\r\n";
        let seven = "BEGIN:VCARD\nUID:seven\nFN:Seven of Nine\nEND:VCARD\n";
        let cards = parse(&[hugh, "junk\n", seven, hugh].concat(), "Borg:#10:0");
        let ids: Vec<(&str, bool)> = cards
            .iter()
            .map(|c| (c.card.uid.as_str(), c.card.uid_is_its_own))
            .collect();
        assert_eq!(
            ids,
            [
                ("Borg:#10:0", false),
                ("seven", true),
                ("Borg:#10:0:2", false)
            ]
        );
    }

    /// Google's labels arrive as `CATEGORIES`: `starred` reads as a star,
    /// and `myContacts`, which every contact has, not at all.
    #[test]
    fn a_category_is_named_as_a_person_would() {
        let c = card("BEGIN:VCARD\nFN:Riker\nCATEGORIES:myContacts,starred,Bridge crew\nEND:VCARD");
        assert_eq!(c.categories, ["Starred", "Bridge crew"]);
    }

    /// A card with no `FN` is titled by its name, email, number or
    /// organization rather than by its synthesized uid (`contacts:#93:0`),
    /// which says nothing on a real address book's email-only cards.
    #[test]
    fn nameless_card_is_titled_by_what_it_does_have() {
        let name = |block: &str| card(block).card.says.name().map(String::from);
        assert_eq!(
            name("BEGIN:VCARD\nN:Picard;Jean-Luc;;;\nEMAIL:jlp@x.test\nEND:VCARD").as_deref(),
            Some("Jean-Luc Picard")
        );
        assert_eq!(
            name("BEGIN:VCARD\nitem1.EMAIL;TYPE=INTERNET:weishi@x.test\nEND:VCARD").as_deref(),
            Some("weishi@x.test")
        );
        assert_eq!(
            name("BEGIN:VCARD\nTEL:+1-555\nEND:VCARD").as_deref(),
            Some("+1-555")
        );
        assert_eq!(
            name("BEGIN:VCARD\nORG:Starfleet;Ops\nEND:VCARD").as_deref(),
            Some("Starfleet — Ops")
        );
        assert_eq!(name("BEGIN:VCARD\nEND:VCARD"), None);
        // `FN` still wins when present, and a blank one does not.
        assert_eq!(
            name("BEGIN:VCARD\nFN:Captain\nEMAIL:jlp@x.test\nEND:VCARD").as_deref(),
            Some("Captain")
        );
        assert_eq!(
            name("BEGIN:VCARD\nFN: \nEMAIL:jlp@x.test\nEND:VCARD").as_deref(),
            Some("jlp@x.test")
        );
    }

    /// RFC 6350 escapes are undone in every text a person reads, and a
    /// structured value splits only where its `;` is not escaped — read
    /// raw, `ORG:Starfleet\; Command` was two units and the note kept its
    /// backslashes.
    #[test]
    fn text_values_are_unescaped_and_structured_ones_split_on_bare_semicolons() {
        let text = "BEGIN:VCARD\n\
            FN:Picard\\, Jean-Luc\n\
            ORG:Starfleet\\; Command;USS Enterprise\\, NCC-1701-D\n\
            TITLE:Captain\\; Diplomat\n\
            NOTE:Make it so.\\nTea\\, Earl Grey\\, hot.\n\
            ADR;TYPE=WORK:;;Ready Room\\, Deck 1;;;;\n\
            END:VCARD";
        let c = card(text).card.says;
        assert_eq!(c.name(), Some("Picard, Jean-Luc"));
        let org = "Starfleet; Command — USS Enterprise, NCC-1701-D";
        assert_eq!(c.org.as_deref(), Some(org));
        assert_eq!(c.title.as_deref(), Some("Captain; Diplomat"));
        assert_eq!(c.note.as_deref(), Some("Make it so.\nTea, Earl Grey, hot."));
        assert_eq!(
            c.details,
            [Detail::new("Address (work)", "Ready Room, Deck 1")],
            "empty parts are left out"
        );
    }

    /// A vCard 4 number written as a URI (`TEL;VALUE=uri:tel:+1-…`) is
    /// the number: it reads and links as one.
    #[test]
    fn a_tel_uri_is_its_number() {
        let c =
            card("BEGIN:VCARD\nFN:Worf\nTEL;TYPE=cell;VALUE=uri:tel:+1-202-555-0101\nEND:VCARD");
        assert_eq!(c.card.says.handles[0].value, "+1-202-555-0101");
        assert_eq!(
            c.card.says.handles[0].handle.as_ref().map(|h| h.as_str()),
            Some("tel:+12025550101")
        );
    }

    /// Fastmail writes `REV` in basic ISO 8601, which a node refuses.
    #[test]
    fn a_basic_iso_rev_is_a_stamp() {
        let c = card("BEGIN:VCARD\nFN:Riker\nREV:20260605T191839Z\nEND:VCARD")
            .card
            .says;
        assert_eq!(c.modified_at.as_deref(), Some("2026-06-05T19:18:39+00:00"));
    }
}
