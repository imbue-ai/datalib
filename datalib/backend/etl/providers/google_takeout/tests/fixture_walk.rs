//! End-to-end fixture walk: point the extractor at the checked-in
//! TNG-themed Takeout tree and assert each feed lands the rows
//! the provider's INGEST.md promises.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use datalib_etl::progress::Progress;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_google_takeout::ingest::{self, schema_raw, FetchOptions, RawDb, SyncFlags};
use datalib_sql::{test_sql, test_sql_id, Sql};

fn fixture_root() -> PathBuf {
    let rel =
        std::env::var("TAKEOUT_FIXTURE_DIR").expect("TAKEOUT_FIXTURE_DIR must be set by the build");
    // Under `bazel test` the runfiles root is CWD; under `cargo test`
    // the env var is repo-relative from the workspace root.
    let p = PathBuf::from(&rel);
    if p.is_dir() {
        return p;
    }
    let up = PathBuf::from("../../../../..").join(&rel);
    assert!(up.is_dir(), "fixture dir not found: {rel}");
    up
}

/// A temp cache per run: tests must never touch this host's real one.
async fn opts(work: &Path, db: &RawDb, sync: SyncFlags) -> FetchOptions {
    // The fixture as a person would have it, unpacked: the tree bazel stages
    // is links, and an export's reader does not follow one.
    let unpacked = work.join("unpacked");
    if !unpacked.exists() {
        std::fs::create_dir_all(&unpacked).unwrap();
        copy_tree(&fixture_root(), &unpacked);
    }
    FetchOptions {
        db: db.clone(),
        input_path: unpacked,
        cache: FingerprintCache::open(&work.join("fingerprints.sqlite"))
            .await
            .unwrap(),
        sync,
        progress: Progress::noop(),
        control: Default::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    }
}

async fn run_all() -> (tempfile::TempDir, ingest::FetchSummary, PathBuf) {
    let work = tempfile::tempdir().unwrap();
    let db_path = work.path().join("gt.doltlite_db");
    let db = RawDb::open(&db_path).await.unwrap();
    let summary = ingest::fetch(opts(work.path(), &db, SyncFlags::all()).await)
        .await
        .unwrap();
    // Closed, not dropped: every caller reopens this store, and a
    // dropped pool is still a live connection for a moment.
    db.commit_all("test").await.unwrap();
    db.close().await;
    (work, summary, db_path)
}

#[tokio::test(flavor = "multi_thread")]
async fn maps_reviews_lands_three_rows() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.maps_reviews, 3);
    let db = RawDb::open(&db_path).await.unwrap();
    let rows = db.load_payloads("maps_reviews").await.unwrap();
    assert_eq!(rows.len(), 3);
    let names: Vec<String> = rows
        .iter()
        .filter_map(|v| {
            v.get("properties")
                .and_then(|p| p.get("location"))
                .and_then(|l| l.get("name"))
                .and_then(|n| n.as_str())
                .map(str::to_string)
        })
        .collect();
    assert!(names.iter().any(|n| n == "Ten Forward"));
    assert!(names.iter().any(|n| n == "Resort Lounge"));
}

#[tokio::test(flavor = "multi_thread")]
async fn maps_saved_places_handles_ftid_cid_and_an_address_query() {
    let (_work, summary, _db_path) = run_all().await;
    assert_eq!(summary.maps_saved_places, 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn maps_photo_lands_row_and_blob() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.maps_photos, 1);
    let db = RawDb::open(&db_path).await.unwrap();
    let rows = db.load_payloads("maps_photos").await.unwrap();
    assert_eq!(rows.len(), 1);
    // Its media's edge holds the hash of the JPEG bytes.
    let blake3: Option<String> =
        test_sql!("SELECT blake3 FROM maps_photo_files WHERE owner_id = ?")
            .query_scalar()
            .bind("2026-06-04-tenfwd.jpg")
            .fetch_one(db.pool())
            .await
            .unwrap();
    let blake3 = blake3.expect("blake3 populated");
    assert_eq!(blake3.len(), 64);
    // CAS has the bytes.
    let exists: bool = test_sql!("SELECT EXISTS(SELECT 1 FROM cas_objects WHERE blake3 = ?)")
        .query_scalar()
        .bind(&blake3)
        .fetch_one(db.cas().pool())
        .await
        .unwrap();
    assert!(exists, "photo bytes in CAS");
}

#[tokio::test(flavor = "multi_thread")]
async fn youtube_subscriptions_handles_quoted_titles() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.youtube_subscriptions, 3);
    let db = RawDb::open(&db_path).await.unwrap();
    let title: String =
        test_sql!("SELECT channel_title FROM youtube_subscriptions WHERE id = 'UCriker002'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(title, "Riker, William T.");
}

#[tokio::test(flavor = "multi_thread")]
async fn youtube_watch_history_parses_cells_and_timestamps() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.youtube_watch_history, 4);
    let db = RawDb::open(&db_path).await.unwrap();
    // The fourth is a post, which is no video.
    let count: i64 =
        test_sql!("SELECT count(*) FROM youtube_watch_history WHERE video_id IS NOT NULL")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(count, 3);
    let when: Option<String> =
        test_sql!("SELECT occurred_at FROM youtube_watch_history WHERE video_id = 'trekS01E01'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    // Parsed PDT-relative; the rfc3339 wallclock is the local 11:48
    // turned into a -07:00 offset.
    assert!(when.unwrap().starts_with("2026-06-04T11:48:37"));
}

/// The fixture's third entry has a multi-byte character just where the
/// timestamp look-back starts, which once panicked the whole ingest.
#[tokio::test(flavor = "multi_thread")]
async fn a_multibyte_char_before_the_timestamp_lands_with_it() {
    let html = std::fs::read_to_string(fixture_root().join(WATCH_HISTORY)).unwrap();
    let cell = ingest::mdl_html::iter_cells(&html)
        .find(|c| c.contains("trekS04E02"))
        .unwrap();
    let text = ingest::mdl_html::strip_tags(cell);
    assert!(
        !text.is_char_boundary(text.find(" AM ").unwrap() - 30),
        "the fixture must put the look-back inside the 'ü'"
    );

    let (_work, _summary, db_path) = run_all().await;
    let db = RawDb::open(&db_path).await.unwrap();
    let when: Option<String> =
        test_sql!("SELECT occurred_at FROM youtube_watch_history WHERE video_id = 'trekS04E02'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(when.unwrap().starts_with("2026-06-06T09:00:00"));
}

#[tokio::test(flavor = "multi_thread")]
async fn google_chat_lands_groups_users_messages_and_attachments() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.chat_groups, 3);
    assert_eq!(summary.chat_users, 1);
    assert_eq!(
        summary.chat_messages,
        (DM_MESSAGES + SPACE_MESSAGES) as usize
    );
    // One of the DM's is named by its message and absent from the export,
    // and three Google wrote under other names
    // (`a_chat_attachment_is_found_under_the_name_google_wrote`); the
    // Space's are a file with no extension and one an earlier version of
    // the message names too.
    assert_eq!(
        summary.chat_attachments,
        (DM_ATTACHMENTS + SPACE_ATTACHMENTS) as usize
    );
    let db = RawDb::open(&db_path).await.unwrap();
    // The DM group key is the takeout directory name verbatim.
    let group_ids: Vec<String> = test_sql!("SELECT id FROM chat_groups ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(
        group_ids,
        vec!["DM EMPTYdm01", "DM TNG-BRIDGE", "Space AAAATenFwd"]
    );
    let stored: Vec<String> = test_sql!(
        "SELECT substr(name, length(owner_id) + 2) AS name FROM chat_attachments \
         WHERE owner_id = 'AAAATenFwd/N1/N2' AND blake3 IS NOT NULL ORDER BY name"
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(stored, ["nexus notes", "nexus-draft.txt"]);
    // The fetched attachment's edge row has the CAS blake3 set.
    let blake3: Option<String> = test_sql!(
        "SELECT blake3 FROM chat_attachments WHERE name = owner_id || '/course-laid-in.txt'"
    )
    .query_scalar()
    .fetch_one(db.pool())
    .await
    .unwrap();
    let blake3 = blake3.expect("blake3 set");
    let bytes: Vec<u8> = test_sql!("SELECT bytes FROM cas_objects WHERE blake3 = ?")
        .query_scalar()
        .bind(&blake3)
        .fetch_one(db.cas().pool())
        .await
        .unwrap();
    let s = String::from_utf8(bytes).unwrap();
    assert!(s.contains("Course 314"));
}

/// Google writes a Chat attachment's `?` and `%` as `_`, cuts a long
/// name short, and numbers the files two names became; each came out as
/// "not in the export", and a numbered pair could hand one message the
/// other's file.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_attachment_is_found_under_the_name_google_wrote() {
    let (_work, _summary, db_path) = run_all().await;
    let db = RawDb::open(&db_path).await.unwrap();
    let rows: Vec<(String, Option<String>)> = test_sql!(
        "SELECT substr(name, length(owner_id) + 2) AS name, blake3 FROM chat_attachments \
         WHERE owner_id = 'TNG-BRIDGE/T3/T3' ORDER BY name"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    let landed: Vec<(&str, bool)> = rows
        .iter()
        .map(|(name, blake3)| (name.as_str(), blake3.is_some()))
        .collect();
    assert_eq!(
        landed,
        [
            ("File-2364030112?preview_px=1.jpg", true),
            (
                "File-holodeck?program=%2Fsherlock%2Fmoriarty&arch=enabled.png",
                true
            ),
            ("File-tricorder-scan", false),
        ]
    );
    let bytes: Vec<u8> = test_sql!("SELECT bytes FROM cas_objects WHERE blake3 = ?")
        .query_scalar()
        .bind(rows[1].1.as_deref().unwrap())
        .fetch_one(db.cas().pool())
        .await
        .unwrap();
    assert_eq!(bytes, b"TNG fixture: holodeck program\n");
    let sample: String = test_sql!("SELECT sample FROM problems WHERE scope_key = ?")
        .query_scalar()
        .bind(CHAT_AMBIGUOUS)
        .fetch_one(db.pool())
        .await
        .unwrap();
    db.close().await;
    assert!(
        sample.ends_with("could be any of 2 files in the export"),
        "{sample}"
    );
}

/// A Voice picture is linked by a name with no extension, and Google
/// cuts that name to 50 bytes before it adds one.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_picture_is_found_under_the_name_google_cut() {
    let (_work, _summary, db_path) = run_all().await;
    let db = RawDb::open(&db_path).await.unwrap();
    let stored: Vec<String> = test_sql!(
        "SELECT name FROM voice_attachments \
         WHERE name LIKE 'Reginald E Barclay%' AND blake3 IS NOT NULL"
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .unwrap();
    db.close().await;
    assert_eq!(
        stored,
        ["Reginald E Barclay - Text - 2364-03-07T12_00_00Z-1.jpg"]
    );
}

