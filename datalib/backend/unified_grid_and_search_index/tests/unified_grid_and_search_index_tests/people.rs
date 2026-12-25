//! Who the index says a handle is, read from the cards the documents
//! carried and the names their rows showed: written the way the step
//! writes it, read through the repo.

use std::collections::BTreeMap;
use std::sync::Arc;

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_render::grid_index::{apply_one, seal, RenderedDocument, WriteLock};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::providers::Provider;
use datalib_schema::row_people::{PersonRole, RowPerson};
use datalib_unified_grid_and_search_index::dolt_repo::{
    DoltRepo, AUTHORED_SQL, CONTACT_PAGES_SQL, FULL_NUMBERS_SQL, PEOPLE_SQL, SAME_DIGITS_SQL,
    SHOWN_SQL,
};
use datalib_unified_grid_and_search_index::people::{Counted, People};
use datalib_unified_grid_and_search_index::places::Key;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use datalib_uri::library::source_data_uuid;

use crate::dolt_backend_integration::{order, unique_db_path, writer};
use datalib_sql::{test_sql_id, Sql};

const RIKER: &str = "email:riker@enterprise.org";
const TROI: &str = "email:troi@enterprise.org";

fn record(address: &str, names: &[&str]) -> NormalizedContact {
    let mut c = NormalizedContact::new("mail", format!("email:{address}"), ContactKind::Person);
    c.names = names.iter().map(|n| n.to_string()).collect();
    c.handles = vec![ContactHandle::email(None, address)];
    c
}

/// `md` with `n` messages `handle` wrote in it under `name`, the newest
/// at `at`.
fn wrote(
    mut md: RenderedDocument,
    handle: &str,
    name: &str,
    n: usize,
    at: &str,
) -> RenderedDocument {
    let document = md.document_uuid.clone();
    for i in 0..n {
        let uuid = format!("{document}-{handle}-{i}");
        let row = DatalibNode::builder()
            .uuid(uuid.as_str())
            .provider(Provider::Email)
            .kind(datalib_schema::kinds::Kind::new("Email"))
            .source_label("Mail")
            .created_at(Some(
                if i + 1 == n {
                    at
                } else {
                    "2300-01-01T00:00:00+00:00"
                }
                .to_string(),
            ))
            .author_handle(Some(handle.to_string()))
            .author(Some(name.to_string()))
            .words("")
            .document_uuid(Some(document.clone()))
            .build()
            .expect("a valid row");
        md.rows.push(row);
    }
    md
}

/// `md` with its own row addressed to `handle`, shown as `name`.
fn addressed(mut md: RenderedDocument, handle: &str, name: &str) -> RenderedDocument {
    let to = RowPerson::new(PersonRole::To, Some(handle.to_string()), Some(name)).unwrap();
    md.rows[0].add_people([to]).unwrap();
    md
}

fn document(uuid: &str, contact: Option<NormalizedContact>) -> RenderedDocument {
    let row = DatalibNode::builder()
        .uuid(uuid)
        .provider(Provider::Email)
        .kind(datalib_schema::kinds::Kind::new("Email Thread"))
        .source_label("Mail")
        .is_document(true)
        .created_at(Some("2369-01-01T10:00:00+00:00".to_string()))
        .item_count(Some(1))
        .words("")
        .document_uuid(Some(uuid.to_string()))
        .build()
        .expect("a valid row");
    RenderedDocument {
        heading: None,
        document_uuid: uuid.to_string(),
        source_id: "mail".into(),
        render_unit_key: None,
        render_version: 1,
        rows: vec![row],
        sections: Vec::new(),
        front: Default::default(),
        edges: Vec::new(),
        contact: contact.map(Box::new),
        filings: Vec::new(),
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    }
}

async fn index_of(documents: &[RenderedDocument]) -> (DoltRepo, sqlx::SqlitePool) {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    let pool = writer(&root).await;
    let lock = WriteLock::for_index(pool.clone());
    for md in documents {
        apply_one(&lock, md).await.expect("apply a document");
    }
    seal(&lock).await.expect("seal");
    (DoltRepo::open(root).await.expect("open the repo"), pool)
}

async fn people(repo: &DoltRepo, handles: &[&str]) -> BTreeMap<String, Vec<Counted>> {
    asked(repo, handles, &[]).await.people
}

