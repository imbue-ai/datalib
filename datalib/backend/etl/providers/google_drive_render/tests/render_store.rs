//! A Doc written into a real raw store the way the download writes it,
//! then read back and rendered: the store reads (JSONB payloads, the
//! gzipped native JSON in the CAS, the image parts) are what the unit
//! tests cannot reach.

use datalib_etl::doltlite_raw::{commit_run, WirePayload};
use datalib_etl_google_drive::ingest::db::{
    store_captures, store_places, Body, Capture, Part, Places, Split,
};
use datalib_etl_google_drive::ingest::schema_raw::{
    image_part, CaptureRow, CommentRow, FileRow, PART_NATIVE,
};
use datalib_etl_google_drive::ingest::shape::gzip;
use datalib_etl_google_drive::ingest::RawDb;
use datalib_etl_google_drive_render::render::{render_doc, DocInput};
use datalib_etl_google_drive_render::{ids, store, tree};
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_etl_render::section::join;
use serde_json::{json, Value};
use std::collections::HashMap;

const DOC: &str = "1PicardLogSupplemental";
const SHEET: &str = "1LaForgeDutyRoster";
const IMAGE_POINTER: &str = "/tabs/0/documentTab/inlineObjects/kix.enterprise/\
    inlineObjectProperties/embeddedObject/imageProperties/contentUri";
/// The smallest PNG: its signature and an empty IHDR are enough for the
/// blob store to name it `.png`.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn wire(id: &str, payload: &Value) -> WirePayload {
    WirePayload {
        id: id.to_string(),
        payload: payload.to_string(),
    }
}

fn native() -> Value {
    json!({
        "documentId": DOC,
        "title": "Captain's log, supplemental",
        "tabs": [{"tabProperties": {"tabId": "t.0", "title": "Tab 1"},
                  "documentTab": {
                      "body": {"content": [
                          {"paragraph": {"elements": [{"textRun": {"content": "Captain's log\n"}}],
                                         "paragraphStyle": {"namedStyleType": "HEADING_1"}}},
                          {"paragraph": {"elements": [
                              {"textRun": {"content": "We have reached Farpoint. "}},
                              {"inlineObjectElement": {"inlineObjectId": "kix.enterprise"}},
                              {"textRun": {"content": "\n"}}],
                                         "paragraphStyle": {"namedStyleType": "NORMAL_TEXT"}}}]},
                      "inlineObjects": {"kix.enterprise": {"inlineObjectProperties": {
                          "embeddedObject": {"title": "NCC-1701-D", "imageProperties": {}}}}}}}]
    })
}