/// Two Voice pictures whose names Google cut to one are `<name>.jpg` and
/// `<name>(1).jpg`, and nothing says which is which: neither is guessed.
#[tokio::test(flavor = "multi_thread")]
async fn voice_pictures_cut_to_one_name_are_not_guessed() {
    let e = Export::new();
    let stem = "Voice/Calls/Ensign Ro Laren, Ops - Text - 2364-03-08T13_00_00Z";
    let who = "Ensign Ro Laren, Ops - Text - 2364-03-08T13_00_00Z";
    let message = |minute: u8, src: &str| {
        format!(
            "<div class=\"message\"><abbr class=\"dt\" title=\"2364-03-08T13:{minute:02}:00.000-08:00\">Mar 8</abbr>:\n\
             <cite class=\"sender vcard\"><a class=\"tel\" href=\"tel:+12025550149\"><span class=\"fn\">Ro Laren</span></a></cite>:\n\
             <q>A picture.</q>\n<div><img src=\"{src}\" alt=\"Image MMS Attachment\" /></div></div>\n"
        )
    };
    let html = format!(
        "<html><head><title>Me to Ro Laren</title></head><body><div class=\"hChatLog hfeed\">\n{}{}</div></body></html>\n",
        message(0, &format!("{who}-1-1")),
        message(1, &format!("{who}-2-1")),
    );
    std::fs::write(e.root.join(format!("{stem}.html")), html).unwrap();
    std::fs::write(e.root.join(format!("{stem}.jpg")), b"one").unwrap();
    std::fs::write(e.root.join(format!("{stem}(1).jpg")), b"other").unwrap();

    e.sync().await;
    assert_eq!(e.skipped_parts().await, ["skipped:google_voice"]);
    let db = RawDb::open(&e.db_path).await.unwrap();
    let sample: String =
        test_sql!("SELECT sample FROM problems WHERE scope_key LIKE 'skipped:google_voice:%'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    let stored: i64 =
        test_sql!("SELECT count(*) FROM voice_attachments WHERE name LIKE 'Ensign Ro Laren%'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    db.close().await;
    assert!(
        sample.contains("2 attachments could not be matched"),
        "{sample}"
    );
    assert_eq!(stored, 0);
}

/// The fixture's cells are laid out as Google writes them: "Prompted …",
/// optional "N generated image." and "Attached N file." lines, the date,
/// then the response. Read with a guess at the layout, the prompt took in
/// the response and the footer, and the response lost its first paragraph.
#[tokio::test(flavor = "multi_thread")]
async fn gemini_apps_splits_each_cell_into_prompt_and_response() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.gemini_activity, 3);
    let db = RawDb::open(&db_path).await.unwrap();
    let rows = db.load_payloads("gemini_activity").await.unwrap();
    let by_prompt = |prompt: &str| {
        rows.iter()
            .find(|v| v["promptText"] == prompt)
            .unwrap_or_else(|| panic!("no cell prompted {prompt:?}: {rows:#?}"))
    };

    let prime = by_prompt("Tell me about the Prime Directive. Is it ever waived?");
    let response = prime["responseHtml"].as_str().unwrap();
    assert!(
        response.starts_with("<p>The Prime Directive (General Order 1)"),
        "{response}"
    );
    assert!(response.contains("court of inquiry"), "{response}");
    assert!(!response.contains("Products:"), "{response}");
    assert_eq!(prime["whenStr"], "Feb 14, 2026, 11:48:37 AM PDT");
    assert_eq!(
        prime["attachedFiles"],
        serde_json::json!([{
            "file": "Prime Directive summary-1701236400000001.txt",
            "name": "Prime Directive summary.txt",
        }])
    );

    let drawn = by_prompt("Make this saucer sketch look like the Enterprise-D at warp.");
    assert_eq!(
        drawn["generatedImages"],
        serde_json::json!(["2364030112000000001-ncc1701d0e5f6a7b.jpeg"])
    );
    by_prompt("How does a warp coil work?");

    let when_count: i64 =
        test_sql!("SELECT count(*) FROM gemini_activity WHERE occurred_at IS NOT NULL")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(when_count, 3);
}

/// Every file a cell names lands with its bytes: a link Google
/// percent-encoded, the image a response drew, and that image written to
/// disk under another extension than the one the page names it by.
#[tokio::test(flavor = "multi_thread")]
async fn gemini_apps_stores_every_file_a_cell_names() {
    let e = Export::new();
    let s = e.sync().await;
    assert_eq!(s.gemini_attachments, 3, "{s:?}");
    assert_eq!(e.keys().await, Vec::<String>::new());

    let db = RawDb::open(&e.db_path).await.unwrap();
    let rows: Vec<(String, Option<String>)> = test_sql!(
        "SELECT substr(name, length(owner_id) + 2) AS name, blake3 \
             FROM gemini_attachments ORDER BY name"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    db.close().await;
    let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        names,
        [
            "2364030112000000001-ncc1701d0e5f6a7b.jpeg",
            "Prime Directive summary-1701236400000001.txt",
            "saucer-sketch-0c1d2e3f40516273.jpg",
        ]
    );
    assert!(rows.iter().all(|r| r.1.is_some()), "{rows:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn second_run_skips_via_file_checkpoint() {
    let (work, summary1, db_path) = run_all().await;
    assert!(summary1.maps_reviews > 0);
    assert!(summary1.youtube_watch_history > 0);

    // Same fixture root, freshly opened db pool — cursor rows from
    // the first run mean every file's fingerprint matches and the
    // walkers short-circuit.
    let db = RawDb::open(&db_path).await.unwrap();
    let summary2 = ingest::fetch(opts(work.path(), &db, SyncFlags::all()).await)
        .await
        .unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    let _ = work; // keep temp dir alive

    assert_eq!(summary2.maps_reviews, 0);
    assert_eq!(summary2.maps_saved_places, 0);
    assert_eq!(summary2.youtube_watch_history, 0);
    assert_eq!(summary2.youtube_subscriptions, 0);
    assert_eq!(summary2.chat_messages, 0);
    assert_eq!(summary2.gemini_activity, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_flags_default_disables_everything() {
    let work = tempfile::tempdir().unwrap();
    let db_path = work.path().join("gt.doltlite_db");
    let db = RawDb::open(&db_path).await.unwrap();
    // Default SyncFlags has every feed off.
    let summary = ingest::fetch(opts(work.path(), &db, SyncFlags::default()).await)
        .await
        .unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    assert_eq!(summary.maps_reviews, 0);
    assert_eq!(summary.youtube_subscriptions, 0);
    assert_eq!(summary.chat_messages, 0);
    assert_eq!(summary.gemini_activity, 0);
}

/// Voice's `Bills.html` sits at `Voice/Bills.html` under the export root;
/// matching it as a bare `Bills.html` never found it.
#[tokio::test(flavor = "multi_thread")]
async fn google_voice_lands_the_bills() {
    let (_work, summary, _db_path) = run_all().await;
    assert!(summary.voice_bills > 0, "{summary:?}");
}

/// A feed reads every file the walk lists, so a link in an unpacked export
/// could store any file on the machine. It is not read, and the run says
/// so rather than reading as though what it hid had gone.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_link_in_an_unpacked_export_is_not_read() {
    const VOICE_LINK: &str = "Voice/Calls/Worf - Text - leaked.html";
    let e = Export::new();
    let outside = e.work.path().join("outside.html");
    std::fs::write(&outside, "<html>not from the export</html>").unwrap();
    std::os::unix::fs::symlink(&outside, e.root.join(VOICE_LINK)).unwrap();

    e.sync().await;

    let db = RawDb::open(&e.db_path).await.unwrap();
    let samples: Vec<String> =
        test_sql!("SELECT sample FROM problems WHERE scope_key = 'listing:files'")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
    db.close().await;
    assert!(
        samples.iter().any(|s| s.contains("symbolic link")),
        "{samples:?}"
    );
}

// ── #898: a file that is gone takes its records with it ─────────────

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

/// A private copy of the fixture export, a store, and a cache, so a test
/// can delete files between syncs.
struct Export {
    work: tempfile::TempDir,
    root: PathBuf,
    db_path: PathBuf,
}

impl Export {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("Takeout");
        std::fs::create_dir_all(&root).unwrap();
        copy_tree(&fixture_root(), &root);
        let db_path = work.path().join("gt.doltlite_db");
        Self {
            work,
            root,
            db_path,
        }
    }

    async fn sync(&self) -> ingest::FetchSummary {
        self.sync_with(SyncFlags::all()).await
    }

    async fn sync_with(&self, sync: SyncFlags) -> ingest::FetchSummary {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let summary = ingest::fetch(FetchOptions {
            input_path: self.root.clone(),
            ..opts(self.work.path(), &db, sync).await
        })
        .await
        .unwrap();
        db.commit_all("test").await.unwrap();
        db.close().await;
        summary
    }

    fn remove(&self, rel: &str) {
        std::fs::remove_file(self.root.join(rel)).unwrap();
    }

    async fn count(&self, table: &str) -> i64 {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let n = Sql::dynamic(test_sql_id!(), format!("SELECT count(*) FROM {table}"))
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        db.close().await;
        n
    }
}

const MESSAGES: &str = "Google Chat/Groups/DM TNG-BRIDGE/messages.json";
/// The fixture's DM: its last message names the three files Google
/// wrote under other names.
const DM_MESSAGES: i64 = 3;
const DM_ATTACHMENTS: i64 = 5;
/// The fixture's Space, which the tests of the DM leave alone.
const SPACE_MESSAGES: i64 = 5;
const SPACE_ATTACHMENTS: i64 = 2;

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_chat_file_takes_its_records() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("chat_messages").await, DM_MESSAGES + SPACE_MESSAGES);
    assert_eq!(
        e.count("chat_attachments").await,
        DM_ATTACHMENTS + SPACE_ATTACHMENTS
    );

    e.remove(MESSAGES);
    let s = e.sync().await;
    assert_eq!(s.removed, DM_MESSAGES as usize);
    assert_eq!(e.count("chat_messages").await, SPACE_MESSAGES);
    assert_eq!(e.count("chat_attachments").await, SPACE_ATTACHMENTS);
    assert_eq!(
        e.count("chat_groups").await,
        3,
        "group_info.json is still there"
    );

    e.remove("Google Chat/Groups/DM TNG-BRIDGE/group_info.json");
    e.remove("Google Chat/Users/User 1234567890/user_info.json");
    e.sync().await;
    assert_eq!(e.count("chat_groups").await, 2);
    assert_eq!(e.count("chat_users").await, 0);
}

/// A group's `messages.json` is all of its messages, so one a re-read
/// file no longer carries is gone, attachment edge and all.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_dropped_from_a_reread_file_is_gone() {
    let e = Export::new();
    e.sync().await;

    let path = e.root.join(MESSAGES);
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    doc["messages"].as_array_mut().unwrap().pop();
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let s = e.sync().await;
    assert_eq!(s.removed, 1);
    assert_eq!(
        e.count("chat_messages").await,
        DM_MESSAGES - 1 + SPACE_MESSAGES
    );
    assert_eq!(
        e.count("chat_attachments").await,
        2 + SPACE_ATTACHMENTS,
        "T3's three went, T2's two stay"
    );
}

/// A `messages.json` with no `messages` array lists nothing, which is not
/// the same as listing no messages.
#[tokio::test(flavor = "multi_thread")]
async fn a_messages_file_without_a_list_deletes_nothing() {
    let e = Export::new();
    e.sync().await;

    std::fs::write(e.root.join(MESSAGES), b"{}").unwrap();
    let s = e.sync().await;
    assert_eq!(s.removed, 0);
    assert_eq!(e.count("chat_messages").await, DM_MESSAGES + SPACE_MESSAGES);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_maps_photo_sidecar_takes_its_row() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("maps_photos").await, 1);

    e.remove("Maps/Photos and videos/2026-06-04-tenfwd.jpg.json");
    let s = e.sync().await;
    assert_eq!(s.removed, 1);
    assert_eq!(e.count("maps_photos").await, 0);
}

