//! Whatever order cards, groups and address books come, change and go in,
//! the nodes are the ones a run from nothing makes: `World` checks that
//! after each change.

use std::collections::BTreeSet;

use datalib_etl_contacts::ingest::schema_raw::{contact_pk, full_ddl};
use datalib_etl_contacts_render::{ids, organize::Contacts};
use datalib_etl_organize_replay::World;
use serde_json::{json, Value};

const BRIDGE: &str = "acct!/books/bridge/";
const READY_ROOM: &str = "acct!/books/ready-room/";
const GOOGLE: &str = "google!people/1701/connections";

async fn world() -> World<Contacts> {
    let source = Contacts {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn book(id: &str, name: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO addressbooks (id, account_id, href, display_name) \
         VALUES ('{id}', 'acct', '/', '{name}')"
    )
}

/// A row whose card is `lines`, `UID` and all.
fn vcard(book: &str, uid: &str, lines: &[&str]) -> String {
    let text = format!("BEGIN:VCARD\n{}\nEND:VCARD\n", lines.join("\n"));
    format!(
        "INSERT OR REPLACE INTO contacts (id, addressbook_id, uid, href, payload) \
         VALUES ('{}', '{book}', '{uid}', '/', jsonb({}))",
        contact_pk(book, uid),
        quoted(&json!({ "vcard": text }).to_string()),
    )
}

fn picard(name: &str) -> String {
    let name = format!("FN:{name}");
    let lines = ["UID:picard", &name, "EMAIL:picard@enterprise.test"];
    vcard(BRIDGE, "picard", &lines)
}

fn senior_staff(name: &str) -> String {
    let lines = [
        "UID:staff",
        &format!("FN:{name}"),
        "X-ADDRESSBOOKSERVER-KIND:group",
        "X-ADDRESSBOOKSERVER-MEMBER:urn:uuid:picard",
        "X-ADDRESSBOOKSERVER-MEMBER:mailto:q@continuum.test",
    ];
    vcard(BRIDGE, "staff", &lines)
}

fn page(world: &World<Contacts>, uid: &str) -> String {
    world.page(&ids::contact("tng", uid).uuid)
}

fn strings<const N: usize>(of: [&str; N]) -> BTreeSet<String> {
    of.map(String::from).into()
}

/// A group's page names its members as their cards do and a card's names
/// its groups, whichever came first and whichever is renamed; a member that
/// is no card is listed as the group writes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_and_its_members_name_each_other() {
    let world = world().await;
    let first = world
        .after(&[&senior_staff("Senior Staff"), &book(BRIDGE, "Bridge")])
        .await;
    let group = "Contact Group Senior Staff < Bridge";
    assert_eq!(first, strings(["Address Book Bridge", group]));
    assert!(page(&world, "staff").contains("- urn:uuid:picard\n- mailto:q@continuum.test"));

    let made = world.after(&[&picard("Locutus")]).await;
    let filed = "Locutus @ Senior Staff";
    assert!(made.contains(filed), "{made:?}");
    let members = "- [Locutus](mailto:picard@enterprise.test";
    assert!(page(&world, "staff").contains(members));

    world.after(&[&picard("Jean-Luc Picard")]).await;
    assert!(page(&world, "staff").contains("- [Jean-Luc Picard]"));
    world.after(&[&senior_staff("Away Team")]).await;
    assert!(page(&world, "picard").contains("Away Team"));

    let left = world
        .after(&["DELETE FROM contacts WHERE uid = 'staff'"])
        .await;
    let card = "Contact Jean-Luc Picard < Bridge";
    assert_eq!(left, strings(["Address Book Bridge", card]));
    assert!(!page(&world, "picard").contains("Away Team"));
}

/// A `UID` two address books hold is one card, in the first and filed under
/// the other. A copy that says the same leaves no note; one that differs
/// does, by its book's name. Its id outlives the first book.
#[tokio::test(flavor = "multi_thread")]
async fn a_uid_two_books_hold_is_one_card() {
    let world = world().await;
    let copy = |lines: &[&str]| vcard(READY_ROOM, "picard", lines);
    let same = copy(&["UID:picard", "FN:Picard", "EMAIL:picard@enterprise.test"]);
    let made = world
        .after(&[
            &book(BRIDGE, "Bridge"),
            &book(READY_ROOM, "Ready room"),
            &same,
            &picard("Picard"),
        ])
        .await;
    assert!(made.contains("Contact Picard < Bridge"), "{made:?}");
    assert!(made.contains("Picard @ Ready room"), "{made:?}");
    let note = "holds this card too";
    assert!(!page(&world, "picard").contains(note));

    let admiral = copy(&["UID:picard", "FN:Picard", "TITLE:Admiral"]);
    world.after(&[&admiral]).await;
    assert!(page(&world, "picard").contains(&format!("Ready room {note}")));
    world.after(&[&book(READY_ROOM, "Quarters")]).await;
    assert!(page(&world, "picard").contains(&format!("Quarters {note}")));

    let gone = format!("DELETE FROM contacts WHERE addressbook_id = '{BRIDGE}'");
    let made = world.after(&[&gone]).await;
    assert!(made.contains("Contact Picard < Quarters"), "{made:?}");
    assert!(page(&world, "picard").contains("Admiral"));
}

