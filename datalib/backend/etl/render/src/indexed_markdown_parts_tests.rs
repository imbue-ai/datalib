use std::path::Path;

use datalib_schema::edges::{EdgeKind, EdgeRow};
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;
use datalib_schema::sections::{ItemForm, ReadWith};
use datalib_sql::test_sql;

use super::*;
use crate::blocks::Block;
use crate::front_matter::Front;
use crate::indexed_markdown::PageAsk;
use crate::item::Item;
use crate::node_parts::{DocumentFacts, NodeParts};
use crate::order_key::OrderKey;
use crate::section::{ChatFacts, Section};

const VERSION: u32 = 7;

fn store(dir: &Path) -> IndexedMarkdownStore {
    IndexedMarkdownStore::open(dir, Provider::Test).expect("open store")
}

fn row(uuid: &str, document: Option<&str>, says: &str) -> DatalibNode {
    let own = document == Some(uuid);
    let row = DatalibNode::builder()
        .uuid(uuid)
        .kind(Kind::new("Test"))
        .provider(Provider::Test)
        .source_label("Test")
        .words(says)
        .created_at(Some("2364-05-01T09:30:00.123+02:00".to_string()))
        .document_uuid(document.map(String::from))
        .is_document(own)
        .item_count(own.then_some(1))
        .build()
        .unwrap();
    DatalibNode {
        source_id: Some("src".into()),
        ..row
    }
}

fn chat(uuid: &str, name: &str) -> NodeParts {
    NodeParts {
        document: Some(DocumentFacts {
            front: Front::new().name("name", name),
            heading: Some(name.to_string()),
            ..DocumentFacts::default()
        }),
        ..NodeParts::of(row(uuid, Some(uuid), name))
    }
}

/// A message that says `says` at `at`, and answers and is filed under other
/// things, each a table of its own.
fn message(uuid: &str, document: &str, at: i64, says: &str) -> NodeParts {
    let part = NodeParts {
        section: Some(
            Section::says(Some(uuid), vec![Block::Plain(says.to_string())])
                .at(OrderKey::default().number(at)),
        ),
        edges: vec![EdgeRow {
            kind: EdgeKind::Link.as_i64(),
            edge_uuid: format!("{uuid}-to-{says}"),
            src_document_uuid: document.into(),
            src_anchor_uuid: Some(uuid.into()),
            dst_document_uuid: says.into(),
            dst_anchor_uuid: None,
            label: None,
        }],
        filings: vec![FilingRow::new(document, uuid, format!("label-{says}"))],
        images: vec![RowImage {
            row_uuid: uuid.into(),
            blake3: format!("image-{says}"),
            blob_step: "src.download".into(),
            part_of: None,
        }],
        ..NodeParts::of(row(uuid, Some(document), says))
    };
    part.apart()
}

fn checked(parts: impl IntoIterator<Item = NodeParts>) -> Vec<Checked> {
    parts.into_iter().map(|p| p.checked().unwrap()).collect()
}

fn put(s: &IndexedMarkdownStore, parts: Vec<NodeParts>, gone: &[&str]) -> BTreeSet<String> {
    let gone: Vec<String> = gone.iter().map(|g| g.to_string()).collect();
    s.put_parts(VERSION, &checked(parts), &gone).unwrap()
}

/// Every row of every table a node's parts are in.
fn all_of(s: &IndexedMarkdownStore) -> Vec<String> {
    let mut out = Vec::new();
    blocking(async {
        let mut guard = s.write_lock.acquire().await.unwrap();
        let conn = &mut **guard.conn();
        for table in [
            "datalib_nodes",
            "node_renders",
            "sections",
            "folds",
            "edges",
            "node_filings",
            "row_images",
            "source_photos",
            "track_cells",
            "contact_records",
        ] {
            let columns: Vec<String> = test_sql!("SELECT name FROM pragma_table_info(?)")
                .query_scalar()
                .bind(table)
                .fetch_all(&mut *conn)
                .await
                .unwrap();
            // Audited: the names of a table this test lists.
            let read = Sql::dynamic(
                datalib_sql::test_sql_id!(),
                format!("SELECT json_array({}) FROM {table}", columns.join(", ")),
            );
            let mut rows: Vec<String> = read.query_scalar().fetch_all(&mut *conn).await.unwrap();
            rows.sort();
            out.extend(rows.into_iter().map(|r| format!("{table} {r}")));
        }
    });
    out
}