async fn asked(repo: &DoltRepo, handles: &[&str], pages: &[&str]) -> People {
    let owned = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let rows = repo.people(&owned(handles), &owned(pages)).await;
    People::of(rows.expect("people"))
}

/// A message whose record has only its writer's handle is shown, sorted and
/// grouped under the name on their card, its own source's before another's,
/// and its preview names whoever it mentions the same way.
#[tokio::test]
async fn a_row_with_a_handle_alone_reads_as_the_name_on_the_card() {
    let card = |source: &str, address: &str, name: &str| {
        let mut c = record(address, &[name]);
        c.source_id = source.into();
        let mut md = document(&format!("card-{source}-{address}"), Some(c));
        md.source_id = source.into();
        md
    };
    let said = |uuid: &str, handle: &str, text: String| {
        let mut md = wrote(
            document(uuid, None),
            handle,
            "",
            1,
            "2369-01-01T10:00:00+00:00",
        );
        md.rows[1].author = None;
        md.rows[1].preview = text;
        md
    };
    let troi = datalib_handle::Handle::parse(TROI).unwrap().in_text();
    let nobody = datalib_handle::Handle::email("q@continuum.test").unwrap();
    let (repo, _w) = index_of(&[
        card("abook", "riker@enterprise.org", "William Riker"),
        card("mail", "riker@enterprise.org", "Number One"),
        card("abook", "troi@enterprise.org", "Deanna Troi"),
        said(
            "t-1",
            RIKER,
            format!("Hail {troi} and {}", nobody.in_text()),
        ),
        said("t-2", TROI, "Aye".into()),
        said("t-3", nobody.as_str(), "Tut".into()),
    ])
    .await;
    let listed = repo
        .ordered_uuids(&parse_query("kind:Email"), &order("author:asc"), &[])
        .await
        .unwrap();
    let rows = repo.rows_by_uuids(&listed.uuids).await.unwrap();
    let shown: Vec<(&str, &str)> = rows
        .iter()
        .map(|r| (r.author.as_str(), r.snippet.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("Deanna Troi", "Aye"),
            ("Number One", "Hail Deanna Troi and q@continuum.test"),
            ("", "Tut"),
        ]
    );
}

/// A person in many documents is one answer per source, its names those
/// the rows showed, and how much they wrote is the grid's rows by their
/// handle in that source: the one count, which `from:` finds too. Someone
/// who wrote nothing has no count.
#[tokio::test]
async fn a_person_is_counted_from_the_rows_they_wrote() {
    let (repo, _w) = index_of(&[
        wrote(
            document("t-1", None),
            RIKER,
            "Will Riker",
            2,
            "2369-01-01T10:00:00+00:00",
        ),
        wrote(
            document("t-2", None),
            RIKER,
            "Will Riker",
            3,
            "2369-05-01T10:00:00+00:00",
        ),
        wrote(
            document("t-3", None),
            RIKER,
            "Number One",
            4,
            "2369-03-01T10:00:00+00:00",
        ),
        addressed(document("t-4", None), RIKER, "Will Riker"),
        addressed(document("t-5", None), TROI, "Deanna Troi"),
        addressed(document("t-6", None), TROI, "Deanna Troi"),
    ])
    .await;
    let got = people(&repo, &[RIKER, TROI, "email:nobody@enterprise.org"]).await;
    assert_eq!(got.keys().collect::<Vec<_>>(), [RIKER, TROI]);
    let riker = &got[RIKER];
    assert_eq!(riker.len(), 1, "one per source: {riker:?}");
    assert_eq!(riker[0].contact.names, ["Will Riker", "Number One"]);
    let seen = riker[0].seen.as_ref().expect("a count");
    assert_eq!(seen.items, 9);
    assert!(
        seen.last_at
            .as_deref()
            .is_some_and(|at| at.starts_with("2369-05-01")),
        "{seen:?}"
    );
    assert_eq!(got[TROI].len(), 1);
    assert_eq!(got[TROI][0].contact.names, ["Deanna Troi"]);
    assert_eq!(got[TROI][0].seen, None);
}

