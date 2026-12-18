//! The TNG notes folder scanned into a real raw store, committed, and read
//! back by the render: what the scan keeps and skips, what it makes of a
//! symbolic link, what a second scan of an unchanged folder costs, and
//! which notes an edit, a move and a delete make the next render look at.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use datalib_etl::doltlite_raw::{commit_run, head_commit};
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_markdown::ingest::{self, RawDb};
use datalib_etl_markdown_render::render::{self, headings, note};
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::section::join;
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

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        // Bazel's runfiles are symlinks; copying through them gives a tree
        // the test can edit.
        if std::fs::metadata(entry.path()).unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), &dest).unwrap();
        }
    }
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

fn ids(loaded: &render::Loaded) -> Vec<&str> {
    loaded.notes.iter().map(|n| n.id.as_str()).collect()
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

    let loaded = render::load(&h.raw_dir, SOURCE, RawRange::cold())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ids(&loaded),
        [
            "Bridge/Away teams/Roster.markdown",
            "Bridge/Warp core.md",
            "Captain's log.md",
            "Crew/Data/Spot.md",
            "Ready room/Captain's log.md",
            "Sickbay/Medical log.md",
        ]
    );
    let medical = &loaded.notes[5];
    assert!(medical.text.contains("38\u{FFFD}C"), "{}", medical.text);
    let problems = h.query(test_sql!("SELECT scope_key FROM problems")).await;
    assert_eq!(
        problems,
        ["ingested_files:markdown/files:Sickbay/Medical log.md"]
    );

    let (_, root) = loaded.scan.clone().unwrap();
    let log = note::render_note(SOURCE, &loaded.notes[2], Some(&root), &loaded.vault);
    let page = log.markdown();
    assert!(page.contains("source_path: \"Captain's log.md\""), "{page}");
    assert!(page.contains("```yaml\ntags: [log, enterprise]"), "{page}");
    // Its properties say `created: 2364-04-13`, after its file was copied
    // here: a document is created no later than it is modified.
    assert_eq!(log.rows[0].created_at, None);
    let created: Vec<_> = log
        .problems
        .iter()
        .filter(|p| p.field.as_deref() == Some("created"))
        .map(|p| p.sample.as_str())
        .collect();
    assert!(
        created.len() == 1 && created[0].starts_with("`created: 2364-04-13` is after"),
        "{:?}",
        log.problems
    );
    assert!(
        page.contains("Our destination is planet [[Deneb IV]]"),
        "{page}"
    );
    // A link to nothing the folder holds is left as written; an embed of
    // an image it holds shows the image from the blob store.
    assert!(
        page.contains("![earth_from_orbit.jpg](</data/")
            && page.contains("/ref/markdown_attachments/Attachments%2Fearth_from_orbit.jpg>)"),
        "{page}"
    );
}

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

    let loaded = render::load(&h.raw_dir, SOURCE, RawRange::cold())
        .await
        .unwrap()
        .unwrap();
    let note = |id: &str| loaded.notes.iter().find(|n| n.id == id);
    assert_eq!(
        note("Ready room/Captain's log.md").map(|n| &n.text),
        note("Captain's log.md").map(|n| &n.text)
    );
    assert!(
        !ids(&loaded)
            .iter()
            .any(|id| id.starts_with("Crew/Data/Bridge/")),
        "{:?}",
        ids(&loaded)
    );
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

/// An edit renders that note again, a move renders the new path and
/// removes the old, a delete removes the note; nothing else is looked at.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_a_move_and_a_delete_render_only_those_notes() {
    let h = Harness::new();
    h.scan().await;
    let cursor = h.head().await.unwrap();

    h.write("Bridge/Warp core.md", "# Warp core\n\nEjected. Again.\n");
    std::fs::rename(
        h.root.join("Crew/Data/Spot.md"),
        h.root.join("Bridge/Spot.md"),
    )
    .unwrap();
    std::fs::remove_file(h.root.join("Bridge/Away teams/Roster.markdown")).unwrap();
    let s = h.scan().await;
    assert_eq!((s.added, s.changed, s.removed), (1, 1, 2), "{s:?}");

    // The driver found nothing stale of its own: what renders is what the
    // diff since the cursor names.
    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&cursor),
        pin: None,
        stale: Some(&stale),
    };
    let loaded = render::load(&h.raw_dir, SOURCE, range)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ids(&loaded), ["Bridge/Spot.md", "Bridge/Warp core.md"]);
    assert_eq!(
        loaded.gone,
        ["Bridge/Away teams/Roster.markdown", "Crew/Data/Spot.md"]
    );
    assert!(loaded.notes[1].text.contains("Ejected"));
}

