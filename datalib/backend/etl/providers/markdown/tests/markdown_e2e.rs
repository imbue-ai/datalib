//! The TNG notes folder scanned into a real raw store, committed, and read
//! back by the render: what the scan keeps and skips, what it makes of a
//! symbolic link, what a second scan of an unchanged folder costs, and
//! what an edit, a move and a delete make of its nodes.

use datalib_etl_test_support::copy_tree;
use std::collections::BTreeSet;
use std::path::PathBuf;

use datalib_etl::doltlite_raw::{commit_run, head_commit};
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_markdown::ingest::{self, RawDb};
use datalib_etl_markdown_config::WhenDeletedUpstream;
use datalib_etl_markdown_render::{headings::NoteKey, note::note_id, organize::Markdown};
use datalib_etl_organize_replay::{rendered, Followed};
use datalib_sql::{test_sql, Sql};

const SOURCE: &str = "notes";
const NOW: &str = "2364-04-13T08:45:00-07:00";

fn fixture_dir() -> PathBuf {
    let rel = std::env::var("MARKDOWN_FIXTURE_DIR").expect("set by the build");
    let p = PathBuf::from(&rel);
    assert!(p.is_dir(), "fixture dir not found: {rel}");
    p
}

/// The vault's symbolic links, link → target as `ln -s` writes it. Bazel
/// hands a test every file as a link of its own and follows a link to a
/// folder, so the fixture lists them and the copy makes them.
fn fixture_links() -> serde_json::Map<String, serde_json::Value> {
    let rel = std::env::var("MARKDOWN_FIXTURE_LINKS").expect("set by the build");
    let text = std::fs::read_to_string(&rel).unwrap();
    serde_json::from_str(&text).unwrap()
}

struct Harness {
    _tmp: tempfile::TempDir,
    raw_dir: PathBuf,
    root: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let raw_dir = tmp.path().join("raw");
        let root = tmp.path().join("vault");
        std::fs::create_dir_all(&raw_dir).unwrap();
        copy_tree(&fixture_dir(), &root);
        for (link, target) in fixture_links() {
            let link = root.join(link);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(target.as_str().unwrap(), &link).unwrap();
        }
        Self {
            _tmp: tmp,
            raw_dir,
            root,
        }
    }

    async fn scan(&self) -> ingest::FetchSummary {
        self.scan_where(WhenDeletedUpstream::DeleteLocalCopy).await
    }

    async fn scan_where(&self, when: WhenDeletedUpstream) -> ingest::FetchSummary {
        let db = RawDb::open(&ingest::db_path_for(&self.raw_dir))
            .await
            .unwrap();
        let cache = FingerprintCache::open(&self.raw_dir.join("fingerprints.sqlite"))
            .await
            .unwrap();
        let config: datalib_etl_markdown_config::MarkdownConfig =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let summary = ingest::fetch(ingest::FetchOptions {
            db: db.clone(),
            source_id: SOURCE.into(),
            root: self.root.clone(),
            ignore: config.scan_ignores(),
            max_bytes: config.max_bytes,
            when_deleted: when,
            cache: cache.clone(),
            now: NOW.into(),
            progress: datalib_etl::progress::Progress::noop(),
        })
        .await
        .unwrap();
        commit_run(db.pool(), "test: markdown scan").await.unwrap();
        cache.pool().close().await;
        db.close().await;
        summary
    }

    async fn head(&self) -> Option<String> {
        let db = RawDb::open(&ingest::db_path_for(&self.raw_dir))
            .await
            .unwrap();
        let head = head_commit(db.pool()).await.unwrap();
        db.close().await;
        head
    }

    /// The tables changed since `before`.
    async fn changed_since(&self, before: &str) -> Vec<String> {
        let db = RawDb::open(&ingest::db_path_for(&self.raw_dir))
            .await
            .unwrap();
        let after = head_commit(db.pool()).await.unwrap().unwrap();
        let changed = datalib_etl::doltlite_raw::tables_changed(db.pool(), before, &after)
            .await
            .unwrap();
        db.close().await;
        changed
    }

    /// How many blobs the blob store beside the raw store holds.
    async fn blobs(&self) -> i64 {
        let db = RawDb::open(&ingest::db_path_for(&self.raw_dir))
            .await
            .unwrap();
        let n = test_sql!("SELECT count(*) FROM cas_objects")
            .query_scalar()
            .fetch_one(db.cas().pool())
            .await
            .unwrap();
        db.close().await;
        n
    }

    async fn query(&self, sql: Sql) -> Vec<String> {
        let db = RawDb::open(&ingest::db_path_for(&self.raw_dir))
            .await
            .unwrap();
        let out = sql.query_scalar().fetch_all(db.pool()).await.unwrap();
        db.close().await;
        out
    }

    fn write(&self, rel: &str, text: &str) {
        std::fs::write(self.root.join(rel), text).unwrap();
    }
}