/// The account reads a channel: the channel's row says how far, and what it
/// has left unread in a thread there follows, with no message written and
/// the thread's key, which the search index goes by, as it was.
#[test]
fn reading_a_channel_changes_its_row_alone() {
    let td = tempfile::tempdir().unwrap();
    let s = store(td.path());
    let channel = |read: i64| NodeParts {
        read_through: Some(OrderKey::default().number(read)),
        ..NodeParts::of(row("bridge", None, "Bridge"))
    };
    let mut thread = chat("thread", "Course");
    thread.row.parent_uuid = Some("bridge".into());
    let mut said = message("m1", "thread", 20, "Engage.");
    let engage = Item::new(ItemForm::Chat, vec![Block::Plain("Engage.".into())]);
    let piece = Section::item("m1", "msg".into(), engage).in_chat(ChatFacts {
        read_with: Some(ReadWith::Place),
        ..ChatFacts::default()
    });
    let key = OrderKey::default().number(20).text("m1");
    said.section = Some(piece.at(key));
    put(&s, vec![channel(10), thread, said], &[]);

    let unread = || {
        let page = s.document_page("thread", PageAsk::Start, 10).unwrap();
        crate::layout::joined(&page.unwrap().nodes).contains("first-unread")
    };
    assert!(unread());
    let before = all_of(&s);
    put(&s, vec![channel(20)], &[]);
    assert!(!unread());
    let after = all_of(&s);
    let moved: Vec<&String> = after.iter().filter(|r| !before.contains(r)).collect();
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert!(
        moved[0].starts_with("node_renders [\"bridge\""),
        "{moved:?}"
    );
}

fn written_at_once(parts: Vec<NodeParts>) -> Vec<String> {
    let td = tempfile::tempdir().unwrap();
    let s = store(td.path());
    put(&s, parts, &[]);
    let out = all_of(&s);
    s.close();
    out
}

/// Numbers that look random and are the same every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// Whatever order nodes are written, moved and taken away in, a store ends
/// as one written with what is left, at once: every table, and each
/// document's key.
#[test]
fn a_store_written_piecemeal_ends_as_one_written_at_once() {
    let words = ["Engage", "Belay", "Report", "Number One"];
    for seed in 0..12 {
        let mut dice = Dice(seed);
        let td = tempfile::tempdir().unwrap();
        let s = store(td.path());
        let mut holds: BTreeMap<String, NodeParts> = BTreeMap::new();
        for _ in 0..25 {
            let mut batch = BTreeMap::new();
            let mut gone = Vec::new();
            for _ in 0..=dice.below(5) {
                let i = dice.below(12);
                let uuid = format!("n-{i}");
                if batch.contains_key(&uuid) || gone.contains(&uuid) {
                    continue;
                }
                if dice.below(4) == 0 {
                    gone.push(uuid);
                    continue;
                }
                let says = words[dice.below(4) as usize];
                // The first three are chats, now and then something else.
                let part = match (i < 3, dice.below(8)) {
                    (_, 0) => NodeParts::of(row(&uuid, None, says)),
                    (true, _) => chat(&uuid, says),
                    (false, _) => {
                        let document = format!("n-{}", dice.below(3));
                        message(&uuid, &document, dice.below(4) as i64, says)
                    }
                };
                batch.insert(uuid, part);
            }
            for uuid in &gone {
                holds.remove(uuid);
            }
            holds.extend(batch.clone());
            let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
            put(&s, batch.into_values().collect(), &gone);
        }
        let ends = all_of(&s);
        s.close();
        let whole = written_at_once(holds.into_values().collect());
        let differ = |a: &[String], b: &[String]| -> Vec<String> {
            a.iter().filter(|r| !b.contains(r)).cloned().collect()
        };
        assert_eq!(
            (differ(&ends, &whole), differ(&whole, &ends)),
            (Vec::new(), Vec::new()),
            "seed {seed}: what only one of them holds"
        );
    }
}