/// Voice records are keyed by content, so a gone file costs a read of the
/// rest, and only what no remaining file holds goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_voice_file_takes_only_its_records() {
    let e = Export::new();
    e.sync().await;
    let before = e.count("voice_messages").await;
    let bills = e.count("voice_bills").await;
    assert!(bills > 0);

    e.remove("Voice/Calls/Wesley Crusher - Missed - 2364-03-03T11_00_00Z.html");
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "{s:?}");
    assert_eq!(e.count("voice_messages").await, before - 1);
    assert_eq!(e.count("voice_bills").await, bills);

    e.remove("Voice/Bills.html");
    e.sync().await;
    assert_eq!(e.count("voice_bills").await, 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_walk_error_deletes_nothing() {
    let e = Export::new();
    e.sync().await;

    e.remove(MESSAGES);
    e.remove("Voice/Calls/Wesley Crusher - Missed - 2364-03-03T11_00_00Z.html");
    std::os::unix::fs::symlink(e.root.join("nowhere"), e.root.join("dangling.json")).unwrap();
    let s = e.sync().await;
    assert_eq!(s.removed, 0);
    assert_eq!(e.count("chat_messages").await, DM_MESSAGES + SPACE_MESSAGES);
}

/// Every kind of file nothing reads is one warning, named by its shape.
/// One left out on purpose, as the book's PDF is, makes none.
#[tokio::test(flavor = "multi_thread")]
async fn unread_files_are_rows_by_shape() {
    let e = Export::new();
    let sync = SyncFlags {
        other_files: false,
        ..SyncFlags::all()
    };
    e.sync_with(sync).await;
    let db = RawDb::open(&e.db_path).await.unwrap();
    let rows: Vec<(String, String)> = test_sql!(
        "SELECT severity, sample FROM problems \
         WHERE scope_key LIKE 'skipped:unread_files:%' ORDER BY sample"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    db.close().await;
    let rows: Vec<(&str, &str)> = rows.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(
        rows,
        [
            (
                "warning",
                "Gemini/gemini_gems_data.html: 1 file (14 bytes) that no feed reads"
            ),
            (
                "warning",
                "Gemini/gemini_scheduled_actions_data.html: 1 file (14 bytes) that no feed reads"
            ),
        ]
    );
}

// ── Lists, maps and books: a file is the whole of its records ───────

const SHORE_LEAVE: &str = "Saved/Shore leave.csv";
const AWAY_MISSIONS: &str = "My Maps/Away missions.kmz";
const DIPLOMACY: &str = "Google Play Books/The Art of Diplomacy/The Art of Diplomacy.html";

async fn payloads_of(e: &Export, table: &str, file: &str) -> Vec<serde_json::Value> {
    let db = RawDb::open(&e.db_path).await.unwrap();
    // Audited: `table` is a literal at every call; `file` is bound.
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT json(payload) FROM {table} WHERE file = ? ORDER BY id"),
    );
    let rows: Vec<String> = sql
        .query_scalar()
        .bind(file)
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    rows.iter()
        .map(|r| serde_json::from_str(r).unwrap())
        .collect()
}

/// A list's places land whole under Google's header, the blank row is not
/// a place, and a list whose description comes before its header keeps
/// it.
#[tokio::test(flavor = "multi_thread")]
async fn saved_lists_land_a_row_per_place() {
    let e = Export::new();
    let s = e.sync().await;
    assert_eq!(s.maps_saved_lists, 5, "{s:?}");
    let shore = payloads_of(&e, "maps_saved_lists", SHORE_LEAVE).await;
    assert_eq!(shore.len(), 3);
    let ten_forward = shore
        .iter()
        .find(|p| p["row"]["Title"] == "Ten Forward")
        .unwrap();
    assert_eq!(
        ten_forward["row"]["Note"],
        "Guinan's bar, Deck 10.\nAsk for the green drink."
    );
    let away = payloads_of(&e, "maps_saved_lists", "Saved/Away team favourites.csv").await;
    assert_eq!(away.len(), 2, "the same place twice is two rows");
    assert_eq!(
        away[0]["description"],
        "Places the away team keeps going back to"
    );
    assert_eq!(e.skipped_parts().await, Vec::<String>::new());
}

/// A list re-read loses what it dropped; a list gone takes its places.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_changed_or_went_loses_its_places() {
    let e = Export::new();
    e.sync().await;
    e.rewrite(SHORE_LEAVE, |csv| {
        csv.lines()
            .filter(|l| !l.starts_with("Risa"))
            .collect::<Vec<_>>()
            .join("\r\n")
    });
    let s = e.sync().await;
    assert_eq!((s.maps_saved_lists, s.removed), (2, 1), "{s:?}");
    e.remove(SHORE_LEAVE);
    let s = e.sync().await;
    assert_eq!(s.removed, 2, "{s:?}");
    assert_eq!(e.count("maps_saved_lists").await, 2);
}

/// Every placemark lands with its layer and its map; styles are left out.
#[tokio::test(flavor = "multi_thread")]
async fn my_maps_land_a_row_per_placemark() {
    let e = Export::new();
    // A second map, so that removing the first leaves `My Maps/` in the
    // export: a product missing whole deletes nothing.
    std::fs::copy(
        e.root.join(AWAY_MISSIONS),
        e.root.join("My Maps/Patrol.kmz"),
    )
    .unwrap();
    let s = e.sync().await;
    assert_eq!(s.my_maps_placemarks, 8, "{s:?}");
    let rows = payloads_of(&e, "my_maps_placemarks", AWAY_MISSIONS).await;
    let risa = rows
        .iter()
        .find(|p| p["placemark"]["name"] == "Risa")
        .unwrap();
    assert_eq!(risa["map"]["name"], "Away missions");
    assert_eq!(risa["folder"]["name"], "Shore leave");
    assert!(risa["map"].get("Style").is_none());
    assert_eq!(
        risa["placemark"]["ExtendedData"]["Data"]["@name"],
        "gx_media_links"
    );
    e.remove(AWAY_MISSIONS);
    let s = e.sync().await;
    assert_eq!(s.removed, 4, "{s:?}");
    assert_eq!(e.count("my_maps_placemarks").await, 4);
}

/// Every highlight, note, bookmark and listening position lands with its
/// book, its date read in the zone Google names in words.
#[tokio::test(flavor = "multi_thread")]
async fn play_books_land_a_row_per_entry() {
    let e = Export::new();
    let s = e.sync().await;
    assert_eq!(s.play_books_annotations, 4, "{s:?}");
    let rows = payloads_of(&e, "play_books_annotations", DIPLOMACY).await;
    assert_eq!(rows.len(), 3);
    let note = rows
        .iter()
        .find(|p| p["fields"]["annotation-text"] == "The captain's motto.")
        .unwrap();
    assert_eq!(note["book"]["title"], "The Art of Diplomacy");
    assert_eq!(note["section"], "My notes");
    let db = RawDb::open(&e.db_path).await.unwrap();
    let when: Vec<Option<String>> =
        test_sql!("SELECT occurred_at FROM play_books_annotations ORDER BY occurred_at")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
    db.close().await;
    assert_eq!(when[0].as_deref(), Some("2364-01-12T09:41:00-08:00"));
    assert!(when.iter().all(Option::is_some), "{when:?}");
}

// ── A single-file feed's file is the whole of its table ─────────────

const REVIEWS: &str = "Maps (your places)/Reviews.json";
const SAVED: &str = "Maps (your places)/Saved Places.json";
const SUBSCRIPTIONS: &str = "YouTube and YouTube Music/subscriptions/subscriptions.csv";
const WATCH_HISTORY: &str = "YouTube and YouTube Music/history/watch-history.html";
const GEMINI: &str = "My Activity/Gemini Apps/MyActivity.html";

impl Export {
    fn rewrite(&self, rel: &str, edit: impl FnOnce(String) -> String) {
        let path = self.root.join(rel);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, edit(text)).unwrap();
    }
}

fn drop_first_feature(json: String) -> String {
    let mut doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    doc["features"].as_array_mut().unwrap().remove(0);
    doc.to_string()
}

fn drop_last_line(csv: String) -> String {
    let mut lines: Vec<&str> = csv.lines().collect();
    lines.pop();
    lines.join("\n") + "\n"
}

/// Cut the first of the MDL activity cells Takeout's HTML feeds are made of.
fn drop_first_cell(html: String) -> String {
    let marker = "<div class=\"outer-cell";
    let first = html.find(marker).unwrap();
    let second = first + marker.len() + html[first + marker.len()..].find(marker).unwrap();
    format!("{}{}", &html[..first], &html[second..])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_dropped_from_a_newer_export_is_gone() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("maps_reviews").await, 3);

    e.rewrite(REVIEWS, drop_first_feature);
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "{s:?}");
    assert_eq!(e.count("maps_reviews").await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_place_dropped_from_a_newer_export_is_gone() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("maps_saved_places").await, 3);

    e.rewrite(SAVED, drop_first_feature);
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "{s:?}");
    assert_eq!(e.count("maps_saved_places").await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_dropped_from_a_newer_export_is_gone() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("youtube_subscriptions").await, 3);

    e.rewrite(SUBSCRIPTIONS, drop_last_line);
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "{s:?}");
    assert_eq!(e.count("youtube_subscriptions").await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_dropped_from_a_newer_export_is_gone() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("youtube_watch_history").await, 4);

    e.rewrite(WATCH_HISTORY, drop_first_cell);
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "{s:?}");
    assert_eq!(e.count("youtube_watch_history").await, 3);
}

/// A history entry with no link, as Takeout writes for a video since
/// removed, was passed over: it is a row, and two that say the same are
/// two.
#[tokio::test(flavor = "multi_thread")]
async fn watch_history_entries_with_no_link_are_rows() {
    let e = Export::new();
    let removed = "<div class=\"outer-cell\"><div class=\"content-cell mdl-typography--body-1\">\
                   Watched a video that has been removed<br>\
                   Apr 13, 2364, 9:00:00 AM PDT<br></div></div>";
    e.rewrite(WATCH_HISTORY, |html| {
        html.replace("</body>", &format!("{removed}{removed}</body>"))
    });
    e.sync().await;
    assert_eq!(e.count("youtube_watch_history").await, 6);
    let said: Vec<(String, String)> = {
        let db = RawDb::open(&e.db_path).await.unwrap();
        let rows = test_sql!(
            "SELECT payload ->> '$.lines[0][0].text', occurred_at FROM youtube_watch_history \
             WHERE payload ->> '$.html' LIKE '%has been removed%'"
        )
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap();
        db.close().await;
        rows
    };
    let one = (
        "Watched a video that has been removed".to_string(),
        "2364-04-13T09:00:00-07:00".to_string(),
    );
    assert_eq!(said, [one.clone(), one]);
}

/// The dropped cell is the one with the attachment, so its CAS edge must
/// go with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_gemini_activity_dropped_from_a_newer_export_is_gone_with_its_attachment() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("gemini_activity").await, 3);
    assert_eq!(e.count("gemini_attachments").await, 3);

    e.rewrite(GEMINI, drop_first_cell);
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "{s:?}");
    assert_eq!(e.count("gemini_activity").await, 2);
    assert_eq!(e.count("gemini_attachments").await, 2);
}

/// A reviews file with no `features` list says nothing about which reviews
/// exist, which is not the same as listing none.
#[tokio::test(flavor = "multi_thread")]
async fn a_reviews_file_without_a_list_deletes_nothing() {
    let e = Export::new();
    e.sync().await;

    e.rewrite(REVIEWS, |_| "{}".to_string());
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(e.count("maps_reviews").await, 3);
}

/// A single-file feed whose file is missing deletes nothing: an export
/// requested without that product looks exactly like this.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_single_file_feed_deletes_nothing() {
    let e = Export::new();
    e.sync().await;

    for rel in [REVIEWS, SAVED, SUBSCRIPTIONS, WATCH_HISTORY, GEMINI] {
        e.remove(rel);
    }
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(e.count("maps_reviews").await, 3);
    assert_eq!(e.count("maps_saved_places").await, 3);
    assert_eq!(e.count("youtube_subscriptions").await, 3);
    assert_eq!(e.count("youtube_watch_history").await, 4);
    assert_eq!(e.count("gemini_activity").await, 3);
}

// ── A product missing from the export deletes nothing ───────────────

const PRODUCTS: [&str; 3] = ["Google Chat", "Voice", "Maps/Photos and videos"];

impl Export {
    /// Move a product's folder out of the export, as a Takeout requested
    /// without it would be; returns where it went.
    fn set_aside(&self, rel: &str) -> PathBuf {
        let aside = self.work.path().join("aside").join(rel);
        std::fs::create_dir_all(aside.parent().unwrap()).unwrap();
        std::fs::rename(self.root.join(rel), &aside).unwrap();
        aside
    }

    fn put_back(&self, rel: &str, aside: &Path) {
        std::fs::rename(aside, self.root.join(rel)).unwrap();
    }
}

/// An export requested without Chat, Voice or Maps photos looks exactly
/// like one whose product was emptied, so a missing product folder is
/// read as "not exported", never as "deleted".
#[tokio::test(flavor = "multi_thread")]
async fn a_product_missing_from_the_export_deletes_nothing() {
    let e = Export::new();
    e.sync().await;
    let tables = [
        "chat_users",
        "chat_groups",
        "chat_messages",
        "chat_attachments",
        "voice_messages",
        "voice_bills",
        "maps_photos",
    ];
    let mut before = Vec::new();
    for t in tables {
        before.push(e.count(t).await);
    }

    for p in PRODUCTS {
        e.set_aside(p);
    }
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    for (t, n) in tables.iter().zip(before) {
        assert_eq!(e.count(t).await, n, "{t}");
    }
}

