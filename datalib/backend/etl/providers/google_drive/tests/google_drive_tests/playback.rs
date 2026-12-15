//! The Google Drive download against the TNG tape (`tape.rs`).

use std::io::Read as _;
use std::path::Path;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_google_drive::ingest::{self, api, db_path_for, FetchSummary, RawDb};
use datalib_etl_google_drive_config::{
    ExportFormat, Exports, FileKind, GoogleDriveApi, PerKindExports,
};
use datalib_etl_web::http::LatchkeySettings;
use datalib_etl_web::interrupt::dump_tables;
use datalib_etl_web::playback;

use crate::tape::{self, Edition, DECK, DOC, SHEET, VIEW_ONLY_DOC};
use datalib_sql::{test_sql, test_sql_id, Sql};

pub const TABLES: &[&str] = &[
    "files",
    "revisions",
    "comments",
    "captures",
    "capture_parts",
    "revision_exports",
    "folders",
    "drives",
    "file_parents",
];

pub async fn run(playback: &Path, store: &Path) -> FetchSummary {
    run_with(playback, store, tape::api_with_odf()).await
}

async fn run_with(
    playback: impl Into<playback::Playback>,
    store: &Path,
    api: GoogleDriveApi,
) -> FetchSummary {
    let db = RawDb::open(&db_path_for(store)).await.expect("open store");
    let download = ingest::fetch(ingest::FetchOptions {
        db: db.clone(),
        latchkey: LatchkeySettings::default(),
        api,
        progress: Default::default(),
        control: Default::default(),
        sealer: None,
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    });
    let summary = playback::scope(playback, download)
        .await
        .expect("fetch under playback");
    db.commit_all("test").await.expect("commit");
    db.close().await;
    summary
}

async fn open(store: &Path) -> RawDb {
    RawDb::open(&db_path_for(store)).await.expect("open store")
}

async fn scalar(db: &RawDb, sql: Sql) -> i64 {
    sql.query_scalar().fetch_one(db.pool()).await.unwrap()
}

async fn parts_of(db: &RawDb, capture: &str) -> Vec<(String, Option<String>)> {
    test_sql!("SELECT name, blake3 FROM capture_parts WHERE owner_id = ? ORDER BY name")
        .query_as()
        .bind(capture)
        .fetch_all(db.pool())
        .await
        .unwrap()
}