/// A file that comes or goes renders again every note that may link to
/// it by name: a note named `Deneb IV` makes `[[Deneb IV]]` in the
/// captain's log (and the link to it in the ready room) a link, and a
/// deleted picture renders the note that showed it. A picture with new
/// bytes renders the notes that name it too, since a note carries each
/// picture it shows by its bytes' BLAKE3.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_or_goes_renders_the_notes_that_name_it() {
    let h = Harness::new();
    h.scan().await;
    let cursor = h.head().await.unwrap();

    std::fs::create_dir_all(h.root.join("Planets")).unwrap();
    h.write("Planets/Deneb IV.md", "# Deneb IV\n\nFarpoint Station.\n");
    std::fs::remove_file(h.root.join("Attachments/warp_core.webp")).unwrap();
    std::fs::write(h.root.join("Attachments/spot.png"), b"a new picture").unwrap();
    h.scan().await;

    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&cursor),
        pin: None,
        stale: Some(&stale),
    };
    let loaded = render::load(&h.raw_dir, SOURCE, range)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ids(&loaded),
        [
            "Bridge/Away teams/Roster.markdown",
            "Bridge/Warp core.md",
            "Captain's log.md",
            "Crew/Data/Spot.md",
            "Planets/Deneb IV.md",
            "Ready room/Captain's log.md",
        ]
    );
    let log = loaded
        .notes
        .iter()
        .find(|n| n.id == "Captain's log.md")
        .unwrap();
    let page = join(&note::render_note(SOURCE, log, None, &loaded.vault).sections);
    assert!(page.contains("planet [Deneb IV](<datalib:node/"), "{page}");

    let spot = loaded
        .notes
        .iter()
        .find(|n| n.id == "Crew/Data/Spot.md")
        .unwrap();
    let carried = note::render_note(SOURCE, spot, None, &loaded.vault).images;
    let new_picture = blake3::hash(b"a new picture").to_hex().to_string();
    assert_eq!(
        carried
            .iter()
            .map(|i| i.blake3.as_str())
            .collect::<Vec<_>>(),
        [new_picture.as_str()]
    );
}

/// A note whose ids change renders again every note that may link to it:
/// a link to `Warp core` and its `Diagnostics` now names the ids the
/// note gives. A note that gives an `id:` another note before it gives
/// is known by its path, and becomes known by the id once that note
/// stops giving it, so it renders again too.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_whose_ids_change_renders_the_notes_that_link_to_it() {
    let h = Harness::new();
    let core = "Bridge/Warp core.md";
    let spot = "Crew/Data/Spot.md";
    let with_id = |text: &str| format!("---\nid: warp-core\n---\n{text}");
    let spot_text = std::fs::read_to_string(h.root.join(spot)).unwrap();
    h.write(spot, &with_id(&spot_text));
    h.scan().await;
    let cursor = h.head().await.unwrap();

    let core_text = std::fs::read_to_string(h.root.join(core)).unwrap();
    h.write(
        core,
        &with_id(&core_text.replace("## Diagnostics", "## Diagnostics {#diag}")),
    );
    h.scan().await;
    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&cursor),
        pin: None,
        stale: Some(&stale),
    };
    let loaded = render::load(&h.raw_dir, SOURCE, range)
        .await
        .unwrap()
        .unwrap();
    let rendered = ids(&loaded);
    for path in [core, "Captain's log.md", spot] {
        assert!(rendered.contains(&path), "{path} in {rendered:?}");
    }
    let log = loaded
        .notes
        .iter()
        .find(|n| n.id == "Captain's log.md")
        .unwrap();
    let page = join(&note::render_note(SOURCE, log, None, &loaded.vault).sections);
    let by_id = headings::NoteKey::Id("warp-core");
    let diag = headings::section_id(SOURCE, by_id, headings::HeadingKey::Id("diag")).uuid;
    assert!(page.contains(&format!("(<datalib:node/{diag}>)")), "{page}");
    let core_uuid = note::note_id(SOURCE, by_id).uuid;
    assert!(
        page.contains(&format!("(<datalib:node/{core_uuid}>)")),
        "{page}"
    );

    let cursor = h.head().await.unwrap();
    h.write(core, &core_text);
    h.scan().await;
    let range = RawRange {
        cursor: Some(&cursor),
        pin: None,
        stale: Some(&stale),
    };
    let loaded = render::load(&h.raw_dir, SOURCE, range)
        .await
        .unwrap()
        .unwrap();
    assert!(ids(&loaded).contains(&spot), "{:?}", ids(&loaded));
    assert_eq!(loaded.vault.note_key(spot), by_id);
}