fn capture(id: &str, mime: &str, parts: Vec<Part>, comments: Vec<(&str, Value)>) -> Capture {
    let entry = json!({
        "id": id, "name": "Captain's log, supplemental", "mimeType": mime, "version": "12",
        "createdTime": "2364-03-01T08:00:00.000Z", "modifiedTime": "2364-03-02T09:00:00.000Z",
        "webViewLink": format!("https://docs.google.com/document/d/{id}/edit"),
        "owners": [{"displayName": "Jean-Luc Picard", "me": true,
                    "emailAddress": "picard@enterprise.test"}],
    });
    Capture {
        file: Split {
            row: FileRow {
                id_and_payload: wire(id, &entry),
            },
            volatile: None,
        },
        revisions: Vec::new(),
        comments: comments
            .into_iter()
            .map(|(cid, c)| Split {
                row: CommentRow {
                    id_and_payload: wire(&format!("{id}#{cid}"), &c),
                    file_id: id.to_string(),
                },
                volatile: None,
            })
            .collect(),
        row: Split {
            row: CaptureRow {
                id: CaptureRow::id_for(id, "12"),
                file_id: id.to_string(),
                version: "12".to_string(),
                modified_time: None,
                native_revision_id: None,
                head_revision_id: None,
            },
            volatile: None,
        },
        parts,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_doc_in_the_store_renders_with_its_image_and_its_thread() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("ingest").join("entities.doltlite_db");
    std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    let db = RawDb::open(&store_path).await.unwrap();
    let put = |bytes: Vec<u8>, content_type: &'static str| {
        let cas = db.cas().clone();
        async move { Body::Held(cas.put(&bytes, Some(content_type)).await.unwrap()) }
    };
    let doc = capture(
        DOC,
        store::DOC_MIME,
        vec![
            Part {
                name: PART_NATIVE.to_string(),
                body: put(
                    gzip(native().to_string().as_bytes()).unwrap(),
                    "application/gzip",
                )
                .await,
            },
            Part {
                name: image_part(DOC, IMAGE_POINTER),
                body: put(PNG.to_vec(), "image/png").await,
            },
        ],
        vec![(
            "AAA",
            json!({"id": "AAA", "createdTime": "2364-03-02T10:00:00.000Z",
                   "author": {"displayName": "Geordi La Forge", "me": false},
                   "content": "Sensors confirm.",
                   "quotedFileContent": {"mimeType": "text/html", "value": "reached Farpoint"}}),
        )],
    );
    let sheet = capture(
        SHEET,
        "application/vnd.google-apps.spreadsheet",
        Vec::new(),
        Vec::new(),
    );
    let mut tx = db.pool().begin().await.unwrap();
    store_captures(
        &mut tx,
        &[&doc, &sheet],
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // The Doc was captured in no folder and has since moved into one in a
    // shared drive.
    store_places(
        db.pool(),
        &Places {
            folders: vec![json!({"id": "1Logs", "name": "Logs",
                                 "parents": ["0Bridge"], "driveId": "0Bridge"})],
            drives: vec![json!({"id": "0Bridge", "name": "Bridge"})],
            file_parents: vec![json!({"id": DOC, "parents": ["1Logs"]})],
            shortcuts: 0,
        },
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    commit_run(db.pool(), "test fixture").await.unwrap();
    db.close().await;

    let db = RawDb::open_reader(&store_path, None)
        .await
        .unwrap()
        .expect("committed");
    let listing = store::load(&db, RawRange::cold()).await.unwrap();
    // The Sheet renders nothing, and one problem row says so.
    let row = listing.not_docs_row("drive", 1).unwrap();
    assert_eq!(row.scope_key, "unrendered_files:all");
    assert_eq!(
        row.sample,
        "Not Google Docs, so not searchable: 1 spreadsheet"
    );
    assert_eq!(
        listing.docs.keys().collect::<Vec<_>>(),
        vec![DOC],
        "a Sheet does not render"
    );
    let capture = &listing.captures[DOC];
    let native = store::native(&db, capture).await.unwrap().unwrap();
    let inputs = Inputs::default();
    let md = render_doc(
        "drive",
        &DocInput {
            file_id: DOC,
            entry: &listing.docs[DOC],
            capture,
            native: Ok(&native),
            blob_step: "drive/ingest",
            comments: &listing.comments[DOC],
            places: &listing.places,
        },
        &inputs,
    )
    .unwrap();
    db.close().await;

    assert!(
        md.data_nodes.is_empty() && md.rows.iter().all(|r| !r.is_place),
        "a Doc carries no folder: {:?}",
        md.data_nodes
    );
    let listed = listing.places.containers("drive", &listing.rendered_docs);
    let mut places: Vec<(&str, Option<&str>)> = listed
        .iter()
        .map(|n| (n.kind.as_str(), n.name.as_deref()))
        .collect();
    places.sort();
    assert_eq!(
        places,
        vec![("Folder", Some("Logs")), ("Shared Drive", Some("Bridge"))]
    );
    assert_eq!(
        md.rows[0].place_uuid,
        Some(ids::folder("drive", "1Logs").uuid)
    );

    let text = join(&md.sections);
    let image = text
        .split("![NCC-1701-D](")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("no image link in {text}"));
    let part = image_part(DOC, IMAGE_POINTER);
    assert_eq!(
        image,
        datalib_blob_store::ref_address("drive/ingest", "capture_parts", &part),
        "the image is linked by its key"
    );
    // The key resolves to the image's bytes, with the blob store's keys
    // filled as the next `--prepare` fills them: this fixture commits
    // without a seal.
    {
        use datalib_etl::blob_cas::{cas_path_for, edges_of, sync_refs, BlobCas, Since};
        let raw = datalib_etl::doltlite_raw::open_bare(&store_path)
            .await
            .unwrap();
        let cas = BlobCas::open(&cas_path_for(&store_path)).await.unwrap();
        let edges = edges_of(&raw).await.unwrap();
        sync_refs(&raw, cas.pool(), &edges, Since::Everything)
            .await
            .unwrap();
        cas.close().await;
        raw.close().await;
        let held =
            datalib_blob_store::read_ref(&cas_path_for(&store_path), "capture_parts", &part, None)
                .await
                .unwrap()
                .expect("the key resolves");
        assert_eq!(held.bytes, PNG);
    }
    let heading = text.find("# Captain's log\n").expect(&text);
    let thread = text
        .find("<details class=\"comment-thread\">")
        .expect(&text);
    assert!(heading < thread, "{text}");
    assert!(
        text.contains("## [Geordi La Forge](datalib:handle/google/name/"),
        "{text}"
    );

    assert_eq!(md.document_uuid, ids::file("drive", DOC).uuid);
    let kinds: Vec<(&str, Option<&str>)> = md
        .rows
        .iter()
        .map(|r| (r.kind.as_str(), r.author_handle.as_deref()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("Google Doc", Some("email:picard@enterprise.test")),
            ("Google Doc Comment", Some("google:name/Geordi La Forge")),
        ]
    );
    assert!(md.problems.is_empty(), "{:?}", md.problems);
    let read: Vec<String> = inputs
        .declared()
        .iter()
        .map(|i| format!("{}:{}", i.table, i.id))
        .collect();
    for table in [
        "files",
        "captures",
        "capture_parts",
        "comments",
        "file_parents",
        "folders",
        "drives",
    ] {
        assert!(
            read.iter().any(|r| r.starts_with(&format!("{table}:"))),
            "{table} not declared: {read:?}"
        );
    }
}

/// A Doc whose native JSON the store has lost still renders its title
/// and comments, with the loss on it, so a cold render and an
/// incremental one agree on what exists.
#[test]
fn a_doc_whose_text_is_lost_renders_with_the_loss_on_it() {
    use datalib_schema::problems::{Problem, Reason};
    let doc = capture(DOC, store::DOC_MIME, Vec::new(), Vec::new());
    let entry: Value = serde_json::from_str(&doc.file.row.id_and_payload.payload).unwrap();
    let lost = Problem::field("native", Reason::BlobMissing, "the blob store has lost it");
    let md = render_doc(
        "drive",
        &DocInput {
            file_id: DOC,
            entry: &entry,
            capture: &store::Capture {
                id: CaptureRow::id_for(DOC, "12"),
                parts: Vec::new(),
            },
            native: Err(&lost),
            blob_step: "drive/ingest",
            comments: &[],
            places: &Default::default(),
        },
        &Inputs::default(),
    )
    .unwrap();
    let text = join(&md.sections);
    assert!(
        text.contains("Captain's log, supplemental") && text.contains("not in the mirror"),
        "{text}"
    );
    let reasons: Vec<Reason> = md.problems.iter().map(|p| p.reason).collect();
    assert_eq!(reasons, vec![Reason::BlobMissing]);
}

/// A Doc sits in its folder, a place, and is read together; a comment
/// thread is read together inside it, its first comment where the thread
/// sits and each reply inside the thread. The folder is named, under the
/// folder above it.
#[test]
fn a_doc_sits_in_its_folder_and_its_threads_inside_it() {
    let entry = json!({
        "id": DOC, "name": "Captain's log, supplemental", "mimeType": store::DOC_MIME,
        "createdTime": "2364-03-01T08:00:00.000Z", "parents": ["0BridgeLogs"],
    });
    let comment = json!({
        "author": {"displayName": "Geordi La Forge"}, "content": "Warp core?",
        "createdTime": "2364-03-01T09:00:00.000Z",
        "replies": [{"id": "r1", "author": {"displayName": "Data"}, "content": "Stable.",
                     "createdTime": "2364-03-01T10:00:00.000Z"}],
    });
    let md = render_doc(
        "drive",
        &DocInput {
            file_id: DOC,
            entry: &entry,
            capture: &store::Capture {
                id: CaptureRow::id_for(DOC, "12"),
                parts: Vec::new(),
            },
            native: Ok(&native()),
            blob_step: "drive/ingest",
            comments: &[(format!("{DOC}#c1"), comment)],
            places: &tree::Places {
                folders: HashMap::from([
                    (
                        "0BridgeLogs".to_string(),
                        tree::Folder {
                            name: Some("Bridge logs".into()),
                            parent: Some("0Root".into()),
                        },
                    ),
                    (
                        "0Root".to_string(),
                        tree::Folder {
                            name: Some("My Drive".into()),
                            parent: None,
                        },
                    ),
                ]),
                drives: HashMap::new(),
                file_parents: HashMap::new(),
            },
        },
        &Inputs::default(),
    )
    .unwrap();
    // kind, name, is a place, read together, parent
    type Role<'a> = (&'a str, Option<&'a str>, bool, bool, Option<&'a str>);
    assert_eq!(md.data_nodes, [], "each node is a row");
    let nodes: Vec<_> = md.rows.iter().filter(|r| r.owner_uuid.is_some()).collect();
    let roles: Vec<Role> = nodes
        .iter()
        .map(|n| {
            (
                n.kind.as_str(),
                n.name.as_deref(),
                n.is_place,
                n.read_together,
                n.parent_uuid.as_deref(),
            )
        })
        .collect();
    let folder = ids::folder("drive", "0BridgeLogs").uuid;
    let file = md.document_uuid.as_str();
    let thread = md.rows[1].uuid.as_str();
    assert_eq!(
        roles,
        vec![
            (
                "Google Doc",
                Some("Captain's log, supplemental"),
                false,
                true,
                Some(folder.as_str())
            ),
            (
                "Google Doc Comment",
                Some("Warp core?"),
                false,
                true,
                Some(file)
            ),
        ]
    );
    assert_eq!(nodes[1].uuid, thread);
    let at: Vec<(Option<&str>, Option<&str>, Option<&str>)> = md
        .rows
        .iter()
        .map(|r| {
            (
                r.parent_uuid.as_deref(),
                r.read_uuid.as_deref(),
                r.place_uuid.as_deref(),
            )
        })
        .collect();
    let folder = Some(folder.as_str());
    assert_eq!(
        at,
        vec![
            (folder, None, folder),
            (Some(file), Some(file), folder),
            (Some(thread), Some(thread), folder),
        ]
    );
}
