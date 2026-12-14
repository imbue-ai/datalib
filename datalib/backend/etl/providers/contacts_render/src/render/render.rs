//! Map parsed cards into `NormalizedContact`s and hand them to the shared
//! [`datalib_etl_contact_common`] renderer.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact, Photo};
use datalib_etl::progress::Progress;
use datalib_etl_contact_common::{
    card_node, chip_handle, render_all as cc_render_all, ContactDoc, ContactRenderProfile,
};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{keys_reading, RawRange, RenderUnit, RenderUnits};
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::problems::{Problem, Reason, Severity};

use datalib_etl_contacts::ingest::schema_raw::member_uid;

use super::ids;
use super::parse::{HeldPhotos, ParsedContact, ParsedContacts};
use datalib_schema::providers::Provider;

/// Bump when the rendered layout changes enough that every existing
/// contact doc needs re-rendering. Bumped to 2 when contacts adopted the
/// shared contact-common layout (uuid-named files, generic frontmatter,
/// richer grid-row search text); to 3 when `account` stopped carrying
/// the source name; to 4 when ids moved onto `datalib_id` under
/// the configured source and every row gained its backpointer — every uuid
/// moved; to 5 when labels came from `X-ABLabel` and every `TYPE`,
/// `CREATED` became `created_at`, and groups listed their members; to 7
/// when a card listed the groups it is in, and to 8 when its `CATEGORIES`
/// joined them; to 10 when a `+1` number without ten digits after the 1
/// stopped having a handle; to 12 when a card's photo reached the index
/// as the URL the app serves it at.
/// 13: a photo no browser draws has no URL.
/// 14: a card is its own conversation, filed under its address book as
/// the channel alone, with its first address and number in columns and
/// a group's members drawn as chips.
/// 16: a card's photo is linked where the blob store holds it, and one
/// the store lacks is a `blob_missing` problem.
/// 17: a group's card is a place in its address book, and a card is filed
/// under each group naming it and each of its categories.
/// 18: a category is keyed by its address book's id, which a rename of
/// the book keeps, not by the book's label.
/// 19: a card whose only name is a `tel:` number is titled by the number.
/// 20: a person with no handle is headed by a chip naming their page, and
/// a number with no country code is a term by its digits.
/// 21: each address book and category is emitted once, empty books too,
/// and a card carries none of them, nor its groups' own cards.
/// 22: a Google contact's photo is linked by its key.
/// 23: a card's photo is the one `contact_photos` names, which its card
/// declares it read.
/// 25: a card is keyed by its `UID` alone, not its address book's label,
/// so renaming or moving the book keeps every card's id; a `UID` two
/// books hold is one card, filed under both.
pub const RENDER_VERSION: u32 = 25;

/// Every card by `(address book, UID)`, for a group to name its members:
/// a group's `MEMBER` names a card in the group's own book.
type Cards<'a> = HashMap<(&'a str, &'a str), &'a ParsedContact>;

/// The groups naming each `(address book, UID)` as a member.
type Groups<'a> = HashMap<(&'a str, &'a str), Vec<&'a ParsedContact>>;

fn groups_by_member(contacts: &[ParsedContact]) -> Groups<'_> {
    let mut out: Groups = HashMap::new();
    for group in contacts.iter().filter(|c| c.is_group) {
        for uid in group.members.iter().filter_map(|m| member_uid(m)) {
            out.entry((group.book(), uid)).or_default().push(group);
        }
    }
    for groups in out.values_mut() {
        groups.sort_by(|a, b| {
            (a.display_name.as_deref(), &a.uid).cmp(&(b.display_name.as_deref(), &b.uid))
        });
        groups.dedup_by(|a, b| std::ptr::eq(*a, *b));
    }
    out
}

