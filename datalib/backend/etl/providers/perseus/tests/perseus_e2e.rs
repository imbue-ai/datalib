//! The tiny TEI fixture, two editions of two books of two chapters: read
//! from a folder, and as an earlier build left it in the step's own, into
//! the raw store, and from there to nodes and pages.

use std::path::{Path, PathBuf};

use datalib_etl::doltlite_raw::open_reader;
use datalib_etl::progress::Progress;
use datalib_etl::raw_layout::entities_db;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_organize::Limits;
use datalib_etl_organize_replay::{organize, rendered, Rendered};
use datalib_etl_perseus::ingest::{folder, FetchSummary, RawDb};
use datalib_etl_perseus::processor;
use datalib_etl_perseus_render::ids;
use datalib_etl_perseus_render::organize::Perseus;

const GRC: &str = "perseus-grc2";
const ENG: &str = "1st1K-eng1";
const GRC_FILE: &str = "tlg0003.tlg001.perseus-grc2.xml";

fn fixture_dir() -> PathBuf {
    PathBuf::from(std::env::var("PERSEUS_FIXTURE_DIR").expect("set by the build"))
}

fn copy_fixture(to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(fixture_dir()).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

async fn organized(raw_dir: &Path) -> Rendered {
    let source = Perseus::new("perseus".into(), &[]);
    rendered(&source, raw_dir).await.unwrap()
}

async fn read_folder(raw_dir: &Path, root: &Path) -> FetchSummary {
    let db = RawDb::open(&entities_db(raw_dir)).await.unwrap();
    let cache = raw_dir.join("fingerprints.sqlite");
    let summary = folder::fetch(folder::FolderOptions {
        db: db.clone(),
        root: root.to_path_buf(),
        cache: FingerprintCache::open(&cache).await.unwrap(),
        now: "2369-04-15T09:00:00+00:00".into(),
        progress: Progress::noop(),
    });
    let summary = summary.await.unwrap();
    let committed = datalib_etl::doltlite_raw::commit_run(db.pool(), "read").await;
    committed.unwrap();
    db.close().await;
    summary
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_of_editions_is_read_as_books_chapters_and_sections() {
    let tmp = tempfile::tempdir().unwrap();
    let (raw, root) = (tmp.path().join("raw"), tmp.path().join("greek"));
    copy_fixture(&root);
    std::fs::create_dir_all(root.join("older")).unwrap();
    std::fs::copy(root.join(GRC_FILE), root.join("older").join(GRC_FILE)).unwrap();
    std::fs::create_dir_all(&raw).unwrap();
    assert_eq!(read_folder(&raw, &root).await.fetched, 2);

    let made = organized(&raw).await;
    let count = |kind| made.nodes.iter().filter(|n| n.kind == kind).count();
    let kinds = ["Work", "Edition", "Book", "Chapter", "Section"];
    assert_eq!(kinds.map(count), [1, 2, 2, 8, 9]);
    assert_eq!(made.pages.len(), 10);

    let page = |b, c, e| &made.pages[&ids::chapter("perseus", b, c, e).uuid];
    let greek = page("1", "1", GRC);
    assert!(greek.contains("### 1.1.1"), "{greek}");
    assert!(greek.contains("Θουκυδίδης Ἀθηναῖος ξυνέγραψε."), "{greek}");
    assert!(greek.contains("### 1.1.2"), "{greek}");
    assert!(!greek.contains("<span"), "{greek}");
    let english = page("1", "1", ENG);
    assert!(english.contains("the Athenian wrote"), "{english}");
    // The translation leaves the second section out.
    assert!(!english.contains("### 1.1.2"), "{english}");
    // A chapter of no sections is its first.
    assert!(page("2", "2", GRC).contains("### 2.2.1"));

    let chapter = ids::chapter("perseus", "1", "1", GRC);
    let row = made.node("Chapter", &chapter.natural_key);
    assert_eq!(row.uuid, chapter.uuid);
    assert_eq!(row.source_label, "Perseus");
    assert_eq!(row.name.as_deref(), Some("1.1 grc2"));
    assert_eq!(row.author.as_deref(), Some("Thucydides"));
    assert!(row.preview.contains("Θουκυδίδης"), "{}", row.preview);
    let section = ids::section("perseus", "1", "1", "2", GRC);
    let row = made.node("Section", &section.natural_key);
    assert_eq!(row.document_uuid.as_deref(), Some(chapter.uuid.as_str()));

    // Read again, nothing is; and a file that goes takes its rows.
    assert_eq!(read_folder(&raw, &root).await, FetchSummary::default());
    std::fs::remove_file(root.join(GRC_FILE)).unwrap();
    assert_eq!(read_folder(&raw, &root).await, FetchSummary::default());
    let made = organized(&raw).await;
    let left = made.nodes.iter().filter(|n| n.kind == "Edition");
    assert_eq!(left.count(), 1);
}

/// A root an earlier build made has the files themselves in the step's
/// folder: they are taken into the store and deleted, and the nodes are
/// those of a store that read them anew.
#[tokio::test(flavor = "multi_thread")]
async fn the_files_an_earlier_build_kept_are_taken_into_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new, root) = ("old", "new", "greek");
    let [old, new, root] = [old, new, root].map(|d| tmp.path().join(d));
    copy_fixture(&old);
    std::fs::write(old.join("problems.sqlite"), "").unwrap();
    processor::migrate(&old).await.unwrap();
    let kept = std::fs::read_dir(&old).unwrap();
    let kept = kept.map(|e| e.unwrap().file_name().into_string().unwrap());
    let kept: Vec<String> = kept
        .filter(|name| name.ends_with(".xml") || name == "problems.sqlite")
        .collect();
    assert_eq!(kept, Vec::<String>::new());
    // Again, as each upgrade does, there is nothing to do.
    processor::migrate(&old).await.unwrap();

    copy_fixture(&root);
    std::fs::create_dir_all(&new).unwrap();
    read_folder(&new, &root).await;
    let (old, new) = (organized(&old).await, organized(&new).await);
    assert_eq!(old.pages, new.pages);
    assert_eq!(old.nodes.len(), new.nodes.len());
}

/// The work keeps what it held of a file that no longer reads.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_does_not_read_keeps_its_nodes() {
    let tmp = tempfile::tempdir().unwrap();
    let (raw, root, out) = ("raw", "greek", "out");
    let [raw, root, out] = [raw, root, out].map(|d| tmp.path().join(d));
    copy_fixture(&root);
    std::fs::create_dir_all(&raw).unwrap();
    let source = Perseus::new("perseus".into(), &[]);
    let brought_up = async || {
        read_folder(&raw, &root).await;
        let reader = open_reader(&entities_db(&raw), None).await.unwrap();
        let reader = reader.unwrap();
        let at = reader.pin().commit().to_string();
        reader.close().await;
        let limits = Limits::default();
        organize(&source, &entities_db(&raw), &at, &out, limits).await
    };
    let whole = brought_up().await.unwrap();
    assert_eq!((whole.failed, whole.documents), (0, 10));
    let good = std::fs::read(root.join(GRC_FILE)).unwrap();
    std::fs::write(root.join(GRC_FILE), "<TEI><text><body><div></body>").unwrap();
    let broken = brought_up().await.unwrap();
    assert_eq!((broken.failed, broken.nodes_removed), (1, 0));
    std::fs::write(root.join(GRC_FILE), good).unwrap();
    assert_eq!(brought_up().await.unwrap().failed, 0);
}