fn source() -> Markdown {
    Markdown {
        source_id: SOURCE.into(),
        files_in: "notes/ingest".into(),
    }
}

/// Every note, as `Note <title> < <folder>`.
fn notes(nodes: BTreeSet<String>) -> Vec<String> {
    let is_note = |n: &String| n.starts_with("Note ");
    nodes.into_iter().filter(is_note).collect()
}

/// Every markdown file is one note under its path, and every image is
/// kept in the blob store under its path; hidden folders and other files
/// are left alone; a file that is not UTF-8 is kept, and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_stores_each_note_under_its_path() {
    let h = Harness::new();
    let s = h.scan().await;
    assert_eq!(
        (s.files_seen, s.added, s.images, s.errors),
        (10, 10, 4, 0),
        "{s:?}"
    );
    let images = h
        .query(test_sql!(
            "SELECT name || ' ' || blake3 FROM markdown_attachments ORDER BY name"
        ))
        .await;
    let paths: Vec<&str> = images
        .iter()
        .map(|i| i.split(' ').next().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "Attachments/cat.png",
            "Attachments/earth_from_orbit.jpg",
            "Attachments/spot.png",
            "Attachments/warp_core.webp",
        ]
    );
    // `cat.png` is a link to `spot.png`: two paths, one copy of the bytes.
    assert_eq!(images[0].split(' ').nth(1), images[2].split(' ').nth(1));
    assert_eq!(h.blobs().await, 3);

    let paths = test_sql!("SELECT id FROM markdown_files ORDER BY id");
    assert_eq!(
        h.query(paths).await,
        [
            "Bridge/Away teams/Roster.markdown",
            "Bridge/Warp core.md",
            LOG,
            "Crew/Data/Spot.md",
            "Ready room/Captain's log.md",
            "Sickbay/Medical log.md",
        ]
    );
    let medical = h
        .query(test_sql!(
            "SELECT text FROM markdown_files WHERE id = 'Sickbay/Medical log.md'"
        ))
        .await;
    assert!(medical[0].contains("38\u{FFFD}C"), "{medical:?}");
    let problems = h.query(test_sql!("SELECT scope_key FROM problems")).await;
    assert_eq!(
        problems,
        ["ingested_files:markdown/files:Sickbay/Medical log.md"]
    );

    let made = rendered(&source(), &h.raw_dir).await.unwrap();
    let log = made.node("Note", LOG);
    // Its properties say `created: 2364-04-13`, centuries after the file
    // was copied here, and that is its date: the mtime is the copy's.
    assert_eq!(log.created_at.as_deref(), Some("2364-04-13T00:00:00Z"));
    let page = &made.pages[&log.uuid];
    for says in [
        "source_path: \"Captain's log.md\"",
        "```yaml\ntags: [log, enterprise]",
        // A link to nothing the folder holds is left as written; an embed of
        // an image it holds shows the image from the blob store.
        "Our destination is planet [[Deneb IV]]",
        "![earth_from_orbit.jpg](</data/notes/ingest/ref/markdown_attachments/Attachments%2Fearth_from_orbit.jpg>)",
    ] {
        assert!(page.contains(says), "no {says:?} in {page}");
    }
}