/// What a person wrote under counts before what others called them: four
/// messages as "Number One" outrank five threads addressed to "Will
/// Riker", so nobody can rename a person by writing to them.
#[tokio::test]
async fn a_name_written_under_comes_before_one_only_others_used() {
    let mut documents: Vec<RenderedDocument> = (0..5)
        .map(|i| addressed(document(&format!("t-{i}"), None), RIKER, "Will Riker"))
        .collect();
    documents.push(wrote(
        document("t-9", None),
        RIKER,
        "Number One",
        4,
        "2369-01-01T10:00:00+00:00",
    ));
    let (repo, _w) = index_of(&documents).await;
    assert_eq!(
        people(&repo, &[RIKER]).await[RIKER][0].contact.names,
        ["Number One", "Will Riker"]
    );
}

/// The handles a source's documents name as their account's are `me`
/// there, and one person: asking for either gives both, marked as the
/// account.
#[tokio::test]
async fn a_documents_account_handles_are_one_person() {
    let mut chat = wrote(
        document("t-1", None),
        "me:self",
        "Me",
        2,
        "2369-01-01T10:00:00+00:00",
    );
    let handles = [
        datalib_handle::Handle::me(),
        datalib_handle::Handle::email("picard@enterprise.org").unwrap(),
    ];
    let own_row = chat
        .rows
        .iter_mut()
        .find(|r| r.uuid == chat.document_uuid)
        .unwrap();
    own_row
        .add_people(datalib_etl_render::grid_index::account_people(&handles))
        .unwrap();
    let (repo, w) = index_of(&[chat]).await;
    let mut accounts: Vec<(String, String)> =
        datalib_sql::test_sql!("SELECT handle, source_id FROM account_handles")
            .query_as()
            .fetch_all(&w)
            .await
            .unwrap();
    accounts.sort();
    assert_eq!(
        accounts,
        [
            (
                "email:picard@enterprise.org".to_string(),
                "mail".to_string()
            ),
            ("me:self".to_string(), "mail".to_string()),
        ]
    );
    let picard = "email:picard@enterprise.org";
    let got = people(&repo, &["me:self", picard]).await;
    for handle in ["me:self", picard] {
        let c = &got[handle][0].contact;
        assert!(c.account, "{handle}");
        let held: Vec<&str> = c
            .handles
            .iter()
            .filter_map(|h| h.handle.as_ref().map(|h| h.as_str()))
            .collect();
        assert_eq!(held, [picard, "me:self"], "{handle}");
    }
    assert_eq!(got["me:self"][0].seen.as_ref().map(|s| s.items), Some(2));
}

fn member(handle: &str, shown: Option<&str>) -> RowPerson {
    RowPerson::new(PersonRole::Subject, Some(handle.to_string()), shown).unwrap()
}

/// A conversation named by its people gets each one with the name it
/// showed and their count in that conversation, not over all of them;
/// one it showed no name for is there by handle alone.
#[tokio::test]
async fn a_conversation_names_its_people_from_its_own_document() {
    let mut chat = document("t-1", None);
    let worf = "email:worf@enterprise.org";
    chat.rows[0].set_people([
        member(RIKER, Some("Will Riker")),
        member(TROI, Some("Deanna Troi")),
        member(worf, None),
    ]);
    let chat = wrote(chat, RIKER, "Will Riker", 2, "2369-01-01T10:00:00+00:00");
    let chat = wrote(chat, TROI, "Deanna Troi", 5, "2369-01-01T10:00:00+00:00");
    let other = wrote(
        document("t-2", None),
        RIKER,
        "Will Riker",
        9,
        "2369-01-01T10:00:00+00:00",
    );
    let (repo, _w) = index_of(&[chat, other]).await;
    let rows = repo.rows_by_uuids(&["t-1".into()]).await.expect("rows");
    let named: Vec<(&str, Option<&str>, i64)> = rows[0]
        .subject_people
        .iter()
        .map(|p| (p.value.as_str(), p.name.as_deref(), p.items))
        .collect();
    assert_eq!(
        named,
        [
            (TROI, Some("Deanna Troi"), 5),
            (RIKER, Some("Will Riker"), 2),
            (worf, None, 0),
        ]
    );
}