/// Every render unit a pass looked at — named first with nothing, then the
/// rendered ones with what they read — for the processor to declare.
pub fn render_all(
    parsed: &ParsedContacts,
    source_id: &str,
    progress: &Progress,
    range: RawRange<'_>,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderUnits> {
    let profile = |contact_kind: datalib_schema::kinds::Kind| ContactRenderProfile {
        provider: Provider::Contacts,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind,
        contact_entity_kind: ids::KIND_CONTACT,
        // Only a Google source says whose contacts these are.
        render_version: RENDER_VERSION,
    };
    let cards: Cards = parsed
        .contacts
        .iter()
        .map(|c| ((c.book(), c.uid.as_str()), c))
        .collect();
    let groups = groups_by_member(&parsed.contacts);
    let mut contacts: Vec<(bool, ContactDoc)> = parsed
        .contacts
        .iter()
        .map(|c| {
            (
                c.is_group,
                normalize(c, source_id, &cards, &groups, &parsed.held_photos),
            )
        })
        .collect();
    let group_profile = profile(crate::kinds::CONTACT_GROUP);
    let group_nodes: HashMap<(&str, &str), DataNodeRow> = parsed
        .contacts
        .iter()
        .zip(&contacts)
        .filter(|(c, _)| c.is_group)
        .map(|(c, (_, doc))| {
            let key = (c.book(), c.uid.as_str());
            (key, card_node(&group_profile, doc, source_id))
        })
        .collect();
    for (c, (_, doc)) in parsed.contacts.iter().zip(contacts.iter_mut()) {
        doc.groups = filed_under(c, source_id, &groups, &group_nodes);
    }
    let mut contacts = one_per_card(contacts);

    // What to render: the contacts the driver found stale, plus every
    // card that read a row the diff named. A card reads more than its own
    // row (the group cards naming it, the member cards it names), so the
    // row alone could never name its documents and the mapping goes
    // through each card's inputs.
    let forward = parsed.changed.as_ref().map(|changed| {
        keys_reading(
            changed,
            contacts
                .iter()
                .map(|(_, c)| (c.doc_uuid.as_str(), c.inputs.as_slice())),
        )
    });
    let render = range.narrow(forward.as_ref());
    let mut render_units: RenderUnits = render
        .iter()
        .flatten()
        .map(|key| RenderUnit {
            key: key.clone(),
            inputs: Vec::new(),
        })
        .collect();
    if let Some(render) = &render {
        contacts.retain(|(_, c)| render.contains(&c.doc_uuid));
    }
    let (groups, people): (Vec<_>, Vec<_>) = contacts.into_iter().partition(|(g, _)| *g);
    for (kind, cards) in [
        (datalib_etl_contact_common::kinds::CONTACT, people),
        (crate::kinds::CONTACT_GROUP, groups),
    ] {
        let cards: Vec<ContactDoc> = cards.into_iter().map(|(_, c)| c).collect();
        let summary = cc_render_all(&profile(kind), &cards, source_id, progress, on_doc_complete)?;
        render_units.extend(summary.render_units);
    }
    Ok(render_units)
}

/// One document per card. A `UID` two address books hold is one card: it
/// sits in the first book, is filed under the other and its groups, and
/// reads both copies' rows, so a change to either renders it again. A
/// copy that says something else of the person is not shown, and the
/// card's page says so.
fn one_per_card(cards: Vec<(bool, ContactDoc)>) -> Vec<(bool, ContactDoc)> {
    let mut out: Vec<(bool, ContactDoc)> = Vec::with_capacity(cards.len());
    let mut at: HashMap<String, usize> = HashMap::new();
    for (is_group, copy) in cards {
        let Some(&i) = at.get(&copy.doc_uuid) else {
            at.insert(copy.doc_uuid.clone(), out.len());
            out.push((is_group, copy));
            continue;
        };
        let card = &mut out[i].1;
        for input in copy.inputs {
            if !card.inputs.contains(&input) {
                card.inputs.push(input);
            }
        }
        let sits_in = card.address_book.as_ref().map(|b| b.uuid.clone());
        for node in copy.address_book.into_iter().chain(copy.groups) {
            let held = sits_in.as_ref() == Some(&node.uuid)
                || card.groups.iter().any(|g| g.uuid == node.uuid);
            if !held {
                card.groups.push(node);
            }
        }
        // Each book names its own groups, so the groups are not what the
        // copy says of the person.
        let says = |c: &NormalizedContact| NormalizedContact {
            groups: Vec::new(),
            ..c.clone()
        };
        if says(&copy.contact) != says(&card.contact) {
            card.problems.push(
                Problem::lossy_explained(
                    "one card per UID",
                    None,
                    &format!(
                        "{} holds this card too, and its copy says something else; that copy is not shown",
                        copy.group_label
                    ),
                )
                .severity(Severity::Info),
            );
        }
    }
    out
}

