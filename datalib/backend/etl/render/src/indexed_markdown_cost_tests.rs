//! What the render store does to keep one message appended to a chat
//! follows the message, not the chat: a chat of 1,000 messages writes what
//! one of 10 does, and one put mid-chat writes one piece where the chat's
//! pieces are keyed. Counted by `datalib_sql_work`, each statement by its
//! name. And what it writes in place is what a store written from nothing
//! holds. The change list a pass reads of the store follows the message
//! too.

use datalib_photo_schema::NormalizedPhoto;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::{EdgeKind, EdgeRow};
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;
use datalib_schema::sections::ItemForm;
use datalib_sql_work::ByTag;

use super::{Changed, Changes, IndexedMarkdownStore};
use crate::blocks::Block;
use crate::grid_index::RenderedDocument;
use crate::item::Item;
use crate::order_key::OrderKey;
use crate::section::{ChatFacts, Section};

const CHAT: &str = "c1";

fn message_uuid(i: usize) -> String {
    format!("m{i:05}")
}

fn node(uuid: &str, is_document: bool, n: usize) -> DatalibNode {
    DatalibNode::builder()
        .uuid(uuid)
        .kind(Kind::new("Test"))
        .provider(Provider::Test)
        .source_label("Test")
        .words(format!("words of {uuid}"))
        .document_uuid(Some(CHAT.to_string()))
        .created_at(Some("2026-01-01T00:00:00+00:00".to_string()))
        .is_document(is_document)
        .item_count(is_document.then_some(n as i64))
        .build()
        .expect("row")
}

/// A chat of `n` messages as its renderer hands it over: its own row, a
/// row, a piece and a reply edge for each message.
fn chat(n: usize) -> RenderedDocument {
    let mut rows = vec![node(CHAT, true, n)];
    let mut sections = Vec::new();
    let mut edges = Vec::new();
    for i in 0..n {
        let uuid = message_uuid(i);
        rows.push(node(&uuid, false, n));
        sections.push(
            Section::item(
                &uuid,
                "msg".into(),
                Item::new(
                    ItemForm::Message,
                    vec![Block::Plain(format!("message {i} about the warp core"))],
                ),
            )
            .in_chat(ChatFacts {
                author_named: true,
                ..ChatFacts::default()
            }),
        );
        if i > 0 {
            edges.push(EdgeRow {
                kind: EdgeKind::ReplyTo.as_i64(),
                edge_uuid: format!("e{i:05}"),
                src_document_uuid: CHAT.into(),
                src_anchor_uuid: Some(uuid.clone()),
                dst_document_uuid: CHAT.into(),
                dst_anchor_uuid: Some(message_uuid(i - 1)),
                label: None,
            });
        }
    }
    RenderedDocument {
        document_uuid: CHAT.into(),
        source_id: "src".into(),
        rows,
        sections,
        front: Default::default(),
        heading: Some("Ten Forward".into()),
        edges,
        filings: Vec::new(),
        contact: None,
        photos: Vec::new(),
        track: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    }
}

/// What the statements did to store one message appended to a chat of
/// `n`, by name.
fn appending_one_to(n: usize) -> ByTag {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let store = IndexedMarkdownStore::open(dir.path(), Provider::Test).unwrap();
    store.put_document(&chat(n)).unwrap();
    store.commit("the chat").unwrap();
    let ((), counted) = datalib_sql_work::counted_blocking(|| {
        store.put_document(&chat(n + 1)).unwrap();
    });
    store.commit("one more message").unwrap();
    store.close();
    counted.expect("this test counts").statements
}

/// The rows each statement that writes changed. The renderer still hands
/// over the whole chat, so what the store holds of all of it is read.
fn written(by: &ByTag) -> Vec<(String, u64)> {
    by.iter()
        .filter(|(name, _)| !name.contains(".read_") && !name.contains(".list_"))
        .map(|(name, w)| (name.clone(), w.rows))
        .collect()
}