async fn blob(db: &RawDb, blake3: &str) -> Vec<u8> {
    db.cas().get(blake3).await.unwrap().expect("blob").bytes
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .unwrap();
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_captures_every_file_in_its_native_form() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    let s = run(&t, &store).await;
    assert_eq!(
        (s.listed, s.owed, s.captured, s.failed, s.left),
        (3, 3, 3, 0, 0),
        "{s:?}"
    );
    assert_eq!(
        (s.exports, s.exports_declined, s.images),
        (2, 1, 2),
        "{s:?}"
    );

    let db = open(&store).await;
    assert_eq!(
        scalar(&db, test_sql!("SELECT COUNT(*) FROM files")).await,
        3
    );
    // The Sheet is read-only to this account, so Drive lists it no
    // revisions and none is asked for.
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM revisions WHERE file_id = '1PicardLogSupplemental'")
        )
        .await,
        2
    );
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM revisions WHERE file_id = '1LaForgeDutyRoster'")
        )
        .await,
        0
    );
    assert_eq!(
        scalar(&db, test_sql!("SELECT COUNT(*) FROM comments")).await,
        2
    );
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM comments WHERE payload->>'$.deleted' = 1")
        )
        .await,
        1,
        "a deleted comment is kept, marked"
    );
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM files WHERE typeof(payload) = 'blob'")
        )
        .await,
        3,
        "payloads are stored as JSONB"
    );

    // The Doc's capture: its native JSON byte for byte, its image by
    // where the JSON points at it, its export.
    let (version, head): (String, Option<String>) =
        test_sql!("SELECT version, head_revision_id FROM captures WHERE file_id = ?")
            .query_as()
            .bind(DOC)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(version, "12");
    assert_eq!(head.as_deref(), Some("29"));
    let parts = parts_of(&db, &format!("{DOC}#12")).await;
    let names: Vec<&str> = parts.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "export:1PicardLogSupplemental.odt",
            "image:1PicardLogSupplemental/tabs/0/documentTab/inlineObjects/kix.enterprise/\
             inlineObjectProperties/embeddedObject/imageProperties/contentUri",
            "native:1PicardLogSupplemental",
        ]
    );
    let native: serde_json::Value =
        serde_json::from_slice(&gunzip(&blob(&db, parts[2].1.as_deref().unwrap()).await)).unwrap();
    let mut sent = tape::doc_native(Edition::Before);
    let link = sent
        .pointer_mut("/tabs/0/documentTab/inlineObjects/kix.enterprise/inlineObjectProperties/embeddedObject/imageProperties")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("contentUri")
        .unwrap();
    let revision_id = sent.as_object_mut().unwrap().remove("revisionId").unwrap();
    assert_eq!(
        native, sent,
        "the native JSON is kept as Google sent it, less its image link and its revision id"
    );
    let volatile: String =
        test_sql!("SELECT json(volatile_payload) FROM captures_bookkeeping WHERE id = ?")
            .query_scalar()
            .bind(format!("{DOC}#12"))
            .fetch_one(db.pool())
            .await
            .unwrap();
    let volatile: serde_json::Value = serde_json::from_str(&volatile).unwrap();
    assert_eq!(
        volatile["image_links"][datalib_etl_google_drive::ingest::schema_raw::image_pointer(
            &parts[1].0,
            DOC
        )
        .unwrap()],
        link
    );
    assert_eq!(volatile["revision_id"], revision_id);
    assert_eq!(
        blob(&db, parts[1].1.as_deref().unwrap()).await,
        tape::ENTERPRISE_PNG
    );
    assert_eq!(
        blob(&db, parts[0].1.as_deref().unwrap()).await,
        tape::DOC_ODT_BEFORE
    );

    // The deck's export was declined: its part has no bytes, the capture
    // is held, and a warning says why.
    let deck = parts_of(&db, &format!("{DECK}#30")).await;
    assert_eq!(deck[0], (format!("export:{DECK}.odp"), None));
    assert!(deck
        .iter()
        .any(|(p, b)| *p == format!("native:{DECK}") && b.is_some()));
    let [lost] = left_out(&db, &format!("files:{DECK}"))
        .await
        .try_into()
        .unwrap();
    assert_eq!(lost.what(), "over_size_limit nulled warning - -");
    assert!(lost.sample.contains("odp"), "{lost:?}");

    let held: Vec<(String, Option<String>)> =
        test_sql!("SELECT id, held_version FROM files_bookkeeping ORDER BY id")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(
        held,
        vec![
            (SHEET.to_string(), Some("7".to_string())),
            (DOC.to_string(), Some("12".to_string())),
            (DECK.to_string(), Some("30".to_string())),
        ]
    );

    // Old revisions: revision 1's export came by way of its redirect;
    // revision 29 is listed but gone, kept as an edge with no bytes and a
    // warning; the deck's revision is not asked for, as a deck's links
    // ignore the revision.
    assert_eq!(
        (s.revision_exports, s.revision_exports_gone),
        (1, 1),
        "{s:?}"
    );
    let exports: Vec<(String, Option<String>)> =
        test_sql!("SELECT id, blake3 FROM revision_exports ORDER BY id")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(exports.len(), 2, "{exports:?}");
    assert_eq!(exports[0].0, format!("{DOC}#1#export:{DOC}:1.odt"));
    assert_eq!(
        blob(&db, exports[0].1.as_deref().unwrap()).await,
        tape::DOC_ODT_REV1
    );
    assert_eq!(exports[1], (format!("{DOC}#29#export:{DOC}:29.odt"), None));
    let gone: String = test_sql!("SELECT severity FROM problems WHERE scope_key = ?")
        .query_scalar()
        .bind(format!("revision_exports:{DOC}#29#export:{DOC}:29.odt"))
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(gone, "warning");
    db.close().await;
}

/// The download listed no folders, so a file's `parents` named ids
/// nothing could name. Every folder is kept as listed, My Drive's root
/// with them, and each shared drive by its name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_folder_and_shared_drive_is_kept_as_listed() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let s = run(&tape::tape(d.path(), Edition::Before), &store).await;
    assert_eq!((s.folders, s.drives), (4, 1), "{s:?}");
    let db = open(&store).await;
    let folders: Vec<(String, String)> =
        test_sql!("SELECT id, json(payload) FROM folders ORDER BY id")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    let folders: Vec<(&str, serde_json::Value)> = folders
        .iter()
        .map(|(id, p)| (id.as_str(), serde_json::from_str(p).unwrap()))
        .collect();
    assert_eq!(
        folders,
        vec![
            (
                tape::ROOT,
                serde_json::json!({"id": tape::ROOT, "name": "My Drive"})
            ),
            (
                "1FolderAwayTeams",
                serde_json::json!({"id": "1FolderAwayTeams", "name": "Away teams",
                                   "parents": [tape::ROOT, "1FolderLogs"]}),
            ),
            (
                "1FolderBriefings",
                serde_json::json!({"id": "1FolderBriefings", "name": "Briefings",
                                   "parents": [tape::BRIDGE_DRIVE],
                                   "driveId": tape::BRIDGE_DRIVE}),
            ),
            (
                "1FolderLogs",
                serde_json::json!({"id": "1FolderLogs", "name": "Captain's logs",
                                   "parents": [tape::ROOT]}),
            ),
        ],
        "parents is sorted, so a second read stores the same bytes"
    );
    let drive: String =
        test_sql!("SELECT payload->>'$.name' FROM drives WHERE id = '0ABridgeDrive'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(drive, "Bridge");
    db.close().await;
}