/// A run over an export missing a product deletes nothing and keeps that
/// product's stamps, so when it comes back smaller the next run still
/// deletes what it dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_product_that_returns_smaller_loses_what_it_dropped() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("chat_messages").await, DM_MESSAGES + SPACE_MESSAGES);

    let aside = e.set_aside("Google Chat");
    e.sync().await;
    std::fs::remove_file(aside.join("Groups/DM TNG-BRIDGE/messages.json")).unwrap();
    e.put_back("Google Chat", &aside);
    let s = e.sync().await;
    assert_eq!(s.removed, DM_MESSAGES as usize, "{s:?}");
    assert_eq!(e.count("chat_messages").await, SPACE_MESSAGES);
    assert_eq!(e.count("chat_groups").await, 3);
}

// ── What a run could not do is a problem until it succeeds ──────────

const MAPS_PHOTO_SIDECAR: &str = "Maps/Photos and videos/2026-06-04-tenfwd.jpg.json";
const MAPS_PHOTO_MEDIA: &str = "Maps/Photos and videos/2026-06-04-tenfwd.jpg";
const CHAT_ATTACHMENT: &str = "Google Chat/Groups/DM TNG-BRIDGE/course-laid-in.txt";
const GEMINI_ATTACHMENT: &str =
    "My Activity/Gemini Apps/Prime Directive summary-1701236400000001.txt";
const VOICE_MMS: &str = "Voice/Calls/Jean-Luc Picard - Text - 2364-03-01T09_00_00Z-1-1.jpg";
/// An attachment named with no extension, which Google wrote as
/// `File-tricorder-scan.jpg` and `File-tricorder-scan(1).jpg`.
const CHAT_AMBIGUOUS: &str =
    "chat_attachments:TNG-BRIDGE/T3/T3#TNG-BRIDGE/T3/T3/File-tricorder-scan";
const VOICE_MISSED: &str = "Voice/Calls/Wesley Crusher - Missed - 2364-03-03T11_00_00Z.html";

/// What the checked-in export makes on every run, built in on purpose:
/// a saved place with no key, a Chat attachment the export lacks, one Google wrote two
/// numbered files for, and the files no feed reads
/// (`unread_files_are_rows_by_shape` tests those).
fn from_the_fixture(key: &str) -> bool {
    key.starts_with("skipped:unread_files:")
        || key.starts_with("skipped:maps_saved_places:")
        || key == "chat_attachments:TNG-BRIDGE/T2/T2#TNG-BRIDGE/T2/T2/risa-shore-leave.png"
        || key == CHAT_AMBIGUOUS
}

impl Export {
    /// `(scope_key, severity, reason)` of every problem the test made,
    /// sorted.
    async fn problems(&self) -> Vec<(String, String, String)> {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let rows: Vec<(String, String, String)> =
            test_sql!("SELECT scope_key, severity, reason FROM problems ORDER BY scope_key")
                .query_as()
                .fetch_all(db.pool())
                .await
                .unwrap();
        db.close().await;
        rows.into_iter()
            .filter(|r| !from_the_fixture(&r.0))
            .collect()
    }

    async fn keys(&self) -> Vec<String> {
        self.problems().await.into_iter().map(|r| r.0).collect()
    }

    /// The keys of a part's `skipped:` rows end in a hash, so a
    /// test names the part.
    async fn skipped_parts(&self) -> Vec<String> {
        self.keys()
            .await
            .into_iter()
            .map(|k| match k.strip_prefix("skipped:") {
                Some(rest) => format!("skipped:{}", rest.rsplit_once(':').unwrap().0),
                None => k,
            })
            .collect()
    }

    /// Move a file out of the export; returns where it went.
    fn take(&self, rel: &str) -> PathBuf {
        let aside = self.work.path().join("taken").join(rel);
        std::fs::create_dir_all(aside.parent().unwrap()).unwrap();
        std::fs::rename(self.root.join(rel), &aside).unwrap();
        aside
    }
}

/// A feed that fails as a whole is a `phase:` row, and the rest of the
/// export still lands; the run that reads it clears the row.
#[tokio::test(flavor = "multi_thread")]
async fn a_feed_that_fails_is_a_phase_problem_until_it_reads() {
    let e = Export::new();
    let good = std::fs::read(e.root.join(REVIEWS)).unwrap();
    std::fs::write(e.root.join(REVIEWS), b"{ not json").unwrap();
    let s = e.sync().await;
    assert_eq!(s.feeds_failed, 1, "{s:?}");
    assert!(s.maps_saved_places > 0, "the other feeds ran: {s:?}");
    assert_eq!(e.keys().await, ["phase:maps_reviews"]);

    std::fs::write(e.root.join(REVIEWS), good).unwrap();
    e.sync().await;
    assert_eq!(e.keys().await, Vec::<String>::new());
    assert_eq!(e.count("maps_reviews").await, 3);
}

/// A sidecar that will not parse is left unstamped and named; a photo
/// whose media is not in the export lands without bytes, says so on its
/// record, and is looked for again until it is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_maps_photo_that_did_not_read_is_tried_again_until_it_does() {
    let e = Export::new();
    let media = e.take(MAPS_PHOTO_MEDIA);
    e.sync().await;
    assert_eq!(
        e.problems().await,
        [(
            "maps_photos:2026-06-04-tenfwd.jpg".to_string(),
            "warning".to_string(),
            "not_found".to_string()
        )]
    );
    assert_eq!(
        e.count("maps_photos").await,
        1,
        "the row lands without bytes"
    );

    std::fs::rename(&media, e.root.join(MAPS_PHOTO_MEDIA)).unwrap();
    let s = e.sync().await;
    assert_eq!(s.blobs_stored, 1, "{s:?}");
    assert_eq!(e.keys().await, Vec::<String>::new());

    let sidecar = std::fs::read(e.root.join(MAPS_PHOTO_SIDECAR)).unwrap();
    std::fs::write(e.root.join(MAPS_PHOTO_SIDECAR), b"{").unwrap();
    e.sync().await;
    assert_eq!(e.skipped_parts().await, ["skipped:maps_photos"]);
    std::fs::write(e.root.join(MAPS_PHOTO_SIDECAR), sidecar).unwrap();
    e.sync().await;
    assert_eq!(e.keys().await, Vec::<String>::new());
}

/// One Chat file that will not parse costs that file, not the feed; an
/// attachment not in the export is a warning on its edge, tried again
/// though the `messages.json` naming it is unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_file_or_attachment_that_did_not_read_is_tried_again() {
    let e = Export::new();
    let attachment = e.take(CHAT_ATTACHMENT);
    let good = std::fs::read(e.root.join(MESSAGES)).unwrap();
    std::fs::write(e.root.join(MESSAGES), b"{ not json").unwrap();
    let s = e.sync().await;
    assert_eq!(s.chat_users, 1, "the rest of the feed landed: {s:?}");
    assert_eq!(e.skipped_parts().await, ["skipped:google_chat"]);

    std::fs::write(e.root.join(MESSAGES), good).unwrap();
    e.sync().await;
    assert_eq!(e.count("chat_messages").await, DM_MESSAGES + SPACE_MESSAGES);
    assert_eq!(
        e.problems().await,
        [(
            "chat_attachments:TNG-BRIDGE/T2/T2#TNG-BRIDGE/T2/T2/course-laid-in.txt".to_string(),
            "warning".to_string(),
            "not_found".to_string()
        )]
    );

    std::fs::rename(&attachment, e.root.join(CHAT_ATTACHMENT)).unwrap();
    let s = e.sync().await;
    assert_eq!(
        s.chat_messages, 0,
        "messages.json was not read again: {s:?}"
    );
    assert_eq!(s.blobs_stored, 1, "{s:?}");
    assert_eq!(e.keys().await, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gemini_attachment_not_in_the_export_is_tried_again() {
    let e = Export::new();
    let attachment = e.take(GEMINI_ATTACHMENT);
    e.sync().await;
    let problems = e.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].0.starts_with("gemini_attachments:")
            && problems[0]
                .0
                .ends_with("/Prime Directive summary-1701236400000001.txt"),
        "{problems:?}"
    );
    assert_eq!(
        (problems[0].1.as_str(), problems[0].2.as_str()),
        ("warning", "not_found")
    );

    std::fs::rename(&attachment, e.root.join(GEMINI_ATTACHMENT)).unwrap();
    let s = e.sync().await;
    assert_eq!(s.gemini_activity, 0, "the activity file was not read again");
    assert_eq!(e.keys().await, Vec::<String>::new());
}

/// A Voice file whose attachment is not in the export is named and read
/// again next run, and the read that finds it clears the row. No run can
/// change what an export holds, so it is a warning: it read as a failure
/// on every run for as long as the export stayed.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_attachment_not_in_the_export_is_tried_again() {
    let e = Export::new();
    let mms = e.take(VOICE_MMS);
    e.sync().await;
    assert_eq!(e.skipped_parts().await, ["skipped:google_voice"]);
    let rows = e.problems().await;
    assert_eq!(
        (rows[0].1.as_str(), rows[0].2.as_str()),
        ("warning", "not_found")
    );
    e.sync().await;
    assert_eq!(
        e.skipped_parts().await,
        ["skipped:google_voice"],
        "still not there"
    );

    std::fs::rename(&mms, e.root.join(VOICE_MMS)).unwrap();
    let s = e.sync().await;
    assert_eq!(s.blobs_stored, 1, "{s:?}");
    assert_eq!(e.keys().await, Vec::<String>::new());
    let s = e.sync().await;
    assert_eq!(s.voice_messages, 0, "stamped once it read whole: {s:?}");
}

/// A run that deletes nothing must leave the rewritten file looking
/// rewritten, or the next run reads only what changed, deletes nothing,
/// and the record the rewrite dropped stays for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_rewrite_seen_on_a_run_that_deletes_nothing_is_acted_on_by_the_next() {
    let e = Export::new();
    e.sync().await;
    let before = e.count("voice_messages").await;

    e.rewrite(VOICE_MISSED, |html| {
        html.replace(
            "2364-03-03T11:00:00.000-08:00",
            "2364-03-03T12:00:00.000-08:00",
        )
    });
    let bills = std::fs::read(e.root.join("Voice/Bills.html")).unwrap();
    std::fs::write(e.root.join("Voice/Bills.html"), b"\xff\xfe").unwrap();
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(e.count("voice_messages").await, before + 1);
    let keys = e.keys().await;
    assert!(
        keys.contains(&"listing:removed_records".to_string()),
        "{keys:?}"
    );

    std::fs::write(e.root.join("Voice/Bills.html"), bills).unwrap();
    let s = e.sync().await;
    assert_eq!(s.removed, 1, "the call the rewrite replaced goes: {s:?}");
    assert_eq!(e.count("voice_messages").await, before);
    assert_eq!(e.keys().await, Vec::<String>::new());
}

/// A stopped run reports nothing, so it clears nothing either.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_run_leaves_the_last_runs_problems() {
    let e = Export::new();
    let good = std::fs::read(e.root.join(REVIEWS)).unwrap();
    std::fs::write(e.root.join(REVIEWS), b"{ not json").unwrap();
    e.sync().await;
    assert_eq!(e.keys().await, ["phase:maps_reviews"]);

    std::fs::write(e.root.join(REVIEWS), good).unwrap();
    let db = RawDb::open(&e.db_path).await.unwrap();
    let o = FetchOptions {
        input_path: e.root.clone(),
        ..opts(e.work.path(), &db, SyncFlags::all()).await
    };
    o.control.stop.request();
    ingest::fetch(o).await.unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    assert_eq!(e.keys().await, ["phase:maps_reviews"]);
}

// ── one entry the parser trips on costs only itself ─────────────────

/// A feed that fails costs that feed and nothing else, and says so where
/// the Manage row reads it rather than only in the log.
#[tokio::test(flavor = "multi_thread")]
async fn a_feed_that_fails_is_a_problem_row_and_the_rest_land() {
    let e = Export::new();
    e.rewrite(SAVED, |_| "{ not json".to_string());
    let s = e.sync().await;
    assert_eq!(s.feeds_failed, 1, "{s:?}");
    assert_eq!(s.maps_saved_places, 0, "{s:?}");
    assert_eq!(s.maps_reviews, 3, "{s:?}");
    assert_eq!(s.youtube_watch_history, 4, "{s:?}");

    let db = RawDb::open(&e.db_path).await.unwrap();
    let rows: Vec<(String, String, String)> = test_sql!(
        "SELECT scope_key, severity, sample FROM problems WHERE scope_key LIKE 'phase:%'"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    db.close().await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "phase:maps_saved_places");
    assert_eq!(rows[0].1, "error");
    assert!(rows[0].2.starts_with("parse Saved Places.json"), "{rows:?}");
}