#[test]
fn an_appended_message_writes_the_same_in_a_long_chat() {
    let short = appending_one_to(10);
    let long = appending_one_to(1_000);
    assert!(!short.is_empty(), "nothing was counted");
    assert_eq!(
        written(&long),
        written(&short),
        "\n10 messages:\n{}\n1,000 messages:\n{}",
        datalib_sql_work::budget::table(&short),
        datalib_sql_work::budget::table(&long)
    );
    for (name, written) in [
        ("etl.render.store.upsert_sections", 1),
        ("etl.render.grid.upsert_edges", 1),
        ("etl.render.grid.upsert_datalib_nodes", 2),
    ] {
        assert_eq!(long[name].rows, written, "{name}");
    }
}

/// `md` with each piece keyed by ten times its place, as a renderer whose
/// messages have an order of their own keys them.
fn keyed(mut md: RenderedDocument) -> RenderedDocument {
    md.sections = md
        .sections
        .into_iter()
        .enumerate()
        .map(|(i, s)| s.at(OrderKey::default().number(10 * i as i64)))
        .collect();
    md
}

/// `md` with a message sent between its 50th and 51st.
fn with_one_put_before_the_51st(mut md: RenderedDocument) -> RenderedDocument {
    let late = "m00050b";
    let piece = Section::item(
        late,
        "msg".into(),
        Item::new(ItemForm::Message, vec![Block::Plain("late".into())]),
    );
    let piece = match &md.sections[50].order_key {
        Some(_) => piece.at(OrderKey::default().number(10 * 50 + 5)),
        None => piece,
    };
    md.sections.insert(51, piece);
    md.rows.push(node(late, false, 101));
    md
}

/// The rows the store's pieces changed by to keep `after` in place of
/// `before`.
fn pieces_written(before: RenderedDocument, after: RenderedDocument) -> u64 {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let store = IndexedMarkdownStore::open(dir.path(), Provider::Test).unwrap();
    store.put_document(&before).unwrap();
    store.commit("the chat").unwrap();
    let ((), counted) = datalib_sql_work::counted_blocking(|| {
        store.put_document(&after).unwrap();
    });
    store.close();
    counted.expect("this test counts").statements["etl.render.store.upsert_sections"].rows
}

/// A message sent between two others moves every piece after it where
/// pieces are kept at their places; where they are keyed, it writes its
/// own and no other.
#[test]
fn a_message_put_mid_chat_writes_one_piece_where_pieces_are_keyed() {
    let keyed_written = pieces_written(
        keyed(chat(100)),
        with_one_put_before_the_51st(keyed(chat(100))),
    );
    assert_eq!(keyed_written, 1);
    let placed_written = pieces_written(chat(100), with_one_put_before_the_51st(chat(100)));
    assert_eq!(placed_written, 50);
}

/// `chat(20)` after a sync that edited message 3, deleted messages 7 and
/// 15 and the edges that answered them, filed the chat under a label in place of
/// another, and brought in a message sent between 9 and 10, which moves
/// every piece after it.
fn edited() -> RenderedDocument {
    let mut md = chat(20);
    let gone = [message_uuid(7), message_uuid(15)];
    let kept = |uuid: Option<&String>| uuid.is_none_or(|u| !gone.contains(u));
    md.rows.retain(|r| kept(Some(&r.uuid)));
    md.sections.retain(|s| kept(s.uuid.as_ref()));
    md.edges
        .retain(|e| kept(e.src_anchor_uuid.as_ref()) && kept(e.dst_anchor_uuid.as_ref()));
    md.sections[3] = Section::item(
        &message_uuid(3),
        "msg".into(),
        Item::new(ItemForm::Message, vec![Block::Plain("edited".into())]),
    );
    let late = "m00009b";
    let at = md
        .sections
        .iter()
        .position(|s| s.uuid.as_deref() == Some(message_uuid(10).as_str()))
        .unwrap();
    md.sections.insert(
        at,
        Section::item(
            late,
            "msg".into(),
            Item::new(ItemForm::Message, vec![Block::Plain("late".into())]),
        ),
    );
    md.rows.push(node(late, false, 20));
    md.filings = vec![FilingRow::new(CHAT, CHAT, "label-b")];
    md
}