/// The groups a card is filed under: each group card naming it, as that
/// card describes itself, and each of its categories, a group with no card
/// of its own, in its address book.
fn filed_under(
    contact: &ParsedContact,
    source_id: &str,
    groups: &Groups,
    group_nodes: &HashMap<(&str, &str), DataNodeRow>,
) -> Vec<DataNodeRow> {
    let mut out: Vec<DataNodeRow> = groups
        .get(&(contact.book(), contact.uid.as_str()))
        .into_iter()
        .flatten()
        .filter_map(|g| group_nodes.get(&(g.book(), g.uid.as_str())))
        .cloned()
        .collect();
    let book = contact.book();
    for name in contact.categories.iter().filter_map(|c| category_name(c)) {
        let id = ids::category(source_id, book, &name);
        if out.iter().any(|n| n.uuid == id.uuid) {
            continue;
        }
        out.push(category_node(source_id, book, name));
    }
    out
}

/// An address book, a place. Each is emitted once
/// ([`containers`]), and a card only says it is there.
fn book_node(source_id: &str, book: &str, label: &str) -> DataNodeRow {
    DataNodeRow::new(
        ids::addressbook(source_id, book).uuid,
        source_id,
        crate::kinds::ADDRESS_BOOK,
    )
    .named(Some(label.to_string()))
    .upstream(ids::KIND_ADDRESSBOOK, book, None)
    .place()
}