const LOG: &str = "Captain's log.md";

/// A link to a note is that note, read again under the link's path; a
/// link to a folder is not followed, so nothing under `Crew/Data/Bridge/`
/// is read; a link to a picture is the picture under the link's path.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_to_a_note_is_a_second_note_and_a_link_to_a_folder_is_not_followed() {
    let h = Harness::new();
    for link in [
        "Ready room/Captain's log.md",
        "Crew/Data/Bridge",
        "Attachments/cat.png",
    ] {
        let meta = std::fs::symlink_metadata(h.root.join(link)).unwrap();
        assert!(meta.file_type().is_symlink(), "{link} is not a link");
    }
    assert!(h.root.join("Crew/Data/Bridge/Warp core.md").is_file());
    h.scan().await;

    assert_eq!(
        h.query(test_sql!(
            "SELECT DISTINCT text FROM markdown_files WHERE id LIKE '%Captain''s log.md'"
        ))
        .await
        .len(),
        1
    );
    let followed = h
        .query(test_sql!(
            "SELECT id FROM markdown_files WHERE id LIKE 'Crew/Data/Bridge/%'"
        ))
        .await;
    assert!(followed.is_empty(), "{followed:?}");
}

/// A note moved out from under a link leaves the link pointing nowhere.
/// The scan says so, stores the note at its new path, and deletes nothing,
/// since it could not read the whole folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_left_pointing_nowhere_is_reported_and_deletes_nothing() {
    let h = Harness::new();
    h.scan().await;
    std::fs::rename(
        h.root.join("Captain's log.md"),
        h.root.join("Bridge/Captain's log.md"),
    )
    .unwrap();
    let s = h.scan().await;
    assert_eq!((s.added, s.removed, s.errors), (1, 0, 1), "{s:?}");
    let problems = h
        .query(test_sql!(
            "SELECT scope_key FROM problems ORDER BY scope_key"
        ))
        .await;
    assert!(
        problems.iter().any(|p| p == "listing:files"),
        "{problems:?}"
    );
}

/// An unchanged folder costs a stat per file and commits nothing but
/// the scan's own `sync_runs` row.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_scan_of_an_unchanged_folder_commits_only_its_run() {
    let h = Harness::new();
    h.scan().await;
    let before = h.head().await.unwrap();
    let s = h.scan().await;
    assert_eq!(
        (s.added, s.changed, s.removed, s.unchanged),
        (0, 0, 0, 10),
        "{s:?}"
    );
    assert_eq!(h.changed_since(&before).await, ["sync_runs"]);
}

/// An image that is gone takes its row with it; its bytes stay in the
/// blob store, as every blob does.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_image_leaves_the_store() {
    let h = Harness::new();
    h.scan().await;
    std::fs::remove_file(h.root.join("Attachments/warp_core.webp")).unwrap();
    let s = h.scan().await;
    assert_eq!((s.removed, s.errors), (1, 0), "{s:?}");
    let left = h
        .query(test_sql!(
            "SELECT name FROM markdown_attachments WHERE name = 'Attachments/warp_core.webp'"
        ))
        .await;
    assert!(left.is_empty(), "{left:?}");
}