fn dump(dir: &std::path::Path) -> serde_json::Value {
    super::blocking(datalib_store_dump::dump(
        &super::path_for(dir),
        |table| match table {
            "_datalib_meta" => datalib_store_dump::Keep::Nothing,
            _ => datalib_store_dump::Keep::Rows,
        },
    ))
}

/// Guards the writes that keep what did not change: a piece, an edge
/// or a filing the chat no longer has must still go, and one that
/// moved must be rewritten.
#[test]
fn a_chat_written_in_place_holds_what_one_written_from_nothing_does() {
    let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let md = edited();

    let in_place = IndexedMarkdownStore::open(dirs.0.path(), Provider::Test).unwrap();
    let mut first = chat(20);
    first.filings = vec![FilingRow::new(CHAT, CHAT, "label-a")];
    in_place.put_document(&first).unwrap();
    in_place.commit("the chat").unwrap();
    in_place.put_document(&md).unwrap();
    in_place.commit("the sync").unwrap();
    in_place.close();

    let fresh = IndexedMarkdownStore::open(dirs.1.path(), Provider::Test).unwrap();
    fresh.put_document(&md).unwrap();
    fresh.commit("the chat").unwrap();
    fresh.close();

    let (got, want) = (dump(dirs.0.path()), dump(dirs.1.path()));
    assert_eq!(got["sections"].as_array().unwrap().len(), 19);
    assert_eq!(got, want);
}

/// The change list from a store holding `before` to one holding `after`,
/// and what its statements did, by name.
fn listing(before: &RenderedDocument, after: &RenderedDocument) -> (Changes, ByTag) {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let store = IndexedMarkdownStore::open(dir.path(), Provider::Test).unwrap();
    store.put_document(before).unwrap();
    let from = store.commit("before").unwrap().expect("a commit");
    store.put_document(after).unwrap();
    store.commit("after").unwrap().expect("a commit");
    store.close();
    let reader = IndexedMarkdownStore::open_for_reading(dir.path(), None)
        .unwrap()
        .expect("the store has commits");
    let (changes, counted) =
        datalib_sql_work::counted_blocking(|| reader.changes_since(Some((&from, None))).unwrap());
    reader.close();
    (changes, counted.expect("this test counts").statements)
}

fn since(changes: Changes) -> Changed {
    match changes {
        Changes::Since(changed) => changed,
        Changes::Whole => panic!("the store was to be diffed, not read whole"),
    }
}

/// The rows each statement answered and walked.
fn read(by: &ByTag) -> Vec<(String, u64, u64)> {
    by.iter()
        .map(|(name, w)| (name.clone(), w.rows, w.rows_scanned))
        .collect()
}

#[test]
fn the_change_list_reads_the_same_for_a_message_appended_to_a_long_chat() {
    let (short, short_work) = listing(&chat(10), &chat(11));
    let (long, long_work) = listing(&chat(1_000), &chat(1_001));
    assert!(!short_work.is_empty(), "nothing was counted");
    assert_eq!(
        read(&long_work),
        read(&short_work),
        "\n10 messages:\n{}\n1,000 messages:\n{}",
        datalib_sql_work::budget::table(&short_work),
        datalib_sql_work::budget::table(&long_work)
    );
    for (changes, n) in [(short, 10), (long, 1_000)] {
        let changes = since(changes);
        let named: Vec<&str> = changes.nodes.keys().map(String::as_str).collect();
        assert_eq!(named, [CHAT, message_uuid(n).as_str()], "{n} messages");
        assert_eq!(changes.documents_touched(), [CHAT.to_string()].into());
        assert_eq!(changes.look_under(), [message_uuid(n)], "{n} messages");
    }
}