/// The Library tree titles a conversation by the people it is named
/// after: the place a level lists and the node a link opens each carry
/// them, read as the search grid reads them, the most active first. A
/// message in it is not called by them.
#[tokio::test]
async fn a_conversations_place_carries_its_people() {
    let mut chat = document("t-1", None);
    chat.rows[0].is_place = true;
    chat.rows[0].set_people([
        member(RIKER, Some("Will Riker")),
        member(TROI, Some("Deanna Troi")),
    ]);
    let chat = wrote(chat, TROI, "Deanna Troi", 3, "2369-01-01T10:00:00+00:00");
    let message = chat.rows.last().expect("what Troi wrote").uuid.clone();
    let mut named = document("t-2", None);
    named.rows[0].is_place = true;
    let (repo, _w) = index_of(&[chat, named]).await;
    let order = |people: &[datalib_unified_grid_and_search_index::search::SubjectPerson]| {
        people.iter().map(|p| p.value.clone()).collect::<Vec<_>>()
    };

    let level = repo
        .places(&source_data_uuid("mail"), &Key::default(), 10)
        .await
        .expect("list the places");
    let by_uuid: BTreeMap<&str, Vec<String>> = level
        .places
        .iter()
        .map(|p| (p.uuid.as_str(), order(&p.named_after)))
        .collect();
    assert_eq!(
        by_uuid,
        BTreeMap::from([("t-1", vec![TROI.into(), RIKER.into()]), ("t-2", vec![])])
    );

    let node = repo
        .node("t-1")
        .await
        .expect("read t-1")
        .expect("t-1 is a node");
    assert_eq!(order(&node.named_after), [TROI, RIKER]);
    assert_eq!(node.named_after[0].name.as_deref(), Some("Deanna Troi"));

    let message = repo
        .node(&message)
        .await
        .expect("read the message")
        .expect("the message is a node");
    assert_eq!(message.document_uuid.as_deref(), Some("t-1"));
    assert!(order(&message.named_after).is_empty());
}

/// A card's own row is its contact, by the name it shows, and gets the
/// handles the card carries; a row with no card is nobody's, whatever its
/// name.
#[tokio::test]
async fn a_contacts_row_gets_its_handles() {
    let mut card = record("riker@enterprise.org", &["Will Riker"]);
    card.handles
        .push(ContactHandle::phone(None, "+1 202 555 0101"));
    let mut md = document("card", Some(card));
    md.rows[0].name = Some("Will Riker".into());
    let mut thread = document("thread", None);
    thread.rows[0].name = Some("Away team".into());
    let (repo, _w) = index_of(&[md, thread]).await;
    let rows = repo
        .rows_by_uuids(&["card".into(), "thread".into()])
        .await
        .expect("rows");
    let card = rows.iter().find(|r| r.uuid == "card").expect("the card");
    assert_eq!(card.contact.as_deref(), Some("Will Riker"));
    assert_eq!(card.contact_handles, [RIKER, "tel:+12025550101"]);
    let thread = rows
        .iter()
        .find(|r| r.uuid == "thread")
        .expect("the thread");
    assert_eq!(thread.contact, None);
}

/// What answering for Riker does when `n` documents name them: the rows
/// the statements that read people answered with, and the steps they took.
async fn cost_of_a_person_in(n: usize) -> (Vec<(String, u64)>, u64) {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    let recording = datalib_sql_work::record_under(&root);
    let pool = writer(&root).await;
    let lock = WriteLock::for_index(pool.clone());
    for i in 0..n {
        let md = wrote(
            document(&format!("t-{i}"), None),
            RIKER,
            "Will Riker",
            1 + i % 3,
            "2369-01-01T10:00:00+00:00",
        );
        apply_one(&lock, &md).await.expect("apply a document");
    }
    seal(&lock).await.expect("seal");
    let repo = DoltRepo::open(root).await.expect("open the repo");
    recording.take();
    assert_eq!(people(&repo, &[RIKER]).await[RIKER].len(), 1);
    // Not what opening the index runs, which may land on either side of
    // the take above.
    let mut ran = recording.take();
    ran.retain(|r| {
        [PEOPLE_SQL, SHOWN_SQL, AUTHORED_SQL]
            .iter()
            .any(|s| r.sql == s.as_str())
    });
    assert!(
        ran.iter().any(|r| r.sql == SHOWN_SQL.as_str()),
        "the read was not recorded; this checks nothing: {ran:#?}"
    );
    (
        ran.iter().map(|r| (r.sql.clone(), r.work.rows)).collect(),
        ran.iter().map(|r| r.work.vm_steps).sum(),
    )
}