/// An entry read and not stored is a `problems` row, not only a `warn!`
/// per entry in the log, where 321 saved places with no key reached nobody.
#[tokio::test(flavor = "multi_thread")]
async fn entries_read_and_not_stored_are_problem_rows() {
    let (_work, summary, db_path) = run_all().await;
    assert_eq!(summary.maps_saved_places, 3);
    assert_eq!(summary.youtube_watch_history, 4);
    let db = RawDb::open(&db_path).await.unwrap();
    type Row = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    );
    let rows: Vec<Row> = test_sql!(
        "SELECT scope_key, severity, reason, rule, field, sample FROM problems \
         WHERE scope_key LIKE 'skipped:%' AND scope_key NOT LIKE 'skipped:unread_files:%' \
         ORDER BY scope_key"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    db.close().await;
    let [place] = rows.as_slice() else {
        panic!("one row per skipped entry: {rows:?}");
    };
    assert!(
        place.0.starts_with("skipped:maps_saved_places:"),
        "{place:?}"
    );
    assert_eq!(
        (place.1.as_str(), place.2.as_str()),
        ("error", "no_identity")
    );
    assert_eq!(place.4.as_deref(), Some("date"), "{place:?}");
}

/// A feed whose file is unchanged reads nothing and reports nothing, so
/// what it skipped last time must still be a row.
#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_file_keeps_its_skipped_rows() {
    let e = Export::new();
    e.sync().await;
    let skipped = || async {
        let db = RawDb::open(&e.db_path).await.unwrap();
        let n: i64 = test_sql!(
            "SELECT count(*) FROM problems WHERE scope_key LIKE 'skipped:%' \
                 AND scope_key NOT LIKE 'skipped:unread_files:%'"
        )
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
        db.close().await;
        n
    };
    assert_eq!(skipped().await, 1);
    e.sync().await;
    assert_eq!(skipped().await, 1);

    e.rewrite(SAVED, |json| {
        json.replace(
            "\"google_maps_url\": \"https://maps.google.com/?cid=4711\"",
            "\"google_maps_url\": \"https://maps.google.com/?cid=4711\", \
             \"date\": \"2364-06-05T20:00:00Z\"",
        )
    });
    e.sync().await;
    assert_eq!(
        skipped().await,
        0,
        "the place has its date, so its row goes"
    );
}

// ── A file this reader cannot read deletes nothing ───────────────────

impl Export {
    async fn phase_problems(&self) -> Vec<String> {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let keys = test_sql!(
            "SELECT scope_key FROM problems WHERE scope_key LIKE 'phase:%' ORDER BY scope_key"
        )
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
        db.close().await;
        keys
    }
}

/// Every feature keeps its place in the list and loses the field the
/// reader keys it by, as if Google had renamed it.
fn rename_properties(json: String) -> String {
    json.replace("\"properties\"", "\"attributes\"")
}

fn rename_cells(html: String) -> String {
    html.replace("<div class=\"outer-cell", "<div class=\"activity-entry")
}

fn two_column_csv(_: String) -> String {
    "Channel Id,Channel Title\nUCpicard001,Captain's Log Official\n".to_string()
}

fn no_feature_list(_: String) -> String {
    r#"{"type":"FeatureCollection","items":[]}"#.to_string()
}

type Edit = fn(String) -> String;

/// One single-file feed's file, rewritten by `edit` between two syncs.
struct Rewrite {
    rel: &'static str,
    feed: &'static str,
    table: &'static str,
    rows: i64,
    edit: Edit,
}

/// A newer export in a layout this reader does not know deletes nothing
/// and fails its feed where a person sees it. Read as a file that lists
/// nothing, it deleted every watch, subscription, review or Gemini
/// activity; a Maps file with no `features` was a quiet `warn!` with the
/// file marked read.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_in_a_layout_this_reader_does_not_know_deletes_nothing_and_says_so() {
    let reviews = |edit| Rewrite {
        rel: REVIEWS,
        feed: "maps_reviews",
        table: "maps_reviews",
        rows: 3,
        edit,
    };
    let gemini = |edit| Rewrite {
        rel: GEMINI,
        feed: "gemini_apps",
        table: "gemini_activity",
        rows: 3,
        edit,
    };
    let cases = [
        reviews(no_feature_list),
        reviews(rename_properties),
        Rewrite {
            rel: SAVED,
            feed: "maps_saved_places",
            table: "maps_saved_places",
            rows: 3,
            edit: rename_properties,
        },
        Rewrite {
            rel: SUBSCRIPTIONS,
            feed: "youtube_subscriptions",
            table: "youtube_subscriptions",
            rows: 3,
            edit: two_column_csv,
        },
        Rewrite {
            rel: WATCH_HISTORY,
            feed: "youtube_watch_history",
            table: "youtube_watch_history",
            rows: 4,
            edit: rename_cells,
        },
        gemini(rename_cells),
        gemini(|_| String::new()),
    ];
    for c in cases {
        let e = Export::new();
        e.sync().await;
        assert_eq!(e.count(c.table).await, c.rows, "{}", c.rel);

        e.rewrite(c.rel, c.edit);
        let s = e.sync().await;
        assert_eq!(s.removed, 0, "{}: {s:?}", c.rel);
        assert_eq!(e.count(c.table).await, c.rows, "{}", c.rel);
        assert_eq!(
            e.phase_problems().await,
            vec![format!("phase:{}", c.feed)],
            "{}",
            c.rel
        );
    }
}

/// The other side of that rule: a file in the known layout that lists
/// nothing is a product emptied upstream, and empties its table.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_lists_nothing_empties_its_table() {
    fn no_features(_: String) -> String {
        r#"{"type":"FeatureCollection","features":[]}"#.to_string()
    }
    fn header_only(csv: String) -> String {
        csv.lines().next().unwrap().to_string() + "\n"
    }
    let cases: [(&str, &str, Edit); 3] = [
        (REVIEWS, "maps_reviews", no_features),
        (SAVED, "maps_saved_places", no_features),
        (SUBSCRIPTIONS, "youtube_subscriptions", header_only),
    ];
    for (rel, table, edit) in cases {
        let e = Export::new();
        e.sync().await;
        e.rewrite(rel, edit);
        e.sync().await;
        assert_eq!(e.count(table).await, 0, "{rel}");
        assert_eq!(e.phase_problems().await, Vec::<String>::new(), "{rel}");
    }
}

// ── A unit read whole is replaced in one transaction ────────────────

impl Export {
    async fn exec(&self, sql: Sql) {
        let db = RawDb::open(&self.db_path).await.unwrap();
        sql.query().execute(db.pool()).await.unwrap();
        db.commit_all("test").await.unwrap();
        db.close().await;
    }
}

// ── A reader that changes reaches a store already synced ────────────

impl Export {
    async fn schema_version(&self) -> String {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let v = test_sql!("SELECT value FROM _datalib_meta WHERE key = 'schema_version'")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        db.close().await;
        v
    }
}

/// An unchanged file is not read again, so a store an earlier build
/// synced would never meet the fixed Maps, YouTube and Gemini readers.
/// Rung 1 of the ladder deletes those feeds' stamps, and only theirs.
#[tokio::test(flavor = "multi_thread")]
async fn rung_1_reads_the_feeds_whose_reader_changed_again() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(
        e.schema_version().await,
        "9",
        "a new store starts at the top"
    );
    assert_eq!(e.sync().await.gemini_activity, 0, "nothing changed");

    e.exec(test_sql!(
        "UPDATE _datalib_meta SET value = '0' WHERE key = 'schema_version'"
    ))
    .await;
    let s = e.sync().await;
    assert_eq!(e.schema_version().await, "9");
    assert_eq!(
        (
            s.maps_photos,
            s.maps_saved_places,
            s.youtube_watch_history,
            s.gemini_activity
        ),
        (1, 3, 4, 3),
        "{s:?}"
    );
}

/// Rung 2 deletes the stamps of the files whose timestamps name a zone,
/// and only those.
#[tokio::test(flavor = "multi_thread")]
async fn rung_2_reads_the_feeds_with_zoned_timestamps_again() {
    let e = Export::new();
    e.sync().await;
    e.exec(test_sql!(
        "UPDATE _datalib_meta SET value = '1' WHERE key = 'schema_version'"
    ))
    .await;
    let s = e.sync().await;
    assert_eq!(e.schema_version().await, "9");
    assert_eq!(
        (s.youtube_watch_history, s.gemini_activity, s.chat_messages),
        (4, 3, (DM_MESSAGES + SPACE_MESSAGES) as usize),
        "{s:?}"
    );
}

/// Rung 3 deletes the stamps of the Chat files, whose reader now stores
/// the files a message's earlier versions name, and only those. Without
/// it a store synced before keeps an earlier version's file unstored.
#[tokio::test(flavor = "multi_thread")]
async fn rung_3_reads_the_chat_files_again() {
    let e = Export::new();
    e.sync().await;
    e.exec(test_sql!(
        "UPDATE _datalib_meta SET value = '2' WHERE key = 'schema_version'"
    ))
    .await;
    let s = e.sync().await;
    assert_eq!(e.schema_version().await, "9");
    assert_eq!(
        s.chat_messages,
        (DM_MESSAGES + SPACE_MESSAGES) as usize,
        "{s:?}"
    );
}

/// Rung 4 deletes the stamps of the Voice files, whose reader now reads
/// a call whose name leaves its type out by its markup, and only those.
#[tokio::test(flavor = "multi_thread")]
async fn rung_4_reads_the_voice_files_again() {
    let e = Export::new();
    e.sync().await;
    e.exec(test_sql!(
        "UPDATE _datalib_meta SET value = '3' WHERE key = 'schema_version'"
    ))
    .await;
    let s = e.sync().await;
    assert_eq!(e.schema_version().await, "9");
    assert!(s.voice_messages > 0, "{s:?}");
}

/// Rung 5 deletes the stamps of the Voice files, whose message, bill and
/// group ids now hash their text with blake3. Reading them again writes
/// each record under its new id and deletes it under the old.
#[tokio::test(flavor = "multi_thread")]
async fn rung_5_rekeys_the_voice_records_by_reading_their_files_again() {
    let e = Export::new();
    e.sync().await;
    let ids = || async {
        let db = RawDb::open(&e.db_path).await.unwrap();
        let ids: Vec<String> = test_sql!(
            "SELECT id FROM voice_messages UNION ALL SELECT id FROM voice_bills ORDER BY 1"
        )
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
        db.close().await;
        ids
    };
    let fresh = ids().await;
    assert!(!fresh.is_empty());
    e.exec(test_sql!("UPDATE voice_messages SET id = 'old-' || id"))
        .await;
    e.exec(test_sql!("UPDATE voice_bills SET id = 'old-' || id"))
        .await;
    e.exec(test_sql!(
        "UPDATE _datalib_meta SET value = '4' WHERE key = 'schema_version'"
    ))
    .await;
    let s = e.sync().await;
    assert_eq!(e.schema_version().await, "9");
    assert!(s.voice_messages > 0, "{s:?}");
    assert_eq!(ids().await, fresh, "every record under this build's id");
}