/// Nothing is owed for a folder: its listing entry is all there is, so a
/// rename lands on the next run, and a folder that leaves the listing
/// keeps its row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_folder_is_renamed_on_the_next_run() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(&tape::tape(d.path(), Edition::Before), &store).await;
    let t = tape::tape(d.path(), Edition::After);
    let mut folders = tape::folders();
    folders[0]["name"] = "Personal logs".into();
    folders.pop();
    tape::places(&t, folders);
    run(&t, &store).await;
    let db = open(&store).await;
    let names: Vec<(String, String)> =
        test_sql!("SELECT id, payload->>'$.name' FROM folders ORDER BY id")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(
        names,
        [
            (tape::ROOT, "My Drive"),
            ("1FolderAwayTeams", "Away teams"),
            ("1FolderBriefings", "Briefings"),
            ("1FolderLogs", "Personal logs"),
        ]
        .map(|(id, name)| (id.to_string(), name.to_string()))
    );
    db.close().await;
}

/// Moving a file need not move its `version`, and when it does a second
/// capture of an unedited file is waste. Either way the folders it is in
/// are taken from every run's listing, and nothing is captured for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_file_is_moved_on_the_next_run_without_a_capture() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(&tape::tape(d.path(), Edition::Before), &store).await;
    let parents = |db: &RawDb| {
        let pool = db.pool().clone();
        async move {
            let got: String = test_sql!("SELECT json(payload) FROM file_parents WHERE id = ?")
                .query_scalar()
                .bind(DOC)
                .fetch_one(&pool)
                .await
                .unwrap();
            serde_json::from_str::<serde_json::Value>(&got).unwrap()
        }
    };
    let db = open(&store).await;
    assert_eq!(parents(&db).await, serde_json::json!({"id": DOC}));
    let files_before = dump_tables(db.pool(), &["files", "captures"])
        .await
        .unwrap();
    db.close().await;

    // A tape with the listing and nothing else: a capture would miss.
    let moved = d.path().join("moved");
    let mut doc = tape::entry(
        DOC,
        FileKind::Document,
        12,
        "Captain's log, supplemental",
        2,
    );
    doc["parents"] = serde_json::json!(["1FolderLogs", "1FolderAwayTeams"]);
    tape::listing(
        &moved,
        vec![
            doc,
            tape::entry(
                SHEET,
                FileKind::Spreadsheet,
                7,
                "Engineering duty roster",
                2,
            ),
        ],
        vec![tape::entry(
            DECK,
            FileKind::Presentation,
            30,
            "Away team briefing",
            2,
        )],
    );
    let s = run(&moved, &store).await;
    assert_eq!((s.owed, s.captured, s.failed), (0, 0, 0), "{s:?}");
    let db = open(&store).await;
    assert_eq!(
        parents(&db).await,
        serde_json::json!({"id": DOC, "parents": ["1FolderAwayTeams", "1FolderLogs"]})
    );
    assert_eq!(
        dump_tables(db.pool(), &["files", "captures"])
            .await
            .unwrap(),
        files_before
    );
    db.close().await;
}

/// A shortcut is where a person keeps a file in a second folder. Each
/// one pointing at a listed file is kept on that file's `file_parents`
/// row, and one deleted is gone from it on the next run; a shortcut to
/// anything else is listed and kept nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_files_shortcuts_are_kept_with_its_parents_and_follow_the_listing() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let t = tape::tape(d.path(), Edition::Before);
    let shortcut = |id: &str, parent: &str, target: &str| {
        serde_json::json!({"id": id, "parents": [parent],
                           "shortcutDetails": {"targetId": target}})
    };
    tape::places_with(
        &t,
        tape::folders(),
        vec![
            shortcut("1ShortcutBriefings", "1FolderBriefings", DOC),
            shortcut("1ShortcutAwayTeams", "1FolderAwayTeams", DOC),
            shortcut("1ShortcutToAFolder", tape::ROOT, "1FolderLogs"),
        ],
    );
    let s = run(&t, &store).await;
    assert_eq!(s.shortcuts, 3, "{s:?}");
    let rows = |store: std::path::PathBuf| async move {
        let db = open(&store).await;
        let got: Vec<String> = test_sql!("SELECT json(payload) FROM file_parents ORDER BY id")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
        db.close().await;
        got.iter()
            .map(|p| serde_json::from_str::<serde_json::Value>(p).unwrap())
            .collect::<Vec<_>>()
    };
    let doc = |shortcuts: serde_json::Value| {
        let mut row = serde_json::json!({"id": DOC});
        if shortcuts != serde_json::Value::Null {
            row["shortcuts"] = shortcuts;
        }
        row
    };
    let with_both = rows(store.clone()).await;
    assert_eq!(
        with_both.iter().find(|r| r["id"] == DOC),
        Some(&doc(serde_json::json!([
            {"id": "1ShortcutAwayTeams", "parents": ["1FolderAwayTeams"]},
            {"id": "1ShortcutBriefings", "parents": ["1FolderBriefings"]},
        ])))
    );
    assert!(
        with_both
            .iter()
            .filter(|r| r["id"] != DOC)
            .all(|r| r.get("shortcuts").is_none()),
        "{with_both:?}"
    );

    let t = tape::tape(d.path(), Edition::Before);
    tape::places_with(
        &t,
        tape::folders(),
        vec![shortcut("1ShortcutAwayTeams", "1FolderAwayTeams", DOC)],
    );
    run(&t, &store).await;
    assert_eq!(
        rows(store.clone()).await.iter().find(|r| r["id"] == DOC),
        Some(&doc(serde_json::json!([
            {"id": "1ShortcutAwayTeams", "parents": ["1FolderAwayTeams"]},
        ])))
    );
}