/// A deleted message is named gone, under the chat it was in; a chat
/// renamed is a place renamed, which changes what is said of every node
/// under it, and an edited message is not.
#[test]
fn the_change_list_names_a_deleted_message_gone_and_what_to_look_under() {
    let mut after = chat(5);
    let gone = message_uuid(2);
    after.rows.retain(|r| r.uuid != gone);
    after.sections.retain(|s| s.uuid.as_ref() != Some(&gone));
    after.edges.retain(|e| {
        e.src_anchor_uuid.as_ref() != Some(&gone) && e.dst_anchor_uuid.as_ref() != Some(&gone)
    });
    let (changes, _) = listing(&chat(5), &after);
    let changes = since(changes);
    let deleted = &changes.nodes[&gone];
    assert!(deleted.gone);
    assert_eq!(deleted.documents, [CHAT.to_string()].into());
    assert_eq!(changes.look_under(), [gone], "nothing was renamed");
    // The edge from message 3 to message 2 went with it.
    assert!(!changes.nodes[&message_uuid(3)].gone);

    let mut renamed = chat(5);
    renamed.rows[0].name = Some("Ten Forward, after hours".into());
    let (changes, _) = listing(&chat(5), &renamed);
    let changes = since(changes);
    assert_eq!(changes.look_under(), [CHAT]);

    let mut edited = chat(5);
    edited.rows[3].name = Some("Not a place".into());
    let (changes, _) = listing(&chat(5), &edited);
    let changes = since(changes);
    assert!(changes.nodes.contains_key(&message_uuid(2)));
    assert_eq!(changes.look_under(), Vec::<String>::new());
}

/// A document's photos are its own node's, so one that changed alone is a
/// change to the document.
#[test]
fn the_change_list_names_a_document_whose_photo_alone_changed() {
    let photographed = |pick| {
        let mut md = chat(5);
        md.photos = vec![NormalizedPhoto {
            uuid: message_uuid(2),
            pick,
            ..crate::names::tests::photo()
        }];
        md
    };
    let (changes, _) = listing(&photographed(None), &photographed(Some(1)));
    let changes = since(changes);
    assert_eq!(changes.documents, [CHAT.to_string()].into());
}

/// The grid copy takes where a node went with it.
#[test]
fn the_change_list_names_the_node_whose_track_alone_changed() {
    let went = |point_count| {
        let mut md = chat(5);
        let there = datalib_schema::track_cells::TrackCell {
            cell: 0x892830828ffffff,
            bucket_ms: 0,
            first_ms: Some(1),
            last_ms: Some(2),
            point_count,
        };
        md.track = vec![(message_uuid(2), there)];
        md
    };
    let nowhere = chat(5);
    for (before, after) in [
        (&went(1), &went(2)),
        (&nowhere, &went(1)),
        (&went(1), &nowhere),
    ] {
        let (changes, _) = listing(before, after);
        let changes = since(changes);
        let named: Vec<&String> = changes.nodes.keys().collect();
        assert_eq!(named, [&message_uuid(2)]);
        assert_eq!(changes.documents_touched(), [CHAT.to_string()].into());
    }
}

/// The grid copy takes a node's images with it.
#[test]
fn the_change_list_names_the_message_whose_image_alone_changed() {
    let mut pictured = chat(5);
    pictured.images = vec![RowImage {
        row_uuid: message_uuid(2),
        blake3: "ab".repeat(32),
        blob_step: "src/download".into(),
        part_of: None,
    }];
    let (changes, _) = listing(&chat(5), &pictured);
    let changes = since(changes);
    let named: Vec<&str> = changes.nodes.keys().map(String::as_str).collect();
    assert_eq!(named, [message_uuid(2).as_str()]);
    assert_eq!(changes.documents_touched(), [CHAT.to_string()].into());

    let (changes, _) = listing(&pictured, &chat(5));
    assert_eq!(
        since(changes).documents_touched(),
        [CHAT.to_string()].into(),
        "an image taken away is a change too"
    );
}

/// Every seal of a render says what its store holds. It read each node's row
/// for that, not only the documents'.
#[test]
fn counting_what_a_store_holds_reads_one_index_entry_a_document() {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::tempdir().unwrap();
    let store = IndexedMarkdownStore::open(dir.path(), Provider::Test).unwrap();
    store.put_document(&chat(100)).unwrap();
    store.commit("the chat").unwrap();
    let (held, counted) = datalib_sql_work::counted_blocking(|| store.holdings().unwrap());
    store.close();
    assert_eq!((held.documents, held.items), (1, 100));
    let counted = counted.expect("this test counts").statements;
    let walked = counted["etl.render.store.count_documents_and_items"].rows_scanned;
    assert_eq!(walked, 1);
}