/// Guards the read that fetched and parsed a copy of a person's record
/// for every document that carried it: 31,303 copies of 22 records for
/// one handle. Each document's rows are only counted in SQL: a few seeks,
/// and no row answered for it.
#[tokio::test]
async fn a_person_in_many_documents_is_not_read_once_per_document() {
    let (few, few_steps) = cost_of_a_person_in(10).await;
    let (many, many_steps) = cost_of_a_person_in(500).await;
    assert_eq!(few, many, "rows answered for 10 and 500 documents");
    let each = (many_steps - few_steps) / 490;
    assert!(each < 200, "{each} steps for each document more");
}

/// Who a handle is reads that handle's cards, the lines naming it and
/// what it wrote by the author index, and no table whole; and never a row
/// of `datalib_nodes` itself, which took 20 s for the people of one page
/// when a name's source was read there.
#[tokio::test]
async fn who_a_handle_is_is_read_by_its_handle() {
    let (_repo, w) = index_of(&[]).await;
    for (sql, bound, wanted) in [
        (
            PEOPLE_SQL,
            vec![r#"["email:riker@enterprise.org"]"#],
            vec![
                "SEARCH h USING COVERING INDEX contact_record_handles_by_handle (handle=?",
                "SEARCH r USING INTEGER PRIMARY KEY (rowid=?)",
            ],
        ),
        (
            SHOWN_SQL,
            vec![r#"["email:riker@enterprise.org"]"#],
            vec![
                "SEARCH datalib_nodes USING COVERING INDEX nodes_by_author (author_handle=?)",
                "SEARCH p USING INDEX row_people_by_handle (handle=?)",
                "SEARCH s USING INTEGER PRIMARY KEY (rowid=?)",
            ],
        ),
        (
            AUTHORED_SQL,
            vec![r#"["email:riker@enterprise.org"]"#, r#"["mail"]"#],
            vec!["SEARCH datalib_nodes USING COVERING INDEX nodes_by_author (author_handle=? AND source_id=?)"],
        ),
    ] {
        // Audited: a constant statement of ours.
        let mut q = Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}")).query_as();
        for b in bound {
            q = q.bind(b);
        }
        let rows: Vec<(i64, i64, i64, String)> = q.fetch_all(&w).await.expect("explain");
        let plan: Vec<String> = rows.into_iter().map(|r| r.3).collect();
        for wanted in wanted {
            assert!(
                plan.iter().any(|d| d.starts_with(wanted)),
                "no {wanted:?} in {plan:#?}"
            );
        }
        assert!(
            !plan.iter().any(|d| d.starts_with("SCAN ") && !d.contains("json_each")),
            "{plan:#?}"
        );
        // Each statement's other tables go by one letter, and `g` was
        // `datalib_nodes`.
        assert!(
            !plan.iter().any(|d| {
                d.starts_with("SEARCH g ")
                    || (d.starts_with("SEARCH datalib_nodes ") && !d.contains("COVERING"))
            }),
            "reads whole rows: {plan:#?}"
        );
    }
}

/// A call the phone logged as it was dialled is by a handle that says no
/// country. Whoever holds a full number with those digits is offered as a
/// match, and never answered as who it is.
#[tokio::test]
async fn a_caller_with_no_country_code_is_matched_by_the_digits() {
    let card = |key: &str, number: &str| {
        let mut c = NormalizedContact::new("book", key, ContactKind::Person);
        c.names = vec![key.into()];
        c.handles = vec![ContactHandle::phone(None, number)];
        document(key, Some(c))
    };
    let local = "tel_local:2025550103";
    let (repo, _w) = index_of(&[
        card("troi", "+1 202 555 0103"),
        card("lwaxana", "(202) 555-0103"),
        // The same last seven digits, and another number.
        card("ro", "+1 907 555 0103"),
        wrote(
            document("call", None),
            local,
            "Deanna",
            1,
            "2369-01-01T10:00:00+00:00",
        ),
    ])
    .await;
    let got = asked(&repo, &[local], &[]).await;
    let mut names: Vec<&str> = got.same_digits[local]
        .iter()
        .map(|c| c.contact.names[0].as_str())
        .collect();
    names.sort();
    assert_eq!(names, ["lwaxana", "troi"]);
    let named: Vec<&str> = got.people[local]
        .iter()
        .flat_map(|c| &c.contact.names)
        .map(String::as_str)
        .collect();
    assert_eq!(named, ["Deanna"], "only what the call showed");
}

/// Kalita's card writes her number the way it is dialled at home, so it
/// makes no handle. It is found from the full number a chat's rows name,
/// and the full number from it, by its digits. A number another country also ends
/// in the same digits is both, and one no source knows is neither.
#[tokio::test]
async fn a_number_with_no_country_code_is_matched_by_its_digits() {
    let card = |key: &str, name: &str, number: &str| {
        let mut c = NormalizedContact::new("book", key, ContactKind::Person);
        c.names = vec![name.into()];
        c.handles = vec![ContactHandle::phone(None, number)];
        let mut md = document(key, Some(c));
        md.rows[0].name = Some(name.into());
        md
    };
    let caller = |n: usize, number: &str| {
        let handle = datalib_handle::Handle::tel(number).unwrap();
        wrote(
            document(&format!("call-{n}"), None),
            handle.as_str(),
            number,
            1,
            "2369-01-01T10:00:00+00:00",
        )
    };
    let (repo, _w) = index_of(&[
        card("kalita", "Kalita", "(202) 555-0147"),
        card("ro", "Ro Laren", "079 5550 0199"),
        card("hugh", "Hugh", "(907) 555-0111"),
        caller(1, "+12025550147"),
        caller(2, "+447955500199"),
        caller(3, "+337955500199"),
        // Ends in the same seven digits, and is another number.
        caller(4, "+19075550147"),
    ])
    .await;

    let got = asked(&repo, &["tel:+12025550147", "tel:+19075550147"], &[]).await;
    assert_eq!(
        got.same_digits.keys().collect::<Vec<_>>(),
        ["tel:+12025550147"]
    );
    assert_eq!(
        got.same_digits["tel:+12025550147"][0].contact.names,
        ["Kalita"]
    );
    assert_eq!(got.people["tel:+12025550147"].len(), 1, "not by a guess");

    let got = asked(&repo, &[], &["kalita", "ro", "hugh", "call-1", "nobody"]).await;
    assert_eq!(
        got.pages.keys().collect::<Vec<_>>(),
        ["hugh", "kalita", "ro"]
    );
    let full: BTreeMap<&str, Vec<&str>> = got
        .full_numbers
        .iter()
        .map(|(v, hs)| (v.as_str(), hs.iter().map(|h| h.as_str()).collect()))
        .collect();
    assert_eq!(
        full,
        BTreeMap::from([
            ("(202) 555-0147", vec!["tel:+12025550147"]),
            (
                "079 5550 0199",
                vec!["tel:+337955500199", "tel:+447955500199"]
            ),
        ])
    );
}

/// A number's digits are looked up, and a page by its id; no table is
/// read whole.
#[tokio::test]
async fn numbers_and_pages_are_read_by_index() {
    let (_repo, w) = index_of(&[]).await;
    for (sql, bound, wanted) in [
        (
            SAME_DIGITS_SQL,
            r#"["5550147"]"#,
            "SEARCH contact_record_numbers USING COVERING INDEX contact_record_numbers_by_last_digits",
        ),
        (
            FULL_NUMBERS_SQL,
            r#"["5550147"]"#,
            "SEARCH contact_record_handles USING COVERING INDEX contact_record_handles_by_last_digits",
        ),
        (
            FULL_NUMBERS_SQL,
            r#"["5550147"]"#,
            "SEARCH row_people USING INDEX row_people_by_last_digits",
        ),
        (
            FULL_NUMBERS_SQL,
            r#"["5550147"]"#,
            "SEARCH datalib_nodes USING INDEX nodes_by_author_last_digits",
        ),
        (
            CONTACT_PAGES_SQL,
            r#"["kalita"]"#,
            "SEARCH r USING INDEX sqlite_autoindex_contact_records_1",
        ),
    ] {
        // Audited: a constant statement of ours.
        let rows: Vec<(i64, i64, i64, String)> =
            Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"))
                .query_as()
                .bind(bound)
                .fetch_all(&w)
                .await
                .expect("explain");
        let plan: Vec<String> = rows.into_iter().map(|r| r.3).collect();
        assert!(
            plan.iter().any(|d| d.starts_with(wanted)),
            "no {wanted:?} in {plan:#?}"
        );
        assert!(
            !plan.iter().any(|d| {
                [
                    "g",
                    "r",
                    "d",
                    "contact_record_numbers",
                    "contact_record_handles",
                    "row_people",
                ]
                .iter()
                .any(|t| d.starts_with(&format!("SCAN {t}")))
            }),
            "{plan:#?}"
        );
    }
}