/// Had a shortcut listing that failed partway been taken as the whole,
/// every file its missing pages pointed at would leave the folders they
/// are in. That run changes no file's folders, and says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shortcut_listing_cut_short_changes_no_files_folders() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let t = tape::tape(d.path(), Edition::Before);
    tape::places_with(
        &t,
        tape::folders(),
        vec![serde_json::json!({"id": "1ShortcutAwayTeams",
                                "parents": ["1FolderAwayTeams"],
                                "shortcutDetails": {"targetId": DOC}})],
    );
    run(&t, &store).await;
    let db = open(&store).await;
    let before = dump_tables(db.pool(), &["file_parents"]).await.unwrap();
    db.close().await;

    let t = tape::tape(d.path(), Edition::Before);
    tape::put(
        &t,
        api::req_json(&api::shortcuts_url(None)),
        tape::bytes(404, b"{}"),
    );
    run(&t, &store).await;
    let db = open(&store).await;
    assert_eq!(
        dump_tables(db.pool(), &["file_parents"]).await.unwrap(),
        before
    );
    let severity: String = test_sql!("SELECT severity FROM problems WHERE scope_key = ?")
        .query_scalar()
        .bind("listing:shortcuts")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(severity, "error");
    db.close().await;
}

/// A store from before the download listed folders gets them, and every
/// file's parents, from the next run's listing alone: the open creates
/// the tables, nothing held is owed again, and nothing is captured.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_from_before_folders_gets_them_without_a_capture() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(&tape::tape(d.path(), Edition::Before), &store).await;
    let db = open(&store).await;
    for table in ["folders", "drives", "file_parents"] {
        for t in [table.to_string(), format!("{table}_bookkeeping")] {
            Sql::dynamic(test_sql_id!(), format!("DROP TABLE {t}"))
                .query()
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
    db.commit_all("the shape before folders").await.unwrap();
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('folders', 'drives', 'file_parents')")
        )
        .await,
        0
    );
    let held = dump_tables(db.pool(), &["files", "captures", "capture_parts"])
        .await
        .unwrap();
    db.close().await;

    let only_listing = d.path().join("only-listing");
    tape::listing(
        &only_listing,
        vec![
            tape::entry(
                DOC,
                FileKind::Document,
                12,
                "Captain's log, supplemental",
                2,
            ),
            tape::entry(
                SHEET,
                FileKind::Spreadsheet,
                7,
                "Engineering duty roster",
                2,
            ),
        ],
        vec![tape::entry(
            DECK,
            FileKind::Presentation,
            30,
            "Away team briefing",
            2,
        )],
    );
    let s = run(&only_listing, &store).await;
    assert_eq!(
        (s.owed, s.captured, s.folders, s.drives),
        (0, 0, 4, 1),
        "{s:?}"
    );
    let db = open(&store).await;
    assert_eq!(
        scalar(&db, test_sql!("SELECT COUNT(*) FROM folders")).await,
        4
    );
    assert_eq!(
        scalar(&db, test_sql!("SELECT COUNT(*) FROM file_parents")).await,
        3
    );
    assert_eq!(
        dump_tables(db.pool(), &["files", "captures", "capture_parts"])
            .await
            .unwrap(),
        held
    );
    db.close().await;
}

/// A plain download past the size cap failed its whole capture, a Doc
/// lost for one large image, and an old revision's export was owed again
/// every run. Each is left out now, with a warning, and the rest kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_past_the_size_cap_is_left_out_with_a_warning() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    // Every image and the signed revision export are plain; one byte
    // is less than any of them.
    let s = run_with(
        playback::Playback::at(&t).max_bytes(1),
        &store,
        tape::api_with_odf(),
    )
    .await;
    assert_eq!((s.captured, s.failed, s.images), (3, 0, 0), "{s:?}");

    let db = open(&store).await;
    let doc = parts_of(&db, &format!("{DOC}#12")).await;
    let image = doc.iter().find(|(p, _)| p.starts_with("image:")).unwrap();
    assert_eq!(image.1, None, "{doc:?}");
    assert!(doc
        .iter()
        .any(|(p, b)| *p == format!("native:{DOC}") && b.is_some()));
    let [lost] = left_out(&db, &format!("files:{DOC}"))
        .await
        .try_into()
        .unwrap();
    assert_eq!(
        lost.what(),
        "over_size_limit nulled warning - /tabs/0/documentTab/inlineObjects/kix.enterprise/inlineObjectProperties/embeddedObject/imageProperties/contentUri"
    );
    assert!(lost.sample.contains("image"), "{lost:?}");

    let [lost] = left_out(&db, &format!("revision_exports:{DOC}#1#export:{DOC}:1.odt"))
        .await
        .try_into()
        .unwrap();
    assert_eq!(lost.what(), "over_size_limit dropped warning - -");
    assert!(lost.sample.contains("MiB"), "{lost:?}");
    db.close().await;
}