/// A key an earlier build wrote is not one of these rows, so changing one
/// message of a chat works the chat's out from all of them.
#[test]
fn a_document_keyed_by_an_earlier_build_is_keyed_anew() {
    let was = || {
        vec![
            chat("c", "Bridge"),
            message("m-1", "c", 1, "Engage"),
            message("m-2", "c", 2, "Belay"),
        ]
    };
    let td = tempfile::tempdir().unwrap();
    let s = store(td.path());
    put(&s, was(), &[]);
    let earlier = test_sql!("UPDATE node_renders SET text_hash_blake3 = '0ld' || ':' || ?");
    let key = blake3::hash(b"other rows").to_hex().to_string();
    blocking(earlier.query().bind(key).execute(&s.pool)).unwrap();
    s.commit("as an earlier build left it").unwrap();
    s.close();
    let s = store(td.path());
    let changed = message("m-2", "c", 2, "Report");
    put(&s, vec![changed.clone()], &[]);
    let ends = all_of(&s);
    s.close();
    let mut now = was();
    now[2] = changed;
    assert_eq!(ends, written_at_once(now));
}

#[test]
fn a_batch_names_the_documents_whose_messages_changed() {
    let td = tempfile::tempdir().unwrap();
    let s = store(td.path());
    let c = |d: &str| BTreeSet::from([d.to_string()]);
    let one = || message("m-1", "c", 1, "Engage");
    assert_eq!(put(&s, vec![chat("c", "Bridge"), one()], &[]), c("c"));
    assert_eq!(put(&s, vec![one()], &[]), BTreeSet::new(), "the same again");
    let renamed = chat("c", "The bridge");
    assert_eq!(put(&s, vec![renamed], &[]), BTreeSet::new(), "its own row");
    let moved = message("m-1", "d", 1, "Engage");
    let both = BTreeSet::from(["c".to_string(), "d".to_string()]);
    assert_eq!(put(&s, vec![moved], &[]), both);
    assert_eq!(put(&s, vec![], &["m-1"]), c("d"));
    s.close();
}

#[test]
fn a_node_that_carries_anothers_things_is_refused() {
    let mut edge = message("m-1", "c", 1, "Engage");
    edge.edges[0].src_anchor_uuid = Some("m-2".into());
    let mut elsewhere = message("m-1", "c", 1, "Engage");
    elsewhere.filings[0].document_uuid = "d".into();
    let mut unordered = message("m-1", "c", 1, "Engage");
    unordered.section.as_mut().unwrap().order_key = None;
    let mut nowhere = message("m-1", "c", 1, "Engage");
    nowhere.row.document_uuid = None;
    for (part, why) in [
        (edge, "from another node"),
        (elsewhere, "another node's"),
        (unordered, "no order key"),
        (nowhere, "in no document"),
    ] {
        let refused = format!("{:#}", part.checked().unwrap_err());
        assert!(refused.contains(why), "{refused}");
    }
}

/// What a batch costs does not depend on how much its documents hold.
#[test]
fn a_batch_finds_its_nodes_by_index() {
    let td = tempfile::tempdir().unwrap();
    let s = store(td.path());
    blocking(crate::grid_index::assert_searched_by_index(
        &s.pool,
        &[
            ROWS_HELD,
            SECTIONS_HELD,
            FOLDS_HELD,
            RENDERS_HELD,
            DELETE_SECTIONS,
            DELETE_FOLDS,
            DELETE_RENDERS,
            HELD_IN,
        ],
    ));
    blocking(crate::grid_index::assert_searched_by_index(
        &s.pool,
        crate::grid_index::page::BY_NODE,
    ));
    s.close();
}