/// A move is a new note and the old one gone, and what a link names moves
/// with it: a note that comes makes the link to its name one.
#[tokio::test(flavor = "multi_thread")]
async fn the_nodes_follow_an_edit_a_move_and_a_delete() {
    let h = Harness::new();
    h.scan().await;
    let made = Followed::new(source(), &h.raw_dir);
    assert_eq!(
        notes(made.catch_up().await),
        [
            "Note Captain's log",
            "Note Captain's log < Ready room",
            "Note Medical log < Sickbay",
            "Note Roster < Away teams",
            "Note Spot < Data",
            "Note Warp core < Bridge",
        ]
    );
    let page = |path| made.page(&note_id(SOURCE, NoteKey::Path(path)).uuid);

    std::fs::create_dir_all(h.root.join("Planets")).unwrap();
    h.write("Planets/Deneb IV.md", "# Deneb IV\n\nFarpoint Station.\n");
    h.write("Bridge/Warp core.md", "# Warp core\n\nEjected. Again.\n");
    std::fs::rename(
        h.root.join("Crew/Data/Spot.md"),
        h.root.join("Bridge/Spot.md"),
    )
    .unwrap();
    std::fs::remove_file(h.root.join("Bridge/Away teams/Roster.markdown")).unwrap();
    let s = h.scan().await;
    assert_eq!((s.added, s.changed, s.removed), (2, 1, 2), "{s:?}");
    assert_eq!(
        notes(made.catch_up().await),
        [
            "Note Captain's log",
            "Note Captain's log < Ready room",
            "Note Deneb IV < Planets",
            "Note Medical log < Sickbay",
            "Note Spot < Bridge",
            "Note Warp core < Bridge",
        ]
    );
    assert!(page("Bridge/Warp core.md").contains("Ejected"));
    for log in [LOG, "Ready room/Captain's log.md"] {
        let page = page(log);
        assert!(page.contains("planet [Deneb IV](<datalib:node/"), "{page}");
    }
}

/// A note whose file is gone stays, marked, when the person asked for that,
/// and goes when they ask for it no longer. One that only moved is not a
/// deleted one, and neither is one that is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_note_is_marked_or_gone_as_the_config_says() {
    use WhenDeletedUpstream::{DeleteLocalCopy, KeepLocalCopy};
    let h = Harness::new();
    h.scan_where(KeepLocalCopy).await;
    let made = Followed::new(source(), &h.raw_dir);
    let marked = || async {
        made.catch_up().await;
        made.read(test_sql!(
            "SELECT name FROM datalib_nodes WHERE is_document = 1
                AND deleted_upstream_at_utc = '2364-04-13T15:45:00.000000+00:00'"
        ))
        .await
    };
    assert!(marked().await.is_empty());

    let roster = h.root.join("Bridge/Away teams/Roster.markdown");
    let text = std::fs::read_to_string(&roster).unwrap();
    std::fs::remove_file(&roster).unwrap();
    std::fs::remove_file(h.root.join("Attachments/warp_core.webp")).unwrap();
    std::fs::rename(
        h.root.join("Crew/Data/Spot.md"),
        h.root.join("Bridge/Spot.md"),
    )
    .unwrap();
    let s = h.scan_where(KeepLocalCopy).await;
    assert_eq!((s.added, s.removed, s.kept_deleted), (1, 1, 2), "{s:?}");
    assert_eq!(marked().await, ["Roster"]);
    let page = made.page(&note_id(SOURCE, NoteKey::Path("Bridge/Away teams/Roster.markdown")).uuid);
    assert!(page.contains("was deleted from its folder"), "{page}");
    let kept = test_sql!("SELECT name FROM markdown_attachments WHERE name LIKE '%.webp'");
    assert_eq!(h.query(kept).await, ["Attachments/warp_core.webp"]);

    let before = h.head().await.unwrap();
    let s = h.scan_where(KeepLocalCopy).await;
    assert_eq!((s.removed, s.kept_deleted), (0, 2), "{s:?}");
    assert_eq!(h.changed_since(&before).await, ["sync_runs"]);

    std::fs::write(&roster, text).unwrap();
    h.scan_where(KeepLocalCopy).await;
    assert!(marked().await.is_empty(), "it is back");

    std::fs::remove_file(&roster).unwrap();
    h.scan_where(KeepLocalCopy).await;
    assert_eq!(marked().await, ["Roster"]);
    let s = h.scan_where(DeleteLocalCopy).await;
    assert_eq!((s.removed, s.kept_deleted), (2, 0), "{s:?}");
    assert!(marked().await.is_empty());
    assert!(!notes(made.catch_up().await).contains(&"Note Roster < Away teams".to_string()));
}