/// An image link in the native JSON went out to plain curl whatever host
/// it named. One on any host but Google's content hosts is not asked
/// for: the Doc is kept without that image, and a warning names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_link_off_googles_hosts_is_not_fetched() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let elsewhere = "https://holodeck.example/docs-images-rt/enterprise-d";
    let mut native = tape::doc_native(Edition::Before);
    *native
        .pointer_mut(
            "/tabs/0/documentTab/inlineObjects/kix.enterprise/inlineObjectProperties\
             /embeddedObject/imageProperties/contentUri",
        )
        .expect("the tape's Doc has an image") = elsewhere.into();
    tape::put(
        &t,
        api::req_bytes(&api::native_url(FileKind::Document, DOC, true)),
        datalib_etl_web::synthesize::json_response(&native),
    );
    // It answers, so a request for it would store it.
    tape::put(
        &t,
        api::req_signed(elsewhere),
        tape::bytes(200, tape::ENTERPRISE_PNG),
    );
    let store = d.path().join("store");
    let s = run(&t, &store).await;
    assert_eq!((s.captured, s.failed), (3, 0), "{s:?}");

    let db = open(&store).await;
    let doc = parts_of(&db, &format!("{DOC}#12")).await;
    let image = doc.iter().find(|(p, _)| p.starts_with("image:")).unwrap();
    assert_eq!(image.1, None, "{doc:?}");
    let [lost] = left_out(&db, &format!("files:{DOC}"))
        .await
        .try_into()
        .unwrap();
    assert_eq!(
        lost.what(),
        "deliberate_loss nulled warning google_hosts_only /tabs/0/documentTab/inlineObjects/kix.enterprise/inlineObjectProperties/embeddedObject/imageProperties/contentUri"
    );
    assert!(lost.sample.ends_with(elsewhere), "{lost:?}");
    db.close().await;
}

/// The Docs API refuses a Doc's suggestions (403) to an account that may
/// only view it, so asking for them inline left every such Doc owed
/// forever. Its listing entry says so up front, and it is read without
/// them, in the mode Google answers with, which the stored JSON keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_doc_the_account_may_only_view_is_read_without_suggestions() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    tape::view_only_doc(&t, true);
    let store = d.path().join("store");
    let s = run(&t, &store).await;
    assert_eq!((s.listed, s.captured, s.failed), (4, 4, 0), "{s:?}");

    let db = open(&store).await;
    let parts = parts_of(&db, &format!("{VIEW_ONLY_DOC}#5")).await;
    let names: Vec<&str> = parts.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        names,
        vec![
            format!("export:{VIEW_ONLY_DOC}.odt"),
            format!("native:{VIEW_ONLY_DOC}")
        ]
    );
    let native: serde_json::Value =
        serde_json::from_slice(&gunzip(&blob(&db, parts[1].1.as_deref().unwrap()).await)).unwrap();
    let mut sent = tape::view_only_native();
    sent.as_object_mut().unwrap().remove("revisionId").unwrap();
    assert_eq!(native, sent);
    assert_eq!(native["suggestionsViewMode"], "PREVIEW_WITHOUT_SUGGESTIONS");
    db.close().await;
}

/// Drive refuses to export a file whose owner turned off download
/// (`cannotExportFile`), which failed the whole capture though its native
/// JSON reads fine. Its listing entry says so, so no export is asked for:
/// the capture is kept with an empty export part and a warning.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_doc_the_account_may_not_download_is_kept_without_its_export() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    tape::view_only_doc(&t, false);
    let store = d.path().join("store");
    let s = run(&t, &store).await;
    assert_eq!((s.listed, s.captured, s.failed), (4, 4, 0), "{s:?}");
    assert_eq!((s.exports, s.exports_declined), (2, 2), "{s:?}");

    let db = open(&store).await;
    let parts = parts_of(&db, &format!("{VIEW_ONLY_DOC}#5")).await;
    assert_eq!(parts[0], (format!("export:{VIEW_ONLY_DOC}.odt"), None));
    assert_eq!(parts[1].0, format!("native:{VIEW_ONLY_DOC}"));
    assert!(parts[1].1.is_some());
    let [lost] = left_out(&db, &format!("files:{VIEW_ONLY_DOC}"))
        .await
        .try_into()
        .unwrap();
    assert_eq!(lost.what(), "forbidden nulled warning - -");
    assert!(
        lost.sample.contains("odt") && lost.sample.contains("download"),
        "{lost:?}"
    );
    db.close().await;
}