/// A category a card names, a group with no card of its own: a place in
/// its address book, emitted once as an address book is.
fn category_node(source_id: &str, book: &str, name: String) -> DataNodeRow {
    let id = ids::category(source_id, book, &name);
    DataNodeRow::new(id.uuid, source_id, crate::kinds::CONTACT_GROUP)
        .named(Some(name))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// The render unit every address book and category is emitted under. A
/// category is read off the cards, so their tables are read too.
pub const CONTAINERS_RENDER_UNIT: &str = "address books and categories";
pub const CONTAINERS_READ: &[&str] = &[
    "addressbooks",
    "contacts",
    "google_people",
    "google_contact_groups",
];

/// Every address book the store lists, empty or not, as a contacts app
/// lists them, and each category a card names, in its address book. A
/// group with a card of its own is that card's document.
pub fn containers(parsed: &ParsedContacts, source_id: &str) -> Vec<DataNodeRow> {
    let mut out: BTreeMap<String, DataNodeRow> = BTreeMap::new();
    let mut add = |node: DataNodeRow| {
        out.entry(node.uuid.clone()).or_insert(node);
    };
    for c in &parsed.contacts {
        let book = c
            .addressbook_id
            .as_deref()
            .map(|b| book_node(source_id, b, &c.addressbook));
        let at = book
            .as_ref()
            .map_or_else(Lineage::top, |b| Lineage::top().below(b));
        let in_book = c.book();
        for name in c.categories.iter().filter_map(|c| category_name(c)) {
            add(category_node(source_id, in_book, name).under(&at));
        }
        if let Some(book) = book {
            add(book);
        }
    }
    for (id, label) in &parsed.addressbooks {
        add(book_node(source_id, id, label));
    }
    out.into_values().collect()
}

fn normalize(
    contact: &ParsedContact,
    source_id: &str,
    cards: &Cards,
    groups: &Groups,
    held_photos: &HeldPhotos,
) -> ContactDoc {
    let id = contact.identity(source_id);
    let kind = if contact.is_group {
        ContactKind::Group
    } else {
        ContactKind::Person
    };
    let mut person = NormalizedContact::new(source_id, id.natural_key.clone(), kind);
    let mut inputs = contact.inputs.clone();
    // The group's name is on this page, and its card is where the
    // membership lives: a member added or dropped re-renders this card.
    let mut group_names: Vec<String> = Vec::new();
    for group in groups
        .get(&(contact.book(), contact.uid.as_str()))
        .into_iter()
        .flatten()
    {
        inputs.extend(group.inputs.iter().cloned());
        group_names.push(
            group
                .display_name
                .clone()
                .unwrap_or_else(|| group.uid.clone()),
        );
    }
    group_names.extend(contact.categories.iter().filter_map(|c| category_name(c)));
    let mut seen = std::collections::HashSet::new();
    group_names.retain(|name| seen.insert(name.clone()));
    person.groups = group_names;
    let mut member_handles = Vec::new();
    for member in &contact.members {
        let uid = member_uid(member).unwrap_or(member);
        let card = cards.get(&(contact.book(), uid));
        // The member's name and handle are part of this page, so its card
        // is an input.
        inputs.extend(card.iter().flat_map(|c| c.inputs.iter().cloned()));
        let name = card
            .and_then(|c| c.display_name.clone())
            .unwrap_or_else(|| member.clone());
        person.members.push(name);
        member_handles.push(card.and_then(|c| member_handle(c)));
    }
    person.names = contact
        .display_name
        .iter()
        .chain(&contact.other_names)
        .cloned()
        .collect();
    person.org = (!contact.org.is_empty()).then(|| contact.org.join(" — "));
    person.title = contact.title.clone();
    person.handles = [contact.emails.as_slice(), &contact.phones].concat();
    person.details = contact.details.clone();
    person.note = contact.note.clone();
    person.created_at = contact
        .created
        .as_deref()
        .and_then(datalib_time::coerce_record_stamp);
    // vCard `REV` is the revision stamp. Fastmail emits *basic* ISO
    // 8601 (`20260605T191839Z`), which isn't RFC 3339 and would be
    // rejected at `DatalibNode::build`; coerce it (already-valid values
    // pass through).
    person.modified_at = contact
        .revision
        .as_deref()
        .and_then(datalib_time::coerce_record_stamp);
    person.source_url = contact.source_url.clone();
    let mut problems = Vec::new();
    person.photo = match (&contact.photo, &contact.photo_url) {
        (Some(hash), _) => {
            let held = held_photos.photo(hash, contact.photo_source.as_deref());
            if held.is_none() {
                problems.push(Problem::field("photo", Reason::BlobMissing, hash));
            }
            held
        }
        (None, Some(url)) => Some(Photo::Url(url.clone())),
        (None, None) => None,
    };
    ContactDoc {
        contact: person,
        doc_uuid: id.uuid,
        group_label: contact.addressbook.clone(),
        address_book: contact
            .addressbook_id
            .as_deref()
            .map(|book| book_node(source_id, book, &contact.addressbook)),
        // The groups are known once every card is: `render_all` files it.
        groups: Vec::new(),
        member_handles,
        upstream_account: None,
        inputs,
        problems,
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

/// The handle a member's card is drawn by on its group's page, by the rule
/// its own page's heading follows.
fn member_handle(card: &ParsedContact) -> Option<Handle> {
    let first = |handles: &[ContactHandle]| handles.first().map(|h| h.value.clone());
    chip_handle(
        first(&card.emails).as_deref(),
        first(&card.phones).as_deref(),
    )
    .or_else(|| {
        let mut all = card.emails.iter().chain(&card.phones);
        all.find_map(|h| h.handle.clone())
    })
}

/// Every row's `source_label`: the product a card is opened in, whatever
/// the source is called.
pub const SOURCE_LABEL: &str = "Contacts";

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_contact_schema::Detail;
    use datalib_etl_contact_common::field_rows;
    use datalib_etl_render::inputs::Input;

    fn email(value: &str) -> ContactHandle {
        ContactHandle::email(Some("work".into()), value)
    }

    fn sample() -> ParsedContact {
        ParsedContact {
            inputs: Vec::new(),
            uid: "tng-picard".to_string(),
            uid_is_its_own: true,
            addressbook: "Bridge".to_string(),
            addressbook_id: Some("acct!/books/bridge/".to_string()),
            display_name: Some("Jean-Luc Picard".to_string()),
            other_names: Vec::new(),
            revision: Some("2370-04-15T00:00:00Z".to_string()),
            created: None,
            is_group: false,
            members: Vec::new(),
            categories: Vec::new(),
            emails: vec![email("jlp@enterprise")],
            phones: vec![ContactHandle::phone(Some("work".into()), "+1-555")],
            details: vec![Detail::new("Address (work)", "Ready Room, Deck 1")],
            org: vec!["Starfleet".to_string(), "USS Enterprise".to_string()],
            title: Some("Captain".to_string()),
            note: Some("Make it so.".to_string()),
            photo: None,
            photo_url: None,
            photo_source: None,
            source_url: None,
        }
    }

    /// Every address book the store lists is emitted, an empty one too, and
    /// each category a card names sits in the card's book; a card carries
    /// neither.
    #[test]
    fn every_address_book_and_category_is_emitted_once() {
        let mut card = sample();
        card.categories = vec!["Senior staff".into(), "myContacts".into()];
        let parsed = ParsedContacts {
            contacts: vec![card.clone(), sample()],
            addressbooks: vec![
                ("acct!/books/bridge/".into(), "Bridge".into()),
                ("acct!/books/ten-forward/".into(), "Ten Forward".into()),
            ],
            ..ParsedContacts::default()
        };
        let bridge = ids::addressbook("tng", "acct!/books/bridge/").uuid;
        let ten_forward = ids::addressbook("tng", "acct!/books/ten-forward/").uuid;
        let staff = ids::category("tng", "acct!/books/bridge/", "Senior staff").uuid;
        let mut got: Vec<_> = containers(&parsed, "tng")
            .into_iter()
            .map(|n| (n.uuid.clone(), n.parent_uuid.clone(), n.name.clone()))
            .collect();
        got.sort();
        let mut want = vec![
            (bridge.clone(), None, Some("Bridge".to_string())),
            (ten_forward, None, Some("Ten Forward".to_string())),
            (staff, Some(bridge), Some("Senior staff".to_string())),
        ];
        want.sort();
        assert_eq!(got, want);
        let doc = normalize(
            &card,
            "tng",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        assert!(doc.address_book.is_some());
    }

    /// A card's photo the blob store holds is that stored photo; one it
    /// lacks leaves the card without a photo and with a `blob_missing`
    /// problem, so its absence is never silent.
    #[test]
    fn a_cards_photo_is_the_stored_one_or_a_problem() {
        let hash = "ab".repeat(32);
        let mut card = sample();
        card.photo = Some(hash.clone());
        let stored = Photo::Stored {
            step: "tng_contacts/ingest".into(),
            blake3: hash.clone(),
            content_type: "image/png".into(),
        };
        let held = HeldPhotos {
            step: "tng_contacts/ingest".into(),
            by_hash: HashMap::from([(
                hash.clone(),
                datalib_etl::blob_cas::Described {
                    blake3: hash.clone(),
                    byte_len: 3,
                    content_type: Some("image/png".into()),
                },
            )]),
        };
        let n = normalize(&card, "tng_contacts", &Cards::new(), &Groups::new(), &held);
        assert_eq!(n.contact.photo, Some(stored));
        assert!(n.problems.is_empty());

        // A Google contact's photo is linked by its key on `google_photos`.
        let mut google = card.clone();
        google.photo_source = Some("PROFILE/1c1".into());
        let n = normalize(
            &google,
            "tng_contacts",
            &Cards::new(),
            &Groups::new(),
            &held,
        );
        assert_eq!(
            n.contact.photo,
            Some(Photo::Keyed {
                step: "tng_contacts/ingest".into(),
                edge: "google_photos".into(),
                file: "PROFILE/1c1".into(),
                content_type: "image/png".into(),
            })
        );

        let n = normalize(
            &card,
            "tng_contacts",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        assert_eq!(n.contact.photo, None);
        let reasons: Vec<Reason> = n.problems.iter().map(|p| p.reason).collect();
        assert_eq!(reasons, [Reason::BlobMissing]);
    }

    #[test]
    fn normalize_maps_fields_uuids_and_stamps() {
        let n = normalize(
            &sample(),
            "tng_contacts",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        assert_eq!(n.doc_uuid, ids::contact("tng_contacts", "tng-picard").uuid);
        assert_eq!(n.group_label, "Bridge");
        assert_eq!(n.contact.name(), Some("Jean-Luc Picard"));
        assert_eq!(n.contact.key, "tng-picard");
        assert_eq!(n.upstream_account, None);
        assert_eq!(n.contact.created_at, None, "this card has no CREATED");
        assert_eq!(
            n.contact.modified_at.as_deref(),
            Some("2370-04-15T00:00:00Z")
        );
        // Org parts become ` — `; typed labels.
        assert_eq!(n.contact.org.as_deref(), Some("Starfleet — USS Enterprise"));
        let rows = field_rows(&n.contact);
        let labels: Vec<(&str, Option<&str>)> = rows
            .iter()
            .map(|r| (r.label.as_str(), r.qualifier.as_deref()))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("Email", Some("work")),
                ("Phone", Some("work")),
                ("Address", Some("work")),
                ("Note", None)
            ]
        );
        assert_eq!(rows[2].value, "Ready Room, Deck 1");
    }

    /// A card's text goes to contact-common as the card has it, markup
    /// and line breaks included: contact-common escapes it where it
    /// becomes the page, which a `<br>` added here would defeat.
    #[test]
    fn a_note_in_markup_is_handed_on_as_typed() {
        let mut c = sample();
        c.note = Some("<script>x</script> & co\nsecond line".to_string());
        let n = normalize(
            &c,
            "tng_contacts",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        assert_eq!(
            n.contact.note.as_deref(),
            Some("<script>x</script> & co\nsecond line")
        );
    }

    // Fastmail exports the vCard `REV` in *basic* ISO 8601 (no separators,
    // e.g. `20260605T191839Z`). That string is not RFC 3339, so flowing it
    // straight into `modified_at` makes `DatalibNode::build` reject the row and drops
    // the contact's `.datalib_nodes.json`. Normalize must canonicalize it to an
    // explicit-offset RFC 3339 stamp the grid accepts.
    #[test]
    fn normalize_canonicalizes_basic_iso_rev() {
        let mut c = sample();
        c.revision = Some("20260605T191839Z".to_string());
        let n = normalize(
            &c,
            "fastmail_contacts",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        assert_eq!(
            n.contact.modified_at.as_deref(),
            Some("2026-06-05T19:18:39+00:00")
        );
        // The grid's own contract must accept it.
        datalib_time::validate_iso_offset(n.contact.modified_at.as_deref().unwrap())
            .expect("normalized modified_at must satisfy DatalibNode's RFC 3339 contract");
    }

    /// A group card lists its members by name, each with the handle its
    /// chip is drawn by where its card has one, and a renamed member
    /// re-renders the group because the member's row is its input.
    #[test]
    fn a_group_names_its_members_and_reads_their_rows() {
        let picard = ParsedContact {
            inputs: vec![Input::new("contacts", "row-picard")],
            emails: vec![email("jlp@enterprise.test")],
            ..sample()
        };
        let group = ParsedContact {
            uid: "tng-senior-staff".to_string(),
            display_name: Some("Senior Staff".to_string()),
            created: Some("23700101T000000Z".to_string()),
            is_group: true,
            members: vec![
                "urn:uuid:tng-picard".to_string(),
                "urn:uuid:tng-q".to_string(),
            ],
            emails: Vec::new(),
            phones: Vec::new(),
            details: Vec::new(),
            org: Vec::new(),
            title: None,
            note: None,
            inputs: vec![Input::new("contacts", "row-group")],
            ..sample()
        };
        let cards: Cards = [((picard.book(), "tng-picard"), &picard)]
            .into_iter()
            .collect();
        let n = normalize(
            &group,
            "tng_contacts",
            &cards,
            &Groups::new(),
            &HeldPhotos::default(),
        );
        assert_eq!(n.contact.members, ["Jean-Luc Picard", "urn:uuid:tng-q"]);
        let handles: Vec<Option<&str>> = n
            .member_handles
            .iter()
            .map(|h| h.as_ref().map(|h| h.as_str()))
            .collect();
        assert_eq!(handles, [Some("email:jlp@enterprise.test"), None]);
        assert_eq!(
            n.contact.created_at.as_deref(),
            Some("2370-01-01T00:00:00+00:00")
        );
        assert_eq!(n.contact.kind, ContactKind::Group);
        let rows: Vec<&str> = n.inputs.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(rows, vec!["row-group", "row-picard"]);
    }

    /// A card lists the groups it is in, first, and reads each group's
    /// row: dropping it from a group re-renders it.
    #[test]
    fn a_member_lists_its_groups_and_reads_their_rows() {
        let picard = ParsedContact {
            inputs: vec![Input::new("contacts", "row-picard")],
            ..sample()
        };
        let group = |uid: &str, name: &str| ParsedContact {
            uid: uid.to_string(),
            display_name: Some(name.to_string()),
            is_group: true,
            members: vec!["urn:uuid:tng-picard".to_string()],
            inputs: vec![Input::new("contacts", format!("row-{uid}"))],
            ..sample()
        };
        let contacts = vec![
            picard,
            group("g2", "Senior Staff"),
            group("g1", "Away Team"),
        ];
        let groups = groups_by_member(&contacts);
        let n = normalize(
            &contacts[0],
            "tng_contacts",
            &Cards::new(),
            &groups,
            &HeldPhotos::default(),
        );
        assert_eq!(n.contact.groups, vec!["Away Team", "Senior Staff"]);
        let rows: Vec<&str> = n.inputs.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(rows, vec!["row-picard", "row-g1", "row-g2"]);
    }

    /// Google's labels arrive as `CATEGORIES`; they list beside the
    /// groups, `starred` reads as a star, `myContacts` (every contact has
    /// it) not at all, and a name both a group card and a category give
    /// lists once.
    #[test]
    fn categories_list_beside_the_groups() {
        let mut c = sample();
        c.categories = vec![
            "myContacts".to_string(),
            "starred".to_string(),
            "Bridge crew".to_string(),
            "Away Team".to_string(),
        ];
        let away = ParsedContact {
            uid: "g1".to_string(),
            display_name: Some("Away Team".to_string()),
            is_group: true,
            members: vec!["urn:uuid:tng-picard".to_string()],
            ..sample()
        };
        let contacts = vec![c, away];
        let groups = groups_by_member(&contacts);
        let n = normalize(
            &contacts[0],
            "tng_contacts",
            &Cards::new(),
            &groups,
            &HeldPhotos::default(),
        );
        let listed: Vec<&str> = n.contact.groups.iter().map(String::as_str).collect();
        assert_eq!(listed, vec!["Away Team", "Starred", "Bridge crew"]);
    }

    /// A category is keyed by its address book's id, so renaming the book
    /// keeps every category in it; a card that names no book keys it by
    /// the book's label.
    #[test]
    fn a_category_keeps_its_node_when_its_address_book_is_renamed() {
        let card = |label: &str, book: Option<&str>| ParsedContact {
            addressbook: label.to_string(),
            addressbook_id: book.map(str::to_string),
            categories: vec!["Bridge crew".to_string()],
            ..sample()
        };
        let category = |c: &ParsedContact| {
            filed_under(c, "tng_contacts", &Groups::new(), &HashMap::new())
                .into_iter()
                .find(|n| n.name.as_deref() == Some("Bridge crew"))
                .expect("filed under its category")
                .uuid
        };
        let before = category(&card("Bridge", Some("acct!/books/bridge/")));
        let after = category(&card("Command crew", Some("acct!/books/bridge/")));
        assert_eq!(before, after);
        assert_eq!(
            before,
            ids::category("tng_contacts", "acct!/books/bridge/", "Bridge crew").uuid
        );
        assert_eq!(
            category(&card("Bridge", None)),
            ids::category("tng_contacts", "Bridge", "Bridge crew").uuid
        );
    }

    /// A card's address book is a place keyed by the raw store's
    /// `addressbooks` id, which a rename keeps, and named by its label.
    #[test]
    fn a_card_names_its_address_book_by_the_id_a_rename_keeps() {
        let n = normalize(
            &sample(),
            "tng_contacts",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        let book = n.address_book.expect("the card is in an address book");
        assert_eq!(
            book.uuid,
            ids::addressbook("tng_contacts", "acct!/books/bridge/").uuid
        );
        assert_eq!(book.upstream_id.as_deref(), Some("acct!/books/bridge/"));
        assert_eq!(book.name.as_deref(), Some("Bridge"));
        assert!(book.is_place);
    }

    fn doc(c: &ParsedContact) -> (bool, ContactDoc) {
        let n = normalize(
            c,
            "tng_contacts",
            &Cards::new(),
            &Groups::new(),
            &HeldPhotos::default(),
        );
        (c.is_group, n)
    }

    /// Renaming an address book, or a `.vcf` file's book moving, re-keyed
    /// every card in it while a card's id was minted from the book's
    /// label. A card with its own `UID` keeps its id in any book; one
    /// whose `UID` its download made up is keyed in its book.
    #[test]
    fn a_card_keeps_its_id_when_its_address_book_is_renamed_or_moved() {
        let in_book = |label: &str, book: &str, own: bool| ParsedContact {
            addressbook: label.to_string(),
            addressbook_id: Some(book.to_string()),
            uid_is_its_own: own,
            ..sample()
        };
        let id = |c: ParsedContact| doc(&c).1.doc_uuid;
        let before = id(in_book("Bridge", "acct!/books/bridge/", true));
        assert_eq!(
            before,
            id(in_book("Main bridge", "acct!/books/bridge/", true))
        );
        assert_eq!(before, id(in_book("Bridge", "local!Bridge.vcf", true)));
        let made_up = id(in_book("Bridge", "local!Bridge.vcf", false));
        assert_ne!(made_up, before);
        assert_ne!(
            made_up,
            id(in_book("Bridge", "local!Ship/Bridge.vcf", false))
        );
    }

    /// Two books holding one `UID` mint one id, and the render's load
    /// refuses two documents of one id: the card is one document, in the
    /// first book, filed under the second, reading both copies' rows. A
    /// copy saying the same thing leaves no note; one saying something
    /// else leaves one, since what it says is not shown.
    #[test]
    fn a_uid_two_books_hold_is_one_card_filed_under_both() {
        let copy = |label: &str, book: &str| ParsedContact {
            addressbook: label.to_string(),
            addressbook_id: Some(book.to_string()),
            inputs: vec![
                Input::new("contacts", format!("{book}#tng-picard")),
                Input::new("addressbooks", book),
            ],
            ..sample()
        };
        let bridge = copy("Bridge", "acct!/books/bridge/");
        let ready_room = copy("Ready room", "acct!/books/ready-room/");
        let one = one_per_card(vec![doc(&bridge), doc(&ready_room)]);
        assert_eq!(one.len(), 1);
        let card = &one[0].1;
        assert_eq!(
            card.address_book.as_ref().map(|b| b.uuid.clone()),
            Some(ids::addressbook("tng_contacts", "acct!/books/bridge/").uuid)
        );
        let filed: Vec<String> = card.groups.iter().map(|g| g.uuid.clone()).collect();
        assert_eq!(
            filed,
            vec![ids::addressbook("tng_contacts", "acct!/books/ready-room/").uuid]
        );
        assert_eq!(card.inputs.len(), 4, "both copies' rows: {:?}", card.inputs);
        assert!(card.problems.is_empty());

        let other = ParsedContact {
            title: Some("Admiral".to_string()),
            ..ready_room
        };
        let one = one_per_card(vec![doc(&bridge), doc(&other)]);
        let notes: Vec<(&str, Option<Severity>)> = one[0]
            .1
            .problems
            .iter()
            .map(|p| (p.sample.as_str(), p.severity))
            .collect();
        assert_eq!(
            notes,
            vec![(
                "Ready room holds this card too, and its copy says something else; that copy is not shown",
                Some(Severity::Info)
            )]
        );
    }
}
