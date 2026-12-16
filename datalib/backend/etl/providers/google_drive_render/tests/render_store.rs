//! A Doc, a Sheet and a deck written into a real raw store the way the
//! download writes them, then read back and rendered: the store reads (JSONB payloads, the
//! gzipped native JSON in the CAS, the image parts) are what the unit
//! tests cannot reach.

use datalib_etl::doltlite_raw::{commit_run, WirePayload};
use datalib_etl_google_drive::ingest::db::{
    store_captures, store_places, Body, Capture, Part, Places, Split,
};
use datalib_etl_google_drive::ingest::schema_raw::{
    image_part, native_part, CaptureRow, CommentRow, FileRow,
};
use datalib_etl_google_drive::ingest::shape::gzip;
use datalib_etl_google_drive::ingest::RawDb;
use datalib_etl_google_drive_render::render::{render_file, FileInput};
use datalib_etl_google_drive_render::{ids, store, tree};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_etl_render::section::join;
use datalib_schema::problems::ProblemRow;
use serde_json::{json, Value};
use std::collections::HashMap;

const DOC: &str = "1PicardLogSupplemental";
const SHEET: &str = "1LaForgeDutyRoster";
const DECK: &str = "1RikerAwayTeamBriefing";
const FORM: &str = "1CrusherSickbayForm";
const DECK_IMAGE: &str = "/slides/0/pageElements/0/image/contentUrl";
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
                                         "paragraphStyle": {"namedStyleType": "HEADING_1",
                                                            "headingId": "h.log"}}},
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
                name: native_part(DOC),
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
    let sheet_native = json!({"spreadsheetId": SHEET, "sheets": [{"data": [{"rowData": [
        {"values": [{"formattedValue": "Shift"}, {"formattedValue": "Officer"}]},
        {"values": [{"formattedValue": "Alpha"}, {"formattedValue": "La Forge"}]},
    ]}]}]});
    let sheet = capture(
        SHEET,
        store::SHEET_MIME,
        vec![Part {
            name: native_part(SHEET),
            body: put(
                gzip(sheet_native.to_string().as_bytes()).unwrap(),
                "application/gzip",
            )
            .await,
        }],
        Vec::new(),
    );
    let deck_native = json!({"presentationId": DECK, "title": "Away team", "slides": [
        {"objectId": "p1", "pageElements": [{"objectId": "i", "title": "Farpoint Station", "image": {}}]}]});
    let deck = capture(
        DECK,
        "application/vnd.google-apps.presentation",
        vec![
            Part {
                name: native_part(DECK),
                body: put(
                    gzip(deck_native.to_string().as_bytes()).unwrap(),
                    "application/gzip",
                )
                .await,
            },
            Part {
                name: image_part(DECK, DECK_IMAGE),
                body: put(PNG.to_vec(), "image/png").await,
            },
        ],
        Vec::new(),
    );
    let form = capture(
        FORM,
        "application/vnd.google-apps.form",
        Vec::new(),
        Vec::new(),
    );
    let mut tx = db.pool().begin().await.unwrap();
    store_captures(
        &mut tx,
        &[&doc, &sheet, &deck, &form],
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
    // The form renders nothing, and one problem row says so.
    let row = listing.unrendered_row("drive", 1).unwrap();
    assert_eq!(row.scope_key, "unrendered_files:all");
    assert_eq!(
        row.sample,
        "Not Google Docs, Sheets or Slides, so not searchable: 1 form"
    );
    assert_eq!(listing.documents, vec![SHEET, DOC, DECK]);
    assert_eq!(listing.others, vec![FORM]);
    let account = store::account(&db)
        .await
        .unwrap()
        .expect("the owner marked me");
    assert_eq!(account.handle.as_str(), "email:picard@enterprise.test");
    assert_eq!(account.name.as_deref(), Some("Jean-Luc Picard"));
    let page = store::load_page(&db, &listing.documents).await.unwrap();
    let sheet_capture = &page.captures[SHEET];
    let sheet_native = store::native(&db, SHEET, sheet_capture)
        .await
        .unwrap()
        .unwrap();
    let sheet_md = render_file(
        "drive",
        &FileInput {
            file_id: SHEET,
            entry: &page.entries[SHEET],
            capture: sheet_capture,
            native: Ok(&sheet_native),
            blob_step: "drive/ingest",
            comments: &[],
            places: &listing.places,
        },
        &Inputs::default(),
    )
    .unwrap();
    assert_eq!(sheet_md.rows[0].kind.as_str(), "Google Sheet");
    let sheet_text = join(&sheet_md.sections);
    assert!(
        sheet_text.contains("| Shift | Officer |\n| --- | --- |\n| Alpha | La Forge |\n"),
        "{sheet_text}"
    );
    let deck_capture = &page.captures[DECK];
    let deck_native = store::native(&db, DECK, deck_capture)
        .await
        .unwrap()
        .unwrap();
    let deck_md = render_file(
        "drive",
        &FileInput {
            file_id: DECK,
            entry: &page.entries[DECK],
            capture: deck_capture,
            native: Ok(&deck_native),
            blob_step: "drive/ingest",
            comments: &[],
            places: &listing.places,
        },
        &Inputs::default(),
    )
    .unwrap();
    assert_eq!(deck_md.rows[0].kind.as_str(), "Google Slides");
    let deck_text = join(&deck_md.sections);
    assert!(
        deck_text
            .contains("# Slide 1\n\n![Farpoint Station](/data/drive/ingest/ref/capture_parts/"),
        "{deck_text}"
    );
    assert!(deck_md.problems.is_empty(), "{:?}", deck_md.problems);
    let capture = &page.captures[DOC];
    let native = store::native(&db, DOC, capture).await.unwrap().unwrap();
    let inputs = Inputs::default();
    let md = render_file(
        "drive",
        &FileInput {
            file_id: DOC,
            entry: &page.entries[DOC],
            capture,
            native: Ok(&native),
            blob_step: "drive/ingest",
            comments: &page.comments[DOC],
            places: &listing.places,
        },
        &inputs,
    )
    .unwrap();
    db.close().await;

    assert!(
        md.rows.iter().all(|r| !r.is_place),
        "a Doc holds no folder: {:?}",
        md.rows
    );

    // A heading is a row in the Doc, and a comment thread sits in the
    // heading whose part it was made on.
    let log = md
        .rows
        .iter()
        .find(|r| r.kind == "Heading")
        .unwrap_or_else(|| panic!("no heading: {:?}", md.rows));
    assert_eq!(log.name.as_deref(), Some("Captain's log"));
    assert_eq!(log.parent_uuid.as_deref(), Some(md.rows[0].uuid.as_str()));
    assert_eq!(log.document_uuid, Some(md.document_uuid.clone()));
    let thread = md
        .rows
        .iter()
        .find(|r| r.kind == "Google Doc Comment")
        .expect("the thread");
    assert_eq!(thread.parent_uuid.as_deref(), Some(log.uuid.as_str()));
    assert!(
        join(&md.sections).contains(&format!("data-section-uuid=\"{}\"", log.uuid)),
        "the heading's part is boxed under its row"
    );
    let listed = listing.places.containers("drive", &listing.all_documents);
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
            ("Heading", None),
            ("Opening", None),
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
    let md = render_file(
        "drive",
        &FileInput {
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
    let md = render_file(
        "drive",
        &FileInput {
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
    // kind, name, is a place, parent
    type Role<'a> = (&'a str, Option<&'a str>, bool, Option<&'a str>);
    // The Doc's heading and its opening are rows of their own; this
    // thread quotes nothing, so it sits in the group of threads tied to
    // no text rather than in the heading.
    let rows: Vec<_> = md
        .rows
        .iter()
        .filter(|r| !["Heading", "Opening", "Part"].contains(&r.kind.as_str()))
        .collect();
    let unplaced = md
        .rows
        .iter()
        .find(|r| r.name.as_deref() == Some("Comments not tied to the text"))
        .expect("the group of threads tied to no text");
    assert_eq!(
        unplaced.parent_uuid.as_deref(),
        Some(md.document_uuid.as_str())
    );
    let unplaced = Some(unplaced.uuid.as_str());
    let nodes: Vec<_> = rows.iter().take(2).collect();
    let roles: Vec<Role> = nodes
        .iter()
        .map(|n| {
            (
                n.kind.as_str(),
                n.name.as_deref(),
                n.is_place,
                n.parent_uuid.as_deref(),
            )
        })
        .collect();
    let folder = ids::folder("drive", "0BridgeLogs").uuid;
    let file = md.document_uuid.as_str();
    let thread = rows[1].uuid.as_str();
    assert_eq!(
        roles,
        vec![
            (
                "Google Doc",
                Some("Captain's log, supplemental"),
                false,
                Some(folder.as_str())
            ),
            ("Google Doc Comment", Some("Warp core?"), false, unplaced),
        ]
    );
    assert_eq!(nodes[1].uuid, thread);
    let at: Vec<(Option<&str>, Option<&str>, Option<&str>)> = rows
        .iter()
        .map(|r| {
            (
                r.parent_uuid.as_deref(),
                r.document_uuid.as_deref(),
                r.place_uuid.as_deref(),
            )
        })
        .collect();
    let folder = Some(folder.as_str());
    assert_eq!(
        at,
        vec![
            (folder, Some(file), folder),
            (unplaced, Some(file), folder),
            (Some(thread), Some(file), folder),
        ]
    );
}

fn a_comment(text: &str) -> Value {
    json!({"id": "AAA", "createdTime": "2364-03-02T10:00:00.000Z",
           "author": {"displayName": "Geordi La Forge", "me": false},
           "content": text})
}

/// Docs `0Log0` … `0Log{n-1}`, each captured with a comment, committed;
/// returns the store's path and the commit.
async fn many_docs(dir: &std::path::Path, n: usize) -> (std::path::PathBuf, String) {
    let store_path = dir.join("ingest").join("entities.doltlite_db");
    std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    let db = RawDb::open(&store_path).await.unwrap();
    let docs: Vec<Capture> = (0..n)
        .map(|i| {
            capture(
                &format!("0Log{i}"),
                store::DOC_MIME,
                Vec::new(),
                vec![("AAA", a_comment("Sensors confirm."))],
            )
        })
        .collect();
    let mut tx = db.pool().begin().await.unwrap();
    store_captures(
        &mut tx,
        &docs.iter().collect::<Vec<_>>(),
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let head = commit_run(db.pool(), "seed").await.unwrap().unwrap();
    db.close().await;
    (store_path, head)
}

/// A run narrowed to one Doc whose comment changed reads that Doc's
/// listing entry and comment and no other's: the entries and comments
/// were once read whole on every run, whatever the diff named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_narrowed_run_reads_only_the_changed_docs_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (store_path, head) = many_docs(dir.path(), 10).await;
    let db = RawDb::open(&store_path).await.unwrap();
    let edited = capture(
        "0Log3",
        store::DOC_MIME,
        Vec::new(),
        vec![("AAA", a_comment("Sensors confirm. Shields up."))],
    );
    let mut tx = db.pool().begin().await.unwrap();
    store_captures(
        &mut tx,
        &[&edited],
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    commit_run(db.pool(), "a comment edited").await.unwrap();
    db.close().await;

    let recording = datalib_sql_work::record_under(dir.path());
    let db = RawDb::open_reader(&store_path, None)
        .await
        .unwrap()
        .expect("committed");
    let none = std::collections::HashSet::new();
    let warm = RawRange {
        cursor: Some(&head),
        pin: None,
        stale: Some(&none),
    };
    let listing = store::load(&db, warm).await.unwrap();
    let page = store::load_page(&db, &listing.documents).await.unwrap();
    let ran = recording.take();
    db.close().await;
    assert_eq!(listing.documents, vec!["0Log3"]);
    assert_eq!(page.comments["0Log3"].len(), 1);
    let payloads_read = |table: &str| -> u64 {
        ran.iter()
            .filter(|r| {
                r.sql
                    .contains(&format!("json(payload) AS payload FROM {table}"))
                    || r.sql.contains(&format!("JOIN {table} t"))
            })
            .map(|r| r.work.rows)
            .sum()
    };
    assert_eq!(payloads_read("files"), 1, "{ran:#?}");
    assert_eq!(payloads_read("comments"), 1, "{ran:#?}");
}

/// A Doc read in a page of its own renders what it renders read in a
/// page with others: nothing a page reads for one Doc reaches another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_doc_a_page_renders_what_one_page_does() {
    let dir = tempfile::tempdir().unwrap();
    let (store_path, _) = many_docs(dir.path(), 3).await;
    let db = RawDb::open_reader(&store_path, None)
        .await
        .unwrap()
        .expect("committed");
    let listing = store::load(&db, RawRange::cold()).await.unwrap();
    assert_eq!(listing.documents, vec!["0Log0", "0Log1", "0Log2"]);
    let render = |page: &store::FilePage, file: &str| {
        let capture = &page.captures[file];
        format!(
            "{:?}",
            render_file(
                "drive",
                &FileInput {
                    file_id: file,
                    entry: &page.entries[file],
                    capture,
                    native: Err(&datalib_schema::problems::Problem::field(
                        "native",
                        datalib_schema::problems::Reason::BlobMissing,
                        "none in this test",
                    )),
                    blob_step: "drive/ingest",
                    comments: &page.comments[file],
                    places: &listing.places,
                },
                &Inputs::default(),
            )
            .unwrap()
        )
    };
    let whole = store::load_page(&db, &listing.documents).await.unwrap();
    for file in &listing.documents {
        let alone = store::load_page(&db, std::slice::from_ref(file))
            .await
            .unwrap();
        assert_eq!(alone.entries.len(), 1);
        assert_eq!(render(&alone, file), render(&whole, file));
    }
    db.close().await;
}

/// A Doc stored before its headings carried a `headingId` renders: its
/// headings are no rows, and one problem says so. Two problems, one per
/// heading, shared an id and failed the render store's write.
#[test]
fn headings_with_no_heading_id_are_one_problem() {
    let entry = json!({
        "id": DOC, "name": "Captain's log, supplemental", "mimeType": store::DOC_MIME,
    });
    let heading = |text: &str| {
        json!({"paragraph": {"elements": [{"textRun": {"content": text}}],
                             "paragraphStyle": {"namedStyleType": "HEADING_1"}}})
    };
    let native = json!({
        "tabs": [{"tabProperties": {"tabId": "t.0", "title": "Tab 1"},
                  "documentTab": {"body": {"content": [heading("Bridge\n"), heading("Engineering\n")]}}}]
    });
    let md = render_file(
        "drive",
        &FileInput {
            file_id: DOC,
            entry: &entry,
            capture: &store::Capture {
                id: CaptureRow::id_for(DOC, "12"),
                parts: Vec::new(),
            },
            native: Ok(&native),
            blob_step: "drive/ingest",
            comments: &[],
            places: &tree::Places::default(),
        },
        &Inputs::default(),
    )
    .unwrap();
    assert!(md.rows.iter().all(|r| r.kind != "Heading"), "{:?}", md.rows);
    let unkeyed: Vec<_> = md
        .problems
        .iter()
        .filter(|p| p.field.as_deref() == Some("headingId"))
        .collect();
    assert_eq!(unkeyed.len(), 1, "{:?}", md.problems);
    assert!(
        unkeyed[0].sample.starts_with("2 heading(s)"),
        "{:?}",
        unkeyed[0]
    );
}

/// The deck `native` renders to, its images with or without bytes, and
/// its comments.
fn deck(
    native: &Value,
    images: &[(&str, Option<&str>)],
    comments: &[(String, Value)],
) -> RenderedDocument {
    let entry = json!({
        "id": DECK, "name": "Away team",
        "mimeType": "application/vnd.google-apps.presentation",
    });
    let parts = images
        .iter()
        .map(|(pointer, blake3)| {
            let part = image_part(DECK, pointer);
            (format!("{DECK}#12#{part}"), part, blake3.map(String::from))
        })
        .collect();
    render_file(
        "drive",
        &FileInput {
            file_id: DECK,
            entry: &entry,
            capture: &store::Capture {
                id: CaptureRow::id_for(DECK, "12"),
                parts,
            },
            native: Ok(native),
            blob_step: "drive/ingest",
            comments,
            places: &tree::Places::default(),
        },
        &Inputs::default(),
    )
    .unwrap()
}

/// A box of text on a slide; `kind` is the placeholder it fills.
fn text_box(kind: Option<&str>, text: &str) -> Value {
    json!({"shape": {
        "placeholder": kind.map(|k| json!({"type": k})),
        "text": {"textElements": [
            {"paragraphMarker": {}}, {"textRun": {"content": format!("{text}\n")}}]}}})
}

fn image_problems(md: &RenderedDocument) -> Vec<&ProblemRow> {
    md.problems
        .iter()
        .filter(|p| p.field.as_deref() == Some("image"))
        .collect()
}

/// An image the download left out on purpose (too large, or linked from a
/// host that is not Google's) keeps its part, with no bytes. It was drawn
/// as a link to nothing, and no problem said so.
#[test]
fn an_image_kept_with_no_bytes_says_it_was_not_downloaded() {
    let native = json!({"slides": [{"objectId": "p1", "pageElements": [
        {"objectId": "i", "title": "Farpoint Station", "image": {}}]}]});
    let md = deck(&native, &[(DECK_IMAGE, None)], &[]);
    let text = md.markdown();
    assert!(
        text.contains("*(image not downloaded: Farpoint Station)*"),
        "{text}"
    );
    assert_eq!(image_problems(&md).len(), 1, "{:?}", md.problems);
}

/// Each slide is a row in the deck with its own text and its own part of
/// the document, and a comment made on a slide sits under it. A slide is
/// known by its `objectId`: one added above it changes "Slide 2" to
/// "Slide 3" and nothing else.
#[test]
fn a_slide_is_a_row_that_keeps_its_id_when_one_is_added_above_it() {
    let titled = json!({"objectId": "p1", "pageElements": [
        text_box(Some("TITLE"), "Away team"), text_box(None, "Beam down at 0900.")]});
    let untitled = json!({"objectId": "p2", "pageElements": [text_box(None, "Phasers on stun.")]});
    let punctuation = json!({"objectId": "p3", "pageElements": [text_box(Some("TITLE"), "?")]});
    let comments = [(
        format!("{DECK}#AAA"),
        json!({"id": "AAA", "createdTime": "2364-03-02T10:00:00.000Z",
               "author": {"displayName": "Geordi La Forge", "me": false},
               "content": "Agreed.",
               "quotedFileContent": {"value": "Phasers on stun."}}),
    )];
    let slides_of = |md: &RenderedDocument| -> Vec<(String, String)> {
        md.rows
            .iter()
            .filter(|r| r.kind == "Slide")
            .map(|r| {
                assert_eq!(r.parent_uuid.as_deref(), Some(md.document_uuid.as_str()));
                (r.uuid.clone(), r.name.clone().unwrap())
            })
            .collect()
    };
    let id = |object: &str| ids::slide("drive", DECK, object).uuid;

    let md = deck(
        &json!({"slides": [titled, untitled, punctuation]}),
        &[],
        &comments,
    );
    assert_eq!(
        slides_of(&md),
        [
            (id("p1"), "Away team".to_string()),
            (id("p2"), "Slide 2".to_string()),
            (id("p3"), "?".to_string()),
        ]
    );
    let text = md.markdown();
    let (_, second) = text
        .split_once(&format!("data-section-uuid=\"{}\"", id("p2")))
        .unwrap_or_else(|| panic!("no box for the second slide: {text}"));
    let (second, _) = second.split_once("data-section-uuid=").expect(&text);
    assert!(second.contains("Phasers on stun."), "{second}");
    let comment = md
        .rows
        .iter()
        .find(|r| r.kind == "Google Slides Comment")
        .expect("the thread");
    assert_eq!(comment.parent_uuid, Some(id("p2")));

    let added = json!({"objectId": "p9", "pageElements": [text_box(None, "Red alert.")]});
    let md = deck(
        &json!({"slides": [added, titled, untitled, punctuation]}),
        &[],
        &[],
    );
    assert_eq!(
        slides_of(&md),
        [
            (id("p9"), "Slide 1".to_string()),
            (id("p1"), "Away team".to_string()),
            (id("p2"), "Slide 3".to_string()),
            (id("p3"), "?".to_string()),
        ]
    );
}

/// Each image a deck lacks is a problem of its own, on its slide, even
/// where two on one slide are called the same. It keeps its id when an
/// element is added before it, which moves where it is in the JSON.
#[test]
fn each_missing_image_is_a_problem_of_its_own() {
    let image = |id: &str| json!({"objectId": id, "title": "Farpoint", "image": {}});
    let ids_of = |elements: Vec<Value>| -> Vec<String> {
        let md = deck(
            &json!({"slides": [{"objectId": "p1", "pageElements": elements}]}),
            &[],
            &[],
        );
        let found = image_problems(&md);
        for p in &found {
            assert_eq!(
                p.item_uuid,
                Some(ids::slide("drive", DECK, "p1").uuid),
                "{p:?}"
            );
            assert_eq!(p.sample, "Farpoint");
        }
        found.iter().map(|p| p.problem_uuid.clone()).collect()
    };
    let before = ids_of(vec![image("i1"), image("i2")]);
    assert_eq!(before.len(), 2);
    assert_ne!(before[0], before[1]);
    let after = ids_of(vec![text_box(None, "Beam down."), image("i1"), image("i2")]);
    assert_eq!(before, after);
}