/// A file whose `version` has not moved is not fetched again, whatever
/// else its listing entry says: an export is not byte-stable, so a
/// second one would store a copy of the same version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_account_costs_the_listing_and_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(&tape::tape(d.path(), Edition::Before), &store).await;
    let db = open(&store).await;
    let before = dump_tables(db.pool(), TABLES).await.unwrap();
    db.close().await;

    // A tape with the listing and nothing else: any capture would miss.
    let only_listing = d.path().join("only-listing");
    tape::listing(
        &only_listing,
        vec![
            tape::entry(
                DOC,
                FileKind::Document,
                12,
                "Captain's log, supplemental",
                2,
            ),
            tape::entry(
                SHEET,
                FileKind::Spreadsheet,
                7,
                "Engineering duty roster",
                2,
            ),
        ],
        vec![tape::entry(
            DECK,
            FileKind::Presentation,
            30,
            "Away team briefing",
            2,
        )],
    );
    let s = run(&only_listing, &store).await;
    assert_eq!(
        (s.listed, s.owed, s.captured, s.failed),
        (3, 0, 0, 0),
        "{s:?}"
    );
    let db = open(&store).await;
    assert_eq!(dump_tables(db.pool(), TABLES).await.unwrap(), before);
    // Each run leaves its row in `sync_runs`, and the second one says it
    // owed nothing: that is what the manual e2e reads incrementality from.
    let runs: Vec<(String, i64, i64)> = test_sql!(
        "SELECT status, json_extract(summary, '$.owed'), json_extract(summary, '$.listed') \
         FROM sync_runs ORDER BY run_id"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        runs,
        vec![("ok".to_string(), 3, 3), ("ok".to_string(), 0, 3)]
    );
    db.close().await;
}

/// A new version is a new capture beside the old one, which stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_version_is_captured_beside_the_old_one() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(&tape::tape(d.path(), Edition::Before), &store).await;
    let s = run(&tape::tape(d.path(), Edition::After), &store).await;
    assert_eq!((s.owed, s.captured, s.failed), (1, 1, 0), "{s:?}");
    // A new revision may have new images, so its image is fetched again.
    assert_eq!((s.images, s.images_held), (1, 0), "{s:?}");
    // Only the new revision's export is fetched: revision 1's is held,
    // and the second tape could not answer for it.
    assert_eq!(
        (s.revision_exports, s.revision_exports_gone),
        (1, 0),
        "{s:?}"
    );

    let db = open(&store).await;
    let captures: Vec<(String, Option<String>)> = test_sql!(
        "SELECT c.version, b.volatile_payload ->> '$.revision_id' \
             FROM captures c JOIN captures_bookkeeping b ON b.id = c.id \
             WHERE c.file_id = ? ORDER BY c.id"
    )
    .query_as()
    .bind(DOC)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        captures,
        vec![
            ("12".to_string(), Some("ALm37BW-rev12".to_string())),
            ("13".to_string(), Some("ALm37BW-rev13".to_string())),
        ]
    );
    let old = parts_of(&db, &format!("{DOC}#12")).await;
    let new = parts_of(&db, &format!("{DOC}#13")).await;
    assert_ne!(old[2].1, new[2].1, "the two versions' native JSON differ");
    assert_eq!(
        old[1].1, new[1].1,
        "the unchanged image is one blob in the CAS, named by both"
    );
    assert_eq!(
        blob(&db, old[0].1.as_deref().unwrap()).await,
        tape::DOC_ODT_BEFORE,
        "the old export is still there"
    );
    assert_eq!(
        scalar(&db, test_sql!("SELECT COUNT(*) FROM comments")).await,
        3
    );
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM revisions WHERE file_id = '1PicardLogSupplemental'")
        )
        .await,
        3
    );
    let rev41: String = test_sql!(
        "SELECT blake3 FROM revision_exports \
         WHERE id = '1PicardLogSupplemental#41#export:1PicardLogSupplemental:41.odt'"
    )
    .query_scalar()
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(blob(&db, &rev41).await, tape::DOC_ODT_REV41);
    db.close().await;
}

