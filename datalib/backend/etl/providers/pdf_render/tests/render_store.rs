//! Whatever order the rows of a folder of PDFs come, change and go in, the
//! nodes are the ones a run from nothing makes: `World` checks that after
//! each change.

use std::path::{Path, PathBuf};

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl_organize_replay::World;
use datalib_etl_pdf::ingest::schema_raw::full_ddl;
use datalib_etl_pdf_render::{ids, organize::Pdf};

const LOG: &str = "PDF Document Captain's Log";

/// A folder with one PDF in it, `log.pdf`, whose rows a test writes.
struct Ship {
    world: World<Pdf>,
    dir: tempfile::TempDir,
    blake3: String,
}

impl Ship {
    async fn new() -> Self {
        let source = Pdf {
            source_id: "tng".into(),
        };
        let fixtures = std::env::var("PDF_FIXTURE_DIR").expect("the build sets it");
        let bytes = std::fs::read(Path::new(&fixtures).join("captains_log.pdf")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for deck in ["bridge", "sickbay"] {
            let copy = dir.path().join(deck).join("logs/2364");
            std::fs::create_dir_all(&copy).unwrap();
            std::fs::write(copy.join("log.pdf"), &bytes).unwrap();
            std::fs::write(dir.path().join(deck).join("logs/log.pdf"), &bytes).unwrap();
        }
        Ship {
            world: World::new(source, &full_ddl()).await,
            dir,
            blake3: blake3_hex(&bytes),
        }
    }

    fn file(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    /// The scan ran in the folder `deck`.
    fn scanned(&self, deck: &str) -> String {
        let root = self.file(deck);
        let root = root.display();
        format!("INSERT OR REPLACE INTO pdf_scan_meta (id, root) VALUES ('tng', '{root}')")
    }

    fn path(&self, path: &str) -> String {
        let blake3 = &self.blake3;
        format!("INSERT INTO pdf_paths (id, blake3) VALUES ('{path}', '{blake3}')")
    }

    fn document(&self, garbled: u8, unread_pages: u8) -> String {
        let blake3 = &self.blake3;
        format!(
            "INSERT OR REPLACE INTO pdf_documents (blake3, size_bytes, page_count, pdf_type, \
             confidence, needs_ocr, ocr_page_count, has_encoding_issues, title) \
             VALUES ('{blake3}', 1, 1, 'text_based', 1.0, 0, {unread_pages}, {garbled}, \
             'Captain''s Log')"
        )
    }

    fn page(&self) -> String {
        self.world
            .page(&ids::document("tng", &self.blake3, None).uuid)
    }
}

/// A copy that comes or goes moves the document, files it and changes how
/// many it says there are.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_follows_the_paths_that_hold_it() {
    let ship = Ship::new().await;
    let made = ship
        .world
        .after(&[&ship.document(0, 0), &ship.scanned("bridge")])
        .await;
    assert!(made.is_empty(), "no path names it: {made:?}");

    let made = ship.world.after(&[&ship.path("logs/log.pdf")]).await;
    assert!(made.contains(&format!("{LOG} < logs")), "{made:?}");
    assert!(ship.page().contains("log.pdf"), "{}", ship.page());
    assert!(!ship.page().contains("copies:"), "{}", ship.page());

    let made = ship.world.after(&[&ship.path("logs/2364/log.pdf")]).await;
    assert!(made.contains(&format!("{LOG} < 2364")), "{made:?}");
    assert!(made.contains("Captain's Log @ logs"), "{made:?}");
    assert!(ship.page().contains("copies: 2"), "{}", ship.page());

    let gone = "DELETE FROM pdf_paths WHERE id = 'logs/2364/log.pdf'";
    let made = ship.world.after(&[gone]).await;
    assert!(made.contains(&format!("{LOG} < logs")), "{made:?}");
    assert!(!made.iter().any(|n| n.contains("2364")), "{made:?}");

    let made = ship.world.after(&["DELETE FROM pdf_paths"]).await;
    assert!(made.is_empty(), "{made:?}");
}

/// A garbled page or a document of scans would be searched for what it does
/// not say, so neither has a page; its folder is there all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_with_no_text_to_read_is_only_its_folder() {
    let ship = Ship::new().await;
    let rows = [
        ship.path("logs/log.pdf"),
        ship.scanned("bridge"),
        ship.document(0, 0),
    ];
    let made = ship.world.after(&rows.each_ref().map(String::as_str)).await;
    assert_eq!(made.len(), 3, "a folder, a document and a page: {made:?}");
    for unread in [ship.document(1, 0), ship.document(0, 1)] {
        let made = ship.world.after(&[&unread]).await;
        assert_eq!(made, ["Folder logs".to_string()].into());
    }
}

/// Where the folder is comes from the scan, and what the file holds is
/// checked against the document's own hash.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_holds_something_else_is_a_page_saying_so() {
    let ship = Ship::new().await;
    std::fs::write(ship.file("bridge/logs/log.pdf"), "a tribble").unwrap();
    let rows = [
        ship.path("logs/log.pdf"),
        ship.scanned("bridge"),
        ship.document(0, 0),
    ];
    ship.world.after(&rows.each_ref().map(String::as_str)).await;
    assert!(ship.page().contains("This file has changed"));
    assert_eq!(ship.world.problems().await.len(), 1);

    let made = ship.world.after(&[&ship.scanned("sickbay")]).await;
    assert!(!ship.page().contains("This file has changed"));
    assert_eq!(made.len(), 3, "{made:?}");
    assert!(ship.world.problems().await.is_empty());
}
