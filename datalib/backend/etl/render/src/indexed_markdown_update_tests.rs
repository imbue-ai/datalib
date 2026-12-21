use std::path::Path;

use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::{EdgeKind, EdgeRow};
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;

use crate::grid_index::{DocumentUpdate, RenderedDocument};
use crate::indexed_markdown::{blocking, path_for, IndexedMarkdownStore};
use crate::order_key::OrderKey;
use crate::processor::Emitted;
use crate::section::Section;

const CHAT: &str = "chat-1";

/// A chat of `messages`, `(uuid, sent, text)`, as a renderer hands it
/// whole: each message with its piece, an edge to the first message, a
/// filing, an image and a problem.
fn chat(messages: &[Message]) -> RenderedDocument {
    let node = |uuid: &str, is_document: bool| -> DatalibNode {
        DatalibNode::builder()
            .uuid(uuid)
            .kind(datalib_schema::kinds::Kind::new("Test"))
            .provider(Provider::Test)
            .source_label("Test")
            .document_uuid(Some(CHAT.to_string()))
            .is_document(is_document)
            .build()
            .expect("row")
    };
    let mut document = node(CHAT, true);
    document.item_count = Some(messages.len() as i64);
    document.modified_at = messages.iter().map(|m| m.1).max().map(|at| at.to_string());
    let first = messages.iter().min_by_key(|m| m.1).map(|m| m.0);
    let mut md = RenderedDocument {
        document_uuid: CHAT.into(),
        source_id: "src".into(),
        render_unit_key: Some("chat:1".into()),
        render_version: 7,
        rows: vec![document],
        sections: Vec::new(),
        text_hash_blake3: None,
        front: Default::default(),
        heading: Some(format!("{} messages", messages.len())),
        edges: Vec::new(),
        filings: Vec::new(),
        contact: None,
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    };
    let mut sorted = messages.to_vec();
    sorted.sort_by_key(|m| m.1);
    for (uuid, at, text) in sorted {
        let mut row = node(uuid, false);
        row.parent_uuid = Some(CHAT.into());
        row.author = Some(format!("{text} said by"));
        md.rows.push(row);
        md.sections.push(
            Section::says(Some(uuid), crate::blocks::markdown(text))
                .at(OrderKey::default().number(at)),
        );
        md.edges.push(EdgeRow {
            kind: EdgeKind::Link.as_i64(),
            edge_uuid: format!("e-{uuid}"),
            src_document_uuid: CHAT.into(),
            src_anchor_uuid: Some(uuid.into()),
            dst_document_uuid: CHAT.into(),
            dst_anchor_uuid: first.map(str::to_string),
            label: Some(text.into()),
        });
        md.filings.push(FilingRow {
            document_uuid: CHAT.into(),
            node_uuid: uuid.into(),
            under_uuid: format!("folder-{}", text.len() % 2),
        });
        md.images.push(RowImage {
            row_uuid: uuid.into(),
            blake3: format!("b-{}", text.len()),
            blob_step: "src/fetch".into(),
            part_of: None,
        });
        md.problems.push(ProblemRow::new(
            "src",
            Stage::Render,
            Scope::Markdown(CHAT),
            Some(uuid),
            Severity::Warning,
            Problem::field("text", Reason::CoercionFailed, text),
        ));
    }
    md
}

/// What of `whole` an update that hands `handed` carries.
fn update_of(whole: &RenderedDocument, handed: &[&str], gone: &[&str]) -> DocumentUpdate {
    let named = |uuid: &str| handed.contains(&uuid);
    let mut document = whole.clone();
    document.rows.retain(|r| named(&r.uuid));
    document
        .sections
        .retain(|s| s.uuid.as_deref().is_some_and(named));
    document
        .edges
        .retain(|e| e.src_anchor_uuid.as_deref().is_some_and(named));
    document.filings.retain(|f| named(&f.node_uuid));
    document.images.retain(|i| named(&i.row_uuid));
    document
        .problems
        .retain(|p| p.item_uuid.as_deref().is_some_and(named));
    DocumentUpdate {
        document,
        gone: gone.iter().map(|g| g.to_string()).collect(),
    }
}

fn store(dir: &Path) -> IndexedMarkdownStore {
    IndexedMarkdownStore::open(dir, Provider::Test)
        .expect("open store")
        .with_now("2026-02-01T00:00:00+00:00")
}

/// Every table of the store `then` leaves after `before` was written
/// whole, the store in `root` as a source's render step keeps it.
fn after(root: &Path, before: &RenderedDocument, then: Emitted) -> serde_json::Value {
    let dir = root.join("src/render_markdown");
    let st = store(&dir);
    st.put_document(before).unwrap();
    st.commit("before").unwrap();
    st.put_nodes(&[then]).unwrap();
    st.commit("then").unwrap();
    st.close();
    blocking(datalib_store_dump::dump(
        &path_for(&dir),
        |table| match table {
            "_datalib_meta" => datalib_store_dump::Keep::Nothing,
            _ => datalib_store_dump::Keep::Rows,
        },
    ))
}