/// Drive moves a shared file's `version` with nothing in it edited, and
/// each such bump fetched every image of a deck again: 152 images, most
/// of a minute, in one sync of a real account. A capture whose native
/// JSON names a revision already captured takes its images from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_bump_with_the_same_revision_fetches_no_image_again() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(&tape::tape(d.path(), Edition::Before), &store).await;
    let s = run(&tape::bumped_deck(d.path()), &store).await;
    assert_eq!((s.owed, s.captured, s.failed), (1, 1, 0), "{s:?}");
    assert_eq!((s.images, s.images_held), (0, 1), "{s:?}");

    let db = open(&store).await;
    let old = parts_of(&db, &format!("{DECK}#30")).await;
    let new = parts_of(&db, &format!("{DECK}#31")).await;
    let image = |parts: &[(String, Option<String>)]| {
        parts
            .iter()
            .find(|(p, _)| p.starts_with("image:"))
            .cloned()
            .expect("an image part")
    };
    assert_eq!(image(&new), image(&old));
    assert_eq!(
        blob(&db, image(&new).1.as_deref().unwrap()).await,
        tape::RIGEL_PNG
    );
    db.close().await;
}

/// An image's type is the one its response names, so a format the bytes
/// alone do not identify (SVG) keeps its type.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_is_stored_with_the_type_its_response_names() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
    let mut resp = tape::bytes(200, svg);
    resp.headers
        .insert("content-type".into(), "image/svg+xml".into());
    tape::put(
        &t,
        api::req_signed("https://docs.google.com/slides-images-rt/rigel-vii"),
        resp,
    );
    let store = d.path().join("store");
    run(&t, &store).await;

    let db = open(&store).await;
    let blake3: String =
        test_sql!("SELECT blake3 FROM capture_parts WHERE owner_id = ? AND name LIKE 'image:%'")
            .query_scalar()
            .bind(format!("{DECK}#30"))
            .fetch_one(db.pool())
            .await
            .unwrap();
    let stored = db.cas().get(&blake3).await.unwrap().expect("blob");
    assert_eq!(stored.content_type.as_deref(), Some("image/svg+xml"));
    db.close().await;
}

/// A capture held every image of its file in memory until its flush, and
/// four Docs with hundreds of MB of images took a download to 1.3 GB.
/// Each image goes into the CAS as it arrives, so a capture that fails
/// after its image was fetched has already written it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_is_in_the_cas_before_its_capture_is_written() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let (odt, _) = api::export_type(FileKind::Document, ExportFormat::Odf);
    tape::put(
        &t,
        api::req_bytes(&api::export_url(DOC, odt)),
        tape::bytes(
            400,
            br#"{"error": {"code": 400, "message": "Bad Request"}}"#,
        ),
    );
    let store = d.path().join("store");
    let s = run(&t, &store).await;
    assert_eq!((s.captured, s.failed), (2, 1), "{s:?}");

    let db = open(&store).await;
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM captures WHERE file_id = '1PicardLogSupplemental'")
        )
        .await,
        0,
        "the Doc's capture failed and stays owed"
    );
    let image = datalib_etl::blob_cas::blake3_hex(tape::ENTERPRISE_PNG);
    assert_eq!(blob(&db, &image).await, tape::ENTERPRISE_PNG);
    db.close().await;
}

/// latchkey signs each kind's native API with its own service, so a
/// refusal on one (no sign-in, a scope not granted) ends that kind and
/// leaves the others to finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kind_whose_service_is_refused_stops_alone() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    tape::put(
        &t,
        api::req_bytes(&api::native_url(FileKind::Spreadsheet, SHEET, true)),
        tape::bytes(
            403,
            br#"{"error": {"code": 403, "message": "Request had insufficient authentication scopes.",
                "status": "PERMISSION_DENIED",
                "details": [{"reason": "ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#,
        ),
    );
    let store = d.path().join("store");
    let s = run(&t, &store).await;
    assert_eq!((s.captured, s.left), (2, 1), "{s:?}");

    let db = open(&store).await;
    let held: Vec<String> =
        test_sql!("SELECT id FROM files_bookkeeping WHERE held_version IS NOT NULL ORDER BY id")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(held, vec![DOC.to_string(), DECK.to_string()]);
    let said: String =
        test_sql!("SELECT sample FROM problems WHERE scope_key LIKE 'phase%google-sheets'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(
        said.contains("latchkey auth browser google-sheets"),
        "{said}"
    );
    db.close().await;
}

/// Each kind is exported only in the formats its own list names; an
/// empty list asks Drive for no export at all, so a capture holds the
/// native JSON and its images alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exports_follow_each_kinds_list() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    let api = GoogleDriveApi {
        exports: Exports::PerKind(PerKindExports {
            document: vec![ExportFormat::Odf],
            spreadsheet: vec![],
            presentation: vec![],
        }),
        ..Default::default()
    };
    let s = run_with(&t, &store, api).await;
    assert_eq!(
        (s.captured, s.exports, s.exports_declined),
        (3, 1, 0),
        "{s:?}"
    );

    let db = open(&store).await;
    let exports: Vec<String> =
        test_sql!("SELECT id FROM capture_parts WHERE name LIKE 'export:%' ORDER BY id")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(exports, vec![format!("{DOC}#12#export:{DOC}.odt")]);
    let names: Vec<String> = parts_of(&db, &format!("{SHEET}#7"))
        .await
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(names, vec![format!("native:{SHEET}")]);
    db.close().await;
}