/// Rung 7 renames `when_ts` to `occurred_at`, and writes a Maps photo's
/// Unix seconds, which an older build stored as the export wrote them, as
/// the RFC 9557 time the ingest writes now.
#[tokio::test(flavor = "multi_thread")]
async fn rung_7_names_a_records_time_occurred_at_and_writes_a_maps_photos_as_rfc_9557() {
    let e = Export::new();
    e.sync().await;
    let db_path = e.db_path.clone();
    let times = |column: &'static str| {
        let db_path = db_path.clone();
        async move {
            let db = RawDb::open(&db_path).await.unwrap();
            let sql = Sql::dynamic(
                test_sql_id!(),
                format!("SELECT {column} FROM maps_photos ORDER BY id"),
            );
            let times: Vec<Option<String>> = sql.query_scalar().fetch_all(db.pool()).await.unwrap();
            db.close().await;
            times
        }
    };
    let fresh = times("occurred_at").await;
    assert!(
        fresh.iter().flatten().all(|t| t.ends_with('Z')),
        "the ingest writes RFC 9557: {fresh:?}"
    );
    assert!(
        fresh.iter().any(Option::is_some),
        "the fixture has a dated photo"
    );
    let db = RawDb::open(&e.db_path).await.unwrap();
    for sql in [
        test_sql!("ALTER TABLE maps_photos RENAME COLUMN occurred_at TO when_ts"),
        test_sql!("ALTER TABLE chat_messages RENAME COLUMN occurred_at TO when_ts"),
        test_sql!("UPDATE maps_photos SET when_ts = CAST(unixepoch(when_ts) AS TEXT)"),
        test_sql!("UPDATE _datalib_meta SET value = '6' WHERE key = 'schema_version'"),
    ] {
        sql.query().execute(db.pool()).await.unwrap();
    }
    db.commit_all("an older build").await.unwrap();
    db.close().await;

    assert_eq!(e.schema_version().await, "9");
    assert_eq!(times("occurred_at").await, fresh);
}

/// Google names some calls `<who> - <stamp>.html`, with no type, and cuts
/// a long name to `<who> - Pla(2).html` or `<who> - Voi.html`; each read as
/// a text thread with no message and failed. They are call records, by their markup, and a
/// `Group Conversation - <stamp>.html` is still a thread.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_file_whose_name_leaves_its_type_out_is_read_by_its_markup() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.skipped_parts().await, Vec::<String>::new());
    let db = RawDb::open(&e.db_path).await.unwrap();
    let kinds: Vec<(String, i64)> = test_sql!("SELECT kind, count(*) FROM voice_messages WHERE folder = 'calls' GROUP BY kind ORDER BY kind").query_as()
    .fetch_all(db.pool())
    .await
    .unwrap();
    db.close().await;
    assert_eq!(
        kinds,
        [
            ("missed".to_string(), 1),
            ("placed".to_string(), 2),
            ("text".to_string(), 6),
            ("voicemail".to_string(), 2),
        ]
    );
    // A cut-short voicemail's link names its recording in full, and the
    // recording on disk is cut short like the record.
    let db = RawDb::open(&e.db_path).await.unwrap();
    let audio: Vec<(String, Option<String>)> =
        test_sql!("SELECT name, blake3 FROM voice_attachments WHERE name LIKE '% - Voi.mp3'")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    db.close().await;
    assert_eq!(audio.len(), 1, "{audio:?}");
    assert!(audio[0].1.is_some(), "{audio:?}");
}

/// An export from an English locale outside North America names its zone
/// `CEST`. The Gemini file read as a layout the reader did not know, and
/// every YouTube watch landed with no time.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_dated_in_central_european_time_lands_its_times() {
    let e = Export::new();
    let to_cest = |html: String| html.replace(" PDT", " CEST");
    e.rewrite(GEMINI, to_cest);
    e.rewrite(WATCH_HISTORY, to_cest);
    let s = e.sync().await;
    assert_eq!(
        (s.gemini_activity, s.youtube_watch_history),
        (3, 4),
        "{s:?}"
    );
    assert_eq!(s.feeds_failed, 0, "{s:?}");
    assert_eq!(e.count_timed("gemini_activity").await, 3);
    assert_eq!(e.count_timed("youtube_watch_history").await, 4);
}

impl Export {
    async fn count_timed(&self, table: &str) -> i64 {
        let db = RawDb::open(&self.db_path).await.unwrap();
        // `table` is a literal at every callsite.
        let n = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT count(*) FROM {table} WHERE occurred_at LIKE '%+02:00'"),
        )
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
        db.close().await;
        n
    }
}

impl Export {
    /// Put `Takeout_v2`, the same account's next export, in place of the
    /// products it holds.
    fn export_again(&self) {
        let newer = fixture_root().with_file_name("Takeout_v2");
        for product in std::fs::read_dir(&newer).unwrap() {
            std::fs::remove_dir_all(self.root.join(product.unwrap().file_name())).unwrap();
        }
        copy_tree(&newer, &self.root);
    }

    async fn ids(&self) -> BTreeSet<String> {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let mut out = BTreeSet::new();
        for table in schema_raw::DATA_TABLES
            .iter()
            .chain(schema_raw::EDGE_TABLES)
        {
            // Audited: `table` is one of this source's own.
            let sql = Sql::dynamic(test_sql_id!(), format!("SELECT id FROM {table}"));
            let ids: Vec<String> = sql.query_scalar().fetch_all(db.pool()).await.unwrap();
            out.extend(ids.into_iter().map(|id| format!("{table} {id}")));
        }
        db.close().await;
        out
    }
}

/// `Takeout_v2` holds every record of the first export, each as a later
/// export was seen to write it: dates in the zone of the day it was made,
/// a Keep note's time to the microsecond where it was cut to the
/// millisecond, an app renamed, a notebook given the `id` it had none of.
/// Any of these in a record's id deleted the record and added it again,
/// and what was linked to it was lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_export_of_the_same_records_keeps_their_ids() {
    let e = Export::new();
    e.sync().await;
    let first = e.ids().await;
    e.export_again();
    let s = e.sync().await;
    assert_eq!((s.feeds_failed, s.removed), (0, 0), "{s:?}");
    let second = e.ids().await;
    // A file kept whole is its path, which is the export's to change.
    let is_record = |id: &&String| !id.starts_with("export_files ");
    let gone: Vec<&String> = first.difference(&second).filter(is_record).collect();
    assert!(gone.is_empty(), "{gone:#?}");
    let new: Vec<&str> = second
        .difference(&first)
        .filter(is_record)
        .map(|id| id.split_once(' ').unwrap().0)
        .collect();
    assert_eq!(
        new,
        ["export_records", "export_records", "youtube_watch_history"],
        "the call, the search and the video since"
    );
    assert!(e.problems().await.is_empty(), "{:?}", e.problems().await);
}

/// A note's file is named after its title: the note renamed is one row,
/// from its new file.
#[tokio::test(flavor = "multi_thread")]
async fn a_keep_note_renamed_is_the_same_note() {
    let e = Export::new();
    e.sync().await;
    e.export_again();
    e.sync().await;
    let titles = |file| payloads_of(&e, "export_records", file);
    assert!(titles("Keep/Engineering.json").await.is_empty());
    let note = titles("Keep/Main engineering.json").await;
    assert_eq!(note[0]["title"], "Main engineering");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keep_picture_is_held_under_its_note_and_leaves_with_it() {
    let e = Export::new();
    e.sync().await;
    // Named `.jpeg` by the note and `.jpg` on disk, as Google does.
    assert_eq!(
        e.count("keep_attachments WHERE blake3 IS NOT NULL").await,
        1
    );
    e.remove("Keep/2026-06-03T08_00_00.625Z.json");
    e.sync().await;
    assert_eq!(e.count("keep_attachments").await, 0);
}

/// Two notes made in one millisecond share a row: the one not held is
/// said.
#[tokio::test(flavor = "multi_thread")]
async fn two_keep_notes_made_at_once_are_a_problem() {
    let e = Export::new();
    let note = std::fs::read(e.root.join("Keep/Engineering.json")).unwrap();
    std::fs::write(e.root.join("Keep/Copy.json"), note).unwrap();
    e.sync().await;
    assert_eq!(e.skipped_parts().await, ["skipped:keep_notes"]);
}

/// Each folder of My Activity is a product a person ticks, so an export
/// without one deletes nothing of it, while an entry gone from a page is
/// deleted.
#[tokio::test(flavor = "multi_thread")]
async fn an_activity_product_left_out_of_an_export_keeps_its_entries() {
    let e = Export::new();
    e.sync().await;
    let entries = "export_records WHERE feed = 'my_activity'";
    assert_eq!(e.count(entries).await, 5);
    e.remove("My Activity/Search/MyActivity.html");
    e.rewrite("My Activity/YouTube/MyActivity.html", drop_first_cell);
    e.sync().await;
    assert_eq!(e.count(entries).await, 4);
}

const VOICE_TEXT: &str = "Voice/Calls/Jean-Luc Picard - Text - 2364-03-01T09_00_00Z.html";

/// Voice stamped the files it read in one transaction and pruned what
/// they no longer held in a later one. A run that failed between the two
/// left the rewritten file stamped, so no later run read every file again
/// and the call the rewrite replaced stayed for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_run_that_fails_before_its_prune_prunes_on_the_next() {
    let e = Export::new();
    e.sync().await;
    let before = e.count("voice_messages").await;

    e.rewrite(VOICE_MISSED, |html| {
        html.replace(
            "2364-03-03T11:00:00.000-08:00",
            "2364-03-03T12:00:00.000-08:00",
        )
    });
    e.exec(test_sql!(
        "CREATE TRIGGER refuse_prune BEFORE DELETE ON voice_messages \
         BEGIN SELECT RAISE(ABORT, 'crash at the prune'); END"
    ))
    .await;
    let failed = e.sync().await;
    assert_eq!(failed.feeds_failed, 1, "{failed:?}");
    e.exec(test_sql!("DROP TRIGGER refuse_prune")).await;

    e.sync().await;
    assert_eq!(
        e.count("voice_messages").await,
        before,
        "the call the rewrite replaced goes"
    );
}

/// The same window in Chat: a re-read `messages.json` was stamped before
/// the messages it dropped were deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_run_that_fails_before_its_prune_prunes_on_the_next() {
    let e = Export::new();
    e.sync().await;

    let path = e.root.join(MESSAGES);
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    doc["messages"].as_array_mut().unwrap().pop();
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    e.exec(test_sql!(
        "CREATE TRIGGER refuse_prune BEFORE DELETE ON chat_messages \
         BEGIN SELECT RAISE(ABORT, 'crash at the prune'); END"
    ))
    .await;
    let failed = e.sync().await;
    assert_eq!(failed.feeds_failed, 1, "{failed:?}");
    e.exec(test_sql!("DROP TRIGGER refuse_prune")).await;

    e.sync().await;
    assert_eq!(
        e.count("chat_messages").await,
        DM_MESSAGES - 1 + SPACE_MESSAGES,
        "the message the file dropped goes"
    );
}

/// A `messages.json` whose entries none carry a `message_id` read as a
/// group with no messages, and every message of the group was deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_messages_file_none_of_whose_entries_has_an_id_deletes_nothing() {
    let e = Export::new();
    e.sync().await;

    std::fs::write(
        e.root.join(MESSAGES),
        br#"{"messages": [{"text": "Engage."}, {"text": "Make it so."}]}"#,
    )
    .unwrap();
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(e.count("chat_messages").await, DM_MESSAGES + SPACE_MESSAGES);
    assert_eq!(e.skipped_parts().await, ["skipped:google_chat"]);

    std::fs::write(e.root.join(MESSAGES), br#"{"messages": []}"#).unwrap();
    let s = e.sync().await;
    assert_eq!(
        s.removed, DM_MESSAGES as usize,
        "a list of no messages empties the group"
    );
    assert_eq!(e.count("chat_messages").await, SPACE_MESSAGES);
}

/// A Voice file rewritten to nothing (a text thread with no message, a
/// call record with no time, a bills page with no table) read as a file
/// holding nothing, and the prune deleted what it had held.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_file_that_is_recognizably_nothing_deletes_nothing() {
    let e = Export::new();
    e.sync().await;
    let messages = e.count("voice_messages").await;
    let bills = e.count("voice_bills").await;

    for rel in [VOICE_TEXT, VOICE_MISSED, "Voice/Bills.html"] {
        let good = std::fs::read(e.root.join(rel)).unwrap();
        std::fs::write(e.root.join(rel), b"").unwrap();
        let s = e.sync().await;
        assert_eq!(s.removed, 0, "{rel} emptied: {s:?}");
        assert_eq!(e.count("voice_messages").await, messages, "{rel}");
        assert_eq!(e.count("voice_bills").await, bills, "{rel}");
        assert!(
            e.skipped_parts()
                .await
                .contains(&"skipped:google_voice".to_string()),
            "{rel} is a problem"
        );
        std::fs::write(e.root.join(rel), good).unwrap();
    }
}