/// What changed, the messages after, the nodes the update hands and those
/// it says are gone.
type Case<'a> = (&'a str, &'a [Message<'a>], &'a [&'a str], &'a [&'a str]);
type Message<'a> = (&'a str, i64, &'a str);

const BEFORE: &[Message] = &[
    ("m1", 10, "Engage."),
    ("m2", 20, "Make it so."),
    ("m3", 30, "Tea, Earl Grey, hot."),
];

/// An update leaves every table as writing the document whole does: its
/// rows, pieces, edges, filings, images, problems and key.
#[test]
fn an_update_writes_what_the_whole_document_does() {
    let cases: &[Case] = &[
        (
            "a message appended",
            &[
                ("m1", 10, "Engage."),
                ("m2", 20, "Make it so."),
                ("m3", 30, "Tea, Earl Grey, hot."),
                ("m4", 40, "Shields up."),
            ],
            &[CHAT, "m4"],
            &[],
        ),
        (
            "a message edited, the chat's row as it was",
            &[
                ("m1", 10, "Engage."),
                ("m2", 20, "Make it so, Number One."),
                ("m3", 30, "Tea, Earl Grey, hot."),
            ],
            &["m2"],
            &[],
        ),
        (
            "a message deleted",
            &[("m1", 10, "Engage."), ("m2", 20, "Make it so.")],
            &[CHAT],
            &["m3"],
        ),
        (
            "a message that arrived late, put between two",
            &[
                ("m1", 10, "Engage."),
                ("m5", 15, "Red alert."),
                ("m2", 20, "Make it so."),
                ("m3", 30, "Tea, Earl Grey, hot."),
            ],
            &[CHAT, "m5"],
            &[],
        ),
        (
            "the first message deleted, which every edge pointed at",
            &[
                ("m2", 20, "Make it so."),
                ("m3", 30, "Tea, Earl Grey, hot."),
            ],
            &[CHAT, "m2", "m3"],
            &["m1"],
        ),
    ];
    let before = chat(BEFORE);
    for (what, now, handed, gone) in cases {
        let td = tempfile::tempdir().unwrap();
        let whole = chat(now);
        let written_whole = after(
            &td.path().join("whole"),
            &before,
            Emitted::Document(whole.clone()),
        );
        let updated = after(
            &td.path().join("update"),
            &before,
            Emitted::Update(update_of(&whole, handed, gone)),
        );
        assert_eq!(updated, written_whole, "{what}");
    }
}

fn refusal(held: Option<&RenderedDocument>, update: DocumentUpdate) -> String {
    let td = tempfile::tempdir().unwrap();
    let st = store(td.path());
    if let Some(held) = held {
        st.put_document(held).unwrap();
    }
    let err = st.put_nodes(&[Emitted::Update(update)]).unwrap_err();
    st.close();
    format!("{err:#}")
}

#[test]
fn an_update_of_a_document_the_store_does_not_hold_is_refused() {
    let why = refusal(None, update_of(&chat(BEFORE), &[CHAT, "m1"], &[]));
    assert!(why.contains("does not hold the document"), "{why}");
}

#[test]
fn an_update_from_another_renderer_version_is_refused() {
    let mut update = update_of(&chat(BEFORE), &["m1"], &[]);
    update.document.render_version = 8;
    let why = refusal(Some(&chat(BEFORE)), update);
    assert!(why.contains("handed whole"), "{why}");
}

/// A piece put where another node's piece is held would overwrite it.
#[test]
fn an_update_whose_piece_lands_on_another_nodes_is_refused() {
    let now = chat(&[
        ("m1", 10, "Engage."),
        ("m4", 20, "Shields up."),
        ("m3", 30, "Tea, Earl Grey, hot."),
    ]);
    let why = refusal(Some(&chat(BEFORE)), update_of(&now, &["m4"], &[]));
    assert!(why.contains("the piece of Some(\"m2\")"), "{why}");
}

#[test]
fn an_update_whose_pieces_name_no_order_key_is_refused() {
    let mut update = update_of(&chat(BEFORE), &["m2"], &[]);
    update.document.sections[0].order_key = None;
    let why = refusal(Some(&chat(BEFORE)), update);
    assert!(why.contains("names no order key"), "{why}");
}

#[test]
fn an_update_with_an_edge_from_a_node_it_does_not_hand_is_refused() {
    let whole = chat(BEFORE);
    let mut update = update_of(&whole, &["m2"], &[]);
    update.document.edges.push(whole.edges[0].clone());
    let why = refusal(Some(&whole), update);
    assert!(why.contains("no node the update hands"), "{why}");
}