/// The default keeps Google's JSON, the images, comments and revisions,
/// and asks Drive for no converted copy of anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_keeps_the_json_and_fetches_no_odf() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    let s = run_with(&t, &store, GoogleDriveApi::default()).await;
    assert_eq!(
        (s.captured, s.failed, s.exports, s.revision_exports),
        (3, 0, 0, 0),
        "{s:?}"
    );
    let db = open(&store).await;
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM capture_parts WHERE name LIKE 'export:%'")
        )
        .await,
        0
    );
    assert_eq!(
        scalar(&db, test_sql!("SELECT COUNT(*) FROM revision_exports")).await,
        0
    );
    assert_eq!(
        scalar(
            &db,
            test_sql!("SELECT COUNT(*) FROM capture_parts WHERE name LIKE 'native:%'")
        )
        .await,
        3
    );
    db.close().await;
}

/// Fills the blob store's keys from every edge, as `--prepare` does, and
/// says, for each held edge row of `table` that `rows` picks, whether
/// its key answers the row's own bytes: `(id, answered)`.
async fn keys_answer_their_rows(store: &Path, table: &str, rows: Sql) -> Vec<(String, bool)> {
    use datalib_etl::blob_cas::{cas_path_for, edges_of, sync_refs, BlobCas, Since};
    let raw_path = db_path_for(store);
    let cas_path = cas_path_for(&raw_path);
    let raw = datalib_etl::doltlite_raw::open_bare(&raw_path)
        .await
        .unwrap();
    let cas = BlobCas::open(&cas_path).await.unwrap();
    let edges = edges_of(&raw).await.unwrap();
    sync_refs(&raw, cas.pool(), &edges, Since::Everything)
        .await
        .unwrap();
    let held: Vec<(String, String, String)> = rows.query_as().fetch_all(&raw).await.unwrap();
    cas.close().await;
    raw.close().await;
    let mut out = Vec::new();
    for (id, part, blake3) in held {
        let own = datalib_blob_store::read(&cas_path, &blake3).await.unwrap();
        let answered = datalib_blob_store::read_ref(&cas_path, table, &part, None)
            .await
            .unwrap();
        out.push((id, own.is_some() && answered == own));
    }
    out
}

/// A part was named `native.json.gz` or `export.<ext>` with no file in
/// the name, so every file's native JSON was one key in the blob store,
/// and so was every Doc's ODT: asked for by name, each answered the last
/// file written. Each part's key now answers its own file's bytes, and
/// each old revision's export its own revision's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_parts_key_answers_its_own_files_bytes() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    tape::view_only_doc(&t, true);
    let store = d.path().join("store");
    run(&t, &store).await;
    let captured = keys_answer_their_rows(
        &store,
        "capture_parts",
        test_sql!(
            "SELECT id, name, blake3 FROM capture_parts WHERE blake3 IS NOT NULL ORDER BY id"
        ),
    )
    .await;
    assert_eq!(captured.len(), 9, "{captured:?}");
    let wrong: Vec<&String> = captured
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(id, _)| id)
        .collect();
    assert!(
        wrong.is_empty(),
        "these parts' keys answer another file: {wrong:?}"
    );

    // Revision 41 comes with the second tape, beside revision 1. A Doc's
    // two captures share a key per part, which the newer answers, so only
    // the revisions are asked about here.
    run(&tape::tape(d.path(), Edition::After), &store).await;
    let revisions = keys_answer_their_rows(
        &store,
        "revision_exports",
        test_sql!(
            "SELECT id, name, blake3 FROM revision_exports WHERE blake3 IS NOT NULL ORDER BY id"
        ),
    )
    .await;
    assert_eq!(revisions.len(), 2, "{revisions:?}");
    let wrong: Vec<&String> = revisions
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(id, _)| id)
        .collect();
    assert!(
        wrong.is_empty(),
        "these revisions' keys answer another: {wrong:?}"
    );
}

/// One problem row about a record, as these tests read it.
#[derive(Debug)]
struct LeftOut {
    reason: String,
    outcome: String,
    severity: String,
    rule: Option<String>,
    path: Option<String>,
    sample: String,
}

impl LeftOut {
    fn what(&self) -> String {
        format!(
            "{} {} {} {} {}",
            self.reason,
            self.outcome,
            self.severity,
            self.rule.as_deref().unwrap_or("-"),
            self.path.as_deref().unwrap_or("-")
        )
    }
}

/// Every problem row keyed `key`.
async fn left_out(db: &RawDb, key: &str) -> Vec<LeftOut> {
    test_sql!(
        "SELECT reason, outcome, severity, rule, path, sample FROM problems \
         WHERE scope_key = ? ORDER BY reason"
    )
    .query_as::<(
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    )>()
    .bind(key)
    .fetch_all(db.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|(reason, outcome, severity, rule, path, sample)| LeftOut {
        reason,
        outcome,
        severity,
        rule,
        path,
        sample,
    })
    .collect()
}