/// A card with no `UID` is its book's, so another book's of the same
/// made-up id is another card. A category is a place in the book for as
/// long as a card names it.
#[tokio::test(flavor = "multi_thread")]
async fn a_category_is_a_place_in_its_book() {
    let world = world().await;
    let data = ["FN:Data", "CATEGORIES:myContacts,Bridge crew"];
    let made = world
        .after(&[
            &book(BRIDGE, "Bridge"),
            &book(READY_ROOM, "Ready room"),
            &vcard(BRIDGE, "name:data", &data),
            &vcard(READY_ROOM, "name:data", &["FN:Data"]),
        ])
        .await;
    let books = ["Address Book Bridge", "Address Book Ready room"];
    let cards = ["Contact Data < Bridge", "Contact Data < Ready room"];
    let category = ["Contact Group Bridge crew < Bridge", "Data @ Bridge crew"];
    let want = [books, cards, category].concat();
    assert_eq!(made, want.into_iter().map(String::from).collect());

    let made = world
        .after(&[&vcard(BRIDGE, "name:data", &["FN:Data"])])
        .await;
    assert_eq!(made, strings([books[0], books[1], cards[0], cards[1]]));
}

fn google(table: &str, name: &str, says: Value) -> String {
    format!(
        "INSERT OR REPLACE INTO {table} (id, addressbook_id, resource_name, payload) \
         VALUES ('{}', '{GOOGLE}', '{name}', jsonb({}))",
        contact_pk(GOOGLE, name),
        quoted(&says.to_string()),
    )
}

fn riker() -> String {
    let in_group = |g| json!({"contactGroupMembership": {"contactGroupResourceName": g}});
    let groups = ["contactGroups/5ea9", "contactGroups/starred"];
    let says = json!({
        "names": [{"displayName": "William Riker"}],
        "metadata": {"sources": [{"type": "CONTACT"}]},
        "memberships": groups.map(in_group),
    });
    google("google_people", "people/c1", says)
}

fn group(name: &str, called: &str, kind: &str) -> String {
    let says = json!({"groupType": kind, "formattedName": called});
    google("google_contact_groups", name, says)
}

/// A label is a page that lists who is in it, and Google's own groups are
/// places with none, however late the group comes. What is kept beside the
/// contact, its stamp, its photo and who is signed in, is followed too.
#[tokio::test(flavor = "multi_thread")]
async fn a_google_contact_is_filed_under_its_labels() {
    let world = world().await;
    let made = world.after(&[&book(GOOGLE, "Contacts"), &riker()]).await;
    let card = "Contact William Riker < Contacts";
    assert_eq!(made, strings(["Address Book Contacts", card]));

    let user = "USER_CONTACT_GROUP";
    let made = world
        .after(&[
            &group("contactGroups/5ea9", "Bridge crew", user),
            &group("contactGroups/starred", "Starred", "SYSTEM_CONTACT_GROUP"),
        ])
        .await;
    for want in ["William Riker @ Bridge crew", "William Riker @ Starred"] {
        assert!(made.contains(want), "{want} not in {made:?}");
    }
    let label = "contactGroups/5ea9";
    assert!(page(&world, label).contains("- William Riker"));

    let photo = world.keep(b"riker's face", "image/png").await;
    let person = contact_pk(GOOGLE, "people/c1");
    let edge = |blake3: &str| {
        format!(
            "INSERT OR REPLACE INTO google_photos (id, owner_id, name, blake3) \
             VALUES ('{person}#PROFILE/1c1', '{person}', 'PROFILE/1c1', '{blake3}')"
        )
    };
    let stamps = json!({"metadata": {"sources": [{"updateTime": "2369-04-01T10:00:00Z"}]}});
    let stamps = format!(
        "INSERT INTO google_people_bookkeeping (id, attempt_count, volatile_payload) \
         VALUES ('{person}', 1, jsonb('{stamps}'))"
    );
    let login = "INSERT INTO accounts (id, login) VALUES ('google', 'riker@enterprise.test')";
    world.after(&[&edge(&photo), &stamps, login]).await;
    let says = page(&world, "people/c1");
    for want in [
        "/ref/google_photos/PROFILE%2F1c1",
        "2369-04-01T10:00:00Z",
        "https://contacts.google.com/person/c1?authuser=riker%40enterprise.test",
    ] {
        assert!(says.contains(want), "{want} not in {says}");
    }

    world.after(&[&edge(&"ab".repeat(32))]).await;
    assert!(!page(&world, "people/c1").contains("google_photos"));
}

/// A photo a vCard carries is linked in the blob store. A row that does not
/// read is a problem, and the others are still shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_vcards_photo_is_the_stored_one() {
    let world = world().await;
    let photo = world.keep(b"picard's face", "image/png").await;
    let of = contact_pk(BRIDGE, "picard");
    world
        .after(&[
            &picard("Picard"),
            &format!("INSERT INTO contact_photos VALUES ('{of}#0', '{of}', 0, '{photo}')"),
            &format!(
                "INSERT INTO contacts (id, addressbook_id, uid, href, payload) \
                 VALUES ('bad', '{BRIDGE}', 'bad', '/', '{{')"
            ),
        ])
        .await;
    assert!(page(&world, "picard").contains(&format!("/data/tng/ingest/blob/{photo}")));
    assert_eq!(
        world.problems().await,
        strings(["undeserializable of contacts:bad"])
    );
}