/// Reading an unchanged export again must leave the store as it was but
/// for the run's own `sync_runs` row: a re-stamped sidecar is a bigger
/// store on every sync. The Chat attachment the fixture leaves out stays
/// out: a problem recorded again unchanged changes nothing either.
#[tokio::test(flavor = "multi_thread")]
async fn reading_an_unchanged_export_again_commits_only_its_run() {
    let e = Export::new();
    let mut commits = Vec::new();
    for _ in 0..2 {
        let db = RawDb::open(&e.db_path).await.unwrap();
        ingest::fetch(FetchOptions {
            input_path: e.root.clone(),
            ..opts(e.work.path(), &db, SyncFlags::all()).await
        })
        .await
        .unwrap();
        commits.push(
            datalib_etl::doltlite_raw::commit_run(db.pool(), "test")
                .await
                .unwrap(),
        );
        db.close().await;
    }
    let db = RawDb::open(&e.db_path).await.unwrap();
    let changed = datalib_etl::doltlite_raw::tables_changed(
        db.pool(),
        commits[0].as_deref().expect("the first read commits"),
        commits[1]
            .as_deref()
            .expect("the second commits its run's row"),
    )
    .await
    .unwrap();
    db.close().await;
    assert_eq!(
        changed,
        ["sync_runs"],
        "reading an unchanged export again changes nothing in the store but its run's row"
    );
}

#[cfg(unix)]
fn lock(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        std::fs::read(path).is_err(),
        "this user reads a mode-000 file"
    );
}

#[cfg(unix)]
fn unlock(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
}

/// A Voice file that will not open may hold any record, so a run that
/// reads the rest deletes nothing while it is unread. It was a walk
/// error before; once it was not, the prune took what only it held.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_voice_file_that_will_not_open_holds_deletions_back() {
    let e = Export::new();
    e.sync().await;
    let before = e.count("voice_messages").await;
    let bills = e.count("voice_bills").await;

    e.rewrite(VOICE_MISSED, |html| {
        html.replace(
            "2364-03-03T11:00:00.000-08:00",
            "2364-03-03T12:00:00.000-08:00",
        )
    });
    let locked = e.root.join("Voice/Bills.html");
    lock(&locked);
    let s = e.sync().await;
    unlock(&locked);
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(e.count("voice_bills").await, bills);
    let keys = e.skipped_parts().await;
    assert_eq!(
        keys,
        [
            "files:Voice/Bills.html",
            "listing:removed_records",
            "skipped:other_files"
        ],
        "{keys:?}"
    );

    let s = e.sync().await;
    assert_eq!(s.removed, 1, "the call the rewrite replaced goes: {s:?}");
    assert_eq!(e.count("voice_messages").await, before);
    assert_eq!(e.keys().await, Vec::<String>::new());
}

/// A photo whose sidecar will not open is there: it keeps its row, with
/// a row of its own saying why, until the sidecar opens.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_maps_photo_sidecar_that_will_not_open_keeps_its_row() {
    let e = Export::new();
    e.sync().await;
    assert_eq!(e.count("maps_photos").await, 1);

    let rel = MAPS_PHOTO_SIDECAR;
    let locked = e.root.join(rel);
    lock(&locked);
    let s = e.sync().await;
    unlock(&locked);
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(e.count("maps_photos").await, 1);
    assert_eq!(
        e.skipped_parts().await,
        ["skipped:maps_photos", "skipped:other_files"]
    );

    e.sync().await;
    assert_eq!(e.keys().await, Vec::<String>::new());
}

// ── What no row holds is kept whole ──────────────────────────────────

/// The fixture's files whose every value is in a row. A reader that stops
/// keeping a value takes its file off this list, and the file is kept
/// whole instead.
const HELD_IN_ROWS: &[&str] = &[
    "Google Chat/Groups/DM EMPTYdm01/group_info.json",
    "Google Chat/Groups/DM EMPTYdm01/messages.json",
    "Google Chat/Groups/DM TNG-BRIDGE/group_info.json",
    "Google Chat/Groups/DM TNG-BRIDGE/messages.json",
    "Google Chat/Groups/Space AAAATenFwd/group_info.json",
    "Google Chat/Groups/Space AAAATenFwd/messages.json",
    "Google Chat/Users/User 1234567890/user_info.json",
    "Google Meet/ConferenceHistory/conference_history_records.csv",
    "Google Play Store/Installs.json",
    "Google Play Store/Library.json",
    "Google Play Store/Purchase History.json",
    "Keep/2026-06-03T08_00_00.625Z.json",
    "Keep/Away team.json",
    "Keep/Engineering.json",
    "Maps (your places)/Reviews.json",
    "Maps/Photos and videos/2026-06-04-tenfwd.jpg.json",
    "My Activity/Drive/MyActivity.html",
    "My Activity/Gemini Apps/MyActivity.html",
    "My Activity/Search/MyActivity.html",
    "My Activity/YouTube/MyActivity.html",
    "NotebookLM/Warp theory/Discovered Sources/Discovered Sources - 1.json",
    "NotebookLM/Warp theory/Sources/Cochrane, Z. - Continuum distortion propulsion.pdf metadata.json",
    "NotebookLM/Warp theory/Warp theory metadata.json",
    "Saved/Away team favourites.csv",
    "Saved/Shore leave.csv",
    "Tasks/Tasks.json",
    "YouTube and YouTube Music/history/watch-history.html",
    "YouTube and YouTube Music/subscriptions/subscriptions.csv",
];

impl Export {
    fn files(&self) -> BTreeSet<String> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    let rel = path.strip_prefix(root).unwrap();
                    out.insert(rel.to_str().unwrap().to_string());
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(&self.root, &self.root, &mut out);
        out
    }

    /// Each file kept whole, with its bytes out of the blob store.
    async fn whole(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        let db = RawDb::open(&self.db_path).await.unwrap();
        let rows: Vec<(String, String)> =
            test_sql!("SELECT name, blake3 FROM export_files ORDER BY name")
                .query_as()
                .fetch_all(db.pool())
                .await
                .unwrap();
        let mut out = std::collections::BTreeMap::new();
        for (name, blake3) in rows {
            let object = db.cas().get(&blake3).await.unwrap();
            out.insert(name, object.expect("its bytes are stored").bytes);
        }
        db.close().await;
        out
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

/// The export can be deleted once read: each of its files is in the store,
/// byte for byte, unless every value in it is in a row.
#[tokio::test(flavor = "multi_thread")]
async fn every_file_is_in_rows_or_kept_whole() {
    let e = Export::new();
    let left_out = [
        "Drive/plans.docx",
        "Google Photos/Risa/horizon.jpg",
        "Mail/All mail Including Spam and Trash.mbox",
        "YouTube and YouTube Music/videos/away-mission.mp4",
    ];
    for rel in left_out {
        e.write(rel, b"large");
    }
    e.write("Mail/User Settings/Filters.json", b"{\"filters\": []}");
    let s = e.sync().await;
    assert_eq!(s.feeds_failed, 0, "{s:?}");

    let whole = e.whole().await;
    assert_eq!(s.other_files, whole.len(), "{s:?}");
    for (rel, bytes) in &whole {
        assert!(
            *bytes == std::fs::read(e.root.join(rel)).unwrap(),
            "{rel} is kept as other bytes"
        );
    }
    let in_neither: Vec<String> = e
        .files()
        .into_iter()
        .filter(|rel| !whole.contains_key(rel))
        .collect();
    let mut expected: Vec<&str> = HELD_IN_ROWS.iter().chain(&left_out).copied().collect();
    expected.sort();
    assert_eq!(in_neither, expected);

    let again = e.sync().await;
    assert_eq!((again.other_files, again.other_files_removed), (0, 0));
}

/// A page's entry keeps the page's own HTML, so a reader that changes can
/// read it again with the export gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_of_a_page_keeps_its_html() {
    let e = Export::new();
    e.sync().await;
    let db = RawDb::open(&e.db_path).await.unwrap();
    for (table, page) in [
        ("youtube_watch_history", WATCH_HISTORY),
        ("gemini_activity", GEMINI),
    ] {
        let page = std::fs::read_to_string(e.root.join(page)).unwrap();
        for row in db.load_payloads(table).await.unwrap() {
            let html = row["html"].as_str().unwrap();
            assert!(html.starts_with("<div class=\"outer-cell"), "{html}");
            assert!(html.ends_with("</div>") && page.contains(html), "{html}");
        }
    }
    db.close().await;
}

/// An entry its reader cannot store is in no row, so its file is kept, and
/// is let go once every entry is in one.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_an_entry_passed_over_is_kept_until_none_is() {
    let e = Export::new();
    let original = std::fs::read_to_string(e.root.join(REVIEWS)).unwrap();
    e.sync().await;
    assert!(!e.whole().await.contains_key(REVIEWS));

    e.rewrite(REVIEWS, |json| json.replacen("\"date\"", "\"day\"", 1));
    e.sync().await;
    assert!(e.whole().await.contains_key(REVIEWS));

    e.rewrite(REVIEWS, |_| original);
    let s = e.sync().await;
    assert!(!e.whole().await.contains_key(REVIEWS));
    assert_eq!(s.other_files_removed, 0, "it is not gone: {s:?}");
}

/// Two notes made in one millisecond share a row, so the one that lost it
/// is in none.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_another_took_the_row_of_is_kept_whole() {
    let e = Export::new();
    let note = std::fs::read_to_string(e.root.join("Keep/Engineering.json")).unwrap();
    e.write(
        "Keep/Engineering(1).json",
        note.replace("title", "name").as_bytes(),
    );
    e.sync().await;
    let whole = e.whole().await;
    let kept: Vec<&String> = whole
        .keys()
        .filter(|rel| rel.starts_with("Keep/Engineering"))
        .collect();
    assert_eq!(kept.len(), 1, "one of the two: {kept:?}");
}

/// With a feed off its files are kept whole, and its rows take over from
/// them when it is turned on.
#[tokio::test(flavor = "multi_thread")]
async fn a_feed_that_is_off_has_its_files_kept_whole() {
    let e = Export::new();
    e.sync_with(SyncFlags {
        tasks: false,
        ..SyncFlags::all()
    })
    .await;
    assert!(e.whole().await.contains_key("Tasks/Tasks.json"));
    e.sync().await;
    assert!(!e.whole().await.contains_key("Tasks/Tasks.json"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_file_goes_with_its_product_still_there() {
    let e = Export::new();
    e.sync().await;
    e.remove("Keep/Labels.txt");
    e.set_aside("Calendar");
    let s = e.sync().await;
    assert_eq!(s.other_files_removed, 1, "{s:?}");
    let whole = e.whole().await;
    assert!(!whole.contains_key("Keep/Labels.txt"));
    assert!(
        whole.contains_key("Calendar/Bridge duty.ics"),
        "a product the export was asked without is not emptied"
    );
}

/// A person deletes the export once it is read. Nothing it held may go
/// with it, and the sync says so rather than fail.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_that_is_deleted_deletes_nothing() {
    let e = Export::new();
    e.sync().await;
    let (ids, whole) = (e.ids().await, e.whole().await);

    std::fs::remove_dir_all(&e.root).unwrap();
    for recreate in [false, true] {
        if recreate {
            std::fs::create_dir(&e.root).unwrap();
            std::fs::write(e.root.join(".DS_Store"), "x").unwrap();
        }
        let s = e.sync().await;
        assert_eq!(
            (s.removed, s.other_files_removed, s.feeds_failed),
            (0, 0, 0)
        );
        assert_eq!(e.ids().await, ids);
        assert_eq!(e.whole().await, whole);
        let said = e.problems().await;
        assert!(
            said.contains(&(
                "listing:export".to_string(),
                "warning".to_string(),
                "not_found".to_string()
            )),
            "{said:?}"
        );
    }
}

/// A folder that never held an export is a mistake in the config.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_never_read_and_not_there_is_an_error() {
    let e = Export::new();
    let db = RawDb::open(&e.db_path).await.unwrap();
    let read = ingest::fetch(FetchOptions {
        input_path: e.root.join("no such folder"),
        ..opts(e.work.path(), &db, SyncFlags::all()).await
    })
    .await;
    db.close().await;
    assert!(read.is_err(), "{read:?}");
}

/// A store an earlier build synced has entries with no HTML and no word of
/// which files its rows hold, and only a read of each file can say.
#[tokio::test(flavor = "multi_thread")]
async fn rung_9_reads_the_files_again_for_what_their_rows_hold() {
    let e = Export::new();
    e.sync().await;
    let whole = e.whole().await;
    for sql in [
        test_sql!("UPDATE youtube_watch_history SET payload = json_remove(payload, '$.html')"),
        test_sql!("DELETE FROM ingested_files WHERE scope = 'google_takeout/held_in_rows'"),
        test_sql!("UPDATE _datalib_meta SET value = '8' WHERE key = 'schema_version'"),
    ] {
        e.exec(sql).await;
    }
    e.sync().await;
    assert_eq!(e.schema_version().await, "9");
    let db = RawDb::open(&e.db_path).await.unwrap();
    let without: i64 =
        test_sql!("SELECT count(*) FROM youtube_watch_history WHERE payload ->> '$.html' IS NULL")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
    db.close().await;
    assert_eq!(without, 0);
    assert_eq!(e.whole().await, whole, "no file is now held twice");
}

// ── An export left zipped ───────────────────────────────────────────

/// Every fixture file as `(Takeout/<rel>, path)`, for packing into parts.
fn fixture_entries() -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let rel = format!("{rel}/{name}");
            if entry.file_type().unwrap().is_dir() {
                walk(&entry.path(), &rel, out);
            } else {
                out.push((rel, entry.path()));
            }
        }
    }
    let mut out = Vec::new();
    walk(&fixture_root(), "Takeout", &mut out);
    out.sort();
    out
}

/// The fixture as Google would send it in two parts: Chat and Maps in a
/// `.zip`, the rest in a `.tgz`.
fn pack_fixture(dir: &Path) {
    use std::io::Write;
    let (first, rest): (Vec<_>, Vec<_>) = fixture_entries().into_iter().partition(|(rel, _)| {
        rel.starts_with("Takeout/Google Chat/") || rel.starts_with("Takeout/Maps")
    });
    let mut zip = zip::ZipWriter::new(
        std::fs::File::create(dir.join("takeout-23640301T090000Z-1-001.zip")).unwrap(),
    );
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (rel, path) in &first {
        zip.start_file(rel.as_str(), opts).unwrap();
        zip.write_all(&std::fs::read(path).unwrap()).unwrap();
    }
    zip.finish().unwrap();
    let gz = flate2::write::GzEncoder::new(
        std::fs::File::create(dir.join("takeout-23640301T090000Z-2-001.tgz")).unwrap(),
        flate2::Compression::fast(),
    );
    let mut tar = tar::Builder::new(gz);
    for (rel, path) in &rest {
        tar.append_path_with_name(path, rel).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

/// What a fetch landed, less how the export was packed.
fn landed(summary: &ingest::FetchSummary) -> serde_json::Value {
    let mut v = serde_json::to_value(summary).unwrap();
    let obj = v.as_object_mut().unwrap();
    obj.remove("archives");
    obj.remove("unpacked");
    v
}

async fn fetch_from(work: &Path, input: &Path, sync: SyncFlags) -> ingest::FetchSummary {
    let db = RawDb::open(&work.join("gt.doltlite_db")).await.unwrap();
    let mut o = opts(work, &db, sync).await;
    o.input_path = input.to_path_buf();
    let summary = ingest::fetch(o).await.unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    summary
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zipped_export_lands_what_the_unpacked_one_does() {
    let (_tree_work, from_tree, _) = run_all().await;
    let work = tempfile::tempdir().unwrap();
    let parts = work.path().join("export");
    std::fs::create_dir(&parts).unwrap();
    pack_fixture(&parts);

    let first = fetch_from(work.path(), &parts, SyncFlags::all()).await;
    assert_eq!(first.archives, 2);
    assert!(first.unpacked > 0, "{first:?}");
    assert_eq!(landed(&first), landed(&from_tree));
}

/// Unchanged parts are not unpacked again, and no fingerprint of the
/// temporary directory is left in the host cache.
#[tokio::test(flavor = "multi_thread")]
async fn unchanged_parts_are_not_unpacked_again() {
    let work = tempfile::tempdir().unwrap();
    let parts = work.path().join("export");
    std::fs::create_dir(&parts).unwrap();
    pack_fixture(&parts);
    fetch_from(work.path(), &parts, SyncFlags::all()).await;

    let again = fetch_from(work.path(), &parts, SyncFlags::all()).await;
    assert_eq!(again.archives, 2);
    assert_eq!(again.unpacked, 0, "{again:?}");
    assert_eq!(landed(&again), landed(&ingest::FetchSummary::default()));

    let cache = FingerprintCache::open(&work.path().join("fingerprints.sqlite"))
        .await
        .unwrap();
    let rows: Vec<String> = test_sql!("SELECT abs_path FROM fingerprints")
        .query_scalar()
        .fetch_all(cache.pool())
        .await
        .unwrap();
    assert!(
        rows.iter().all(|p| p.contains("/export/takeout-")),
        "only the parts are fingerprinted: {rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_feed_turned_on_later_unpacks_the_parts_again() {
    let work = tempfile::tempdir().unwrap();
    let parts = work.path().join("export");
    std::fs::create_dir(&parts).unwrap();
    pack_fixture(&parts);
    let chat = SyncFlags {
        google_chat: true,
        ..SyncFlags::default()
    };
    let first = fetch_from(work.path(), &parts, chat.clone()).await;
    assert_eq!(first.chat_messages, (DM_MESSAGES + SPACE_MESSAGES) as usize);
    assert_eq!(first.voice_bills, 0);

    let with_voice = SyncFlags {
        google_voice: true,
        ..chat
    };
    let second = fetch_from(work.path(), &parts, with_voice).await;
    assert!(second.unpacked > 0, "{second:?}");
    assert!(second.voice_bills > 0, "{second:?}");
    assert_eq!(second.chat_messages, 0, "Chat's files are unchanged");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rewritten_part_is_unpacked_and_read_again() {
    let work = tempfile::tempdir().unwrap();
    let parts = work.path().join("export");
    std::fs::create_dir(&parts).unwrap();
    pack_fixture(&parts);
    fetch_from(work.path(), &parts, SyncFlags::all()).await;

    // The same export, with Chat and Maps moved into the .tgz.
    std::fs::remove_dir_all(&parts).unwrap();
    std::fs::create_dir(&parts).unwrap();
    let gz = flate2::write::GzEncoder::new(
        std::fs::File::create(parts.join("takeout-23640301T090000Z-1-001.tgz")).unwrap(),
        flate2::Compression::fast(),
    );
    let mut tar = tar::Builder::new(gz);
    for (rel, path) in fixture_entries() {
        tar.append_path_with_name(path, rel).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();

    let again = fetch_from(work.path(), &parts, SyncFlags::all()).await;
    assert!(again.unpacked > 0, "{again:?}");
    assert_eq!(again.removed, 0, "the same files hold the same records");
    assert_eq!(
        again.chat_messages, 0,
        "an unchanged file is not read again"
    );
}

/// A Chat attachment's ref was its export name and a Gemini one's its
/// file name, which another group's or a later export's file can share,
/// and a Maps photo's media hash sat on the photo's row, which no key
/// names. Rung 6 keys the first two by owner and name, moving each row
/// id with its sidecar and problem rows, and moves the Maps hash to its
/// own edge, sidecar and all.
#[tokio::test(flavor = "multi_thread")]
async fn rung_6_keys_attachments_by_owner_and_maps_media_by_file() {
    let work = tempfile::tempdir().unwrap();
    let db_path = work.path().join("gt.doltlite_db");
    let (h1, h2, h3) = ("1".repeat(64), "2".repeat(64), "3".repeat(64));
    {
        let pool = datalib_etl::doltlite_raw::open(
            &db_path,
            &[
                "CREATE TABLE chat_attachments( id TEXT PRIMARY KEY, message_id TEXT NOT NULL, \
                 export_name TEXT NOT NULL, blake3 TEXT NULL, \
                 CHECK(blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX chat_attachments_by_export_name ON chat_attachments(export_name, blake3)",
                "CREATE TABLE gemini_attachments( id TEXT PRIMARY KEY, activity_id TEXT NOT NULL, \
                 filename TEXT NOT NULL, blake3 TEXT NULL, \
                 CHECK(blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX gemini_attachments_by_filename ON gemini_attachments(filename, blake3)",
                "CREATE TABLE maps_photos( id TEXT PRIMARY KEY, payload TEXT NULL, \
                 occurred_at TEXT NULL, blake3 TEXT NULL)",
                &datalib_etl::doltlite_raw::bookkeeping_ddl_for("chat_attachments"),
                &datalib_etl::doltlite_raw::bookkeeping_ddl_for("maps_photos"),
            ],
        )
        .await
        .unwrap();
        for (sql, binds) in [
            (
                test_sql!(
                    "INSERT INTO chat_attachments VALUES ('G/M1#bridge.png', 'G/M1', 'bridge.png', ?)"
                ),
                vec![h1.clone()],
            ),
            (
                test_sql!(
                    "INSERT INTO chat_attachments_bookkeeping (id, attempt_count) \
                     VALUES ('G/M1#bridge.png', 2)"
                ),
                vec![],
            ),
            (
                test_sql!(
                    "INSERT INTO problems (problem_uuid, source_id, severity, \
                     reason, scope_kind, scope_key, sample, first_seen_at_utc, changed_at_utc) \
                     VALUES ('p1', 'gt', 'warning', 'not_found', 'entity', \
                     'chat_attachments:G/M1#bridge.png', 'bridge.png', '2026', '2026')"
                ),
                vec![],
            ),
            (
                test_sql!("INSERT INTO gemini_attachments VALUES ('A1#image.png', 'A1', 'image.png', ?)"),
                vec![h2.clone()],
            ),
            (
                test_sql!("INSERT INTO maps_photos VALUES ('tenfwd.jpg', '{}', NULL, ?)"),
                vec![h3.clone()],
            ),
            (
                test_sql!(
                    "INSERT INTO maps_photos_bookkeeping (id, fetched_at_utc, attempt_count) \
                     VALUES ('tenfwd.jpg', '2026-11-30T10:00:00Z', 1)"
                ),
                vec![],
            ),
            (
                test_sql!("UPDATE _datalib_meta SET value = '5' WHERE key = 'schema_version'"),
                vec![],
            ),
            (
                test_sql!(
                    "UPDATE _datalib_meta SET value = '3' WHERE key = 'shared_schema_version'"
                ),
                vec![],
            ),
        ] {
            let mut q = sql.query();
            for b in binds {
                q = q.bind(b);
            }
            q.execute(&pool).await.unwrap();
        }
        datalib_etl::doltlite_raw::commit_run(&pool, "rung 5's rows")
            .await
            .unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&db_path).await.expect("rung 6 carries it");
    let strings = |sql: Sql| {
        let pool = db.pool().clone();
        async move { sql.query_scalar::<String>().fetch_all(&pool).await.unwrap() }
    };
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || name || '|' || blake3 FROM chat_attachments"
        ))
        .await,
        [format!("G/M1#G/M1/bridge.png|G/M1/bridge.png|{h1}")]
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || attempt_count FROM chat_attachments_bookkeeping"
        ))
        .await,
        ["G/M1#G/M1/bridge.png|2"]
    );
    assert_eq!(
        strings(test_sql!("SELECT scope_key FROM problems")).await,
        ["chat_attachments:G/M1#G/M1/bridge.png"]
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || name || '|' || blake3 FROM gemini_attachments"
        ))
        .await,
        [format!("A1#A1/image.png|A1/image.png|{h2}")]
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || owner_id || '|' || name || '|' || blake3 FROM maps_photo_files"
        ))
        .await,
        [format!("tenfwd.jpg#tenfwd.jpg|tenfwd.jpg|tenfwd.jpg|{h3}")]
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT id || '|' || fetched_at_utc FROM maps_photo_files_bookkeeping"
        ))
        .await,
        ["tenfwd.jpg#tenfwd.jpg|2026-11-30T10:00:00Z"]
    );
    assert_eq!(
        strings(test_sql!(
            "SELECT c.name FROM pragma_table_info('maps_photos') c ORDER BY c.cid"
        ))
        .await,
        ["id", "payload", "occurred_at"],
        "the hash is the edge's alone"
    );
    db.close().await;
}
