//! A PDF deleted from its folder, scanned and organized for real: kept, it
//! is read from the copy the scan made while it was there.

use datalib_etl::blob_cas::forget;
use datalib_etl::doltlite_raw::{commit_run, db_path_for};
use datalib_etl::progress::Progress;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_files::in_place::Folder;
use datalib_etl_organize_replay::Followed;
use datalib_etl_pdf::ingest::{fetch, RawDb};
use datalib_etl_pdf_config::WhenDeletedUpstream::{self, DeleteLocalCopy, KeepLocalCopy};
use datalib_etl_pdf_render::organize::Pdf;
use datalib_sql::test_sql;

const NOW: &str = "2370-01-01T12:00:00-08:00";

struct Ship {
    index: Followed<Pdf>,
    dir: tempfile::TempDir,
}

impl Ship {
    async fn sync(&self, when_deleted: WhenDeletedUpstream) {
        let raw = self.dir.path().join("raw");
        let db = RawDb::open(&db_path_for(&raw)).await.unwrap();
        let cache = FingerprintCache::open(&raw.join("fingerprints.sqlite")).await;
        let folder = Folder {
            source_id: "tng".into(),
            root: self.dir.path().join("logs"),
            ignore: vec![],
            max_bytes: None,
            when_deleted,
            cache: cache.unwrap(),
            progress: Progress::noop(),
        };
        let summary = fetch(&db, &folder, NOW).await.unwrap();
        commit_run(db.pool(), "a scan").await.unwrap();
        forget(db.cas().pool(), &summary.scan.unneeded)
            .await
            .unwrap();
        db.close().await;
        self.index.catch_up().await;
    }

    async fn page(&self) -> String {
        let document = test_sql!("SELECT uuid FROM datalib_nodes WHERE is_document");
        self.index.page(&self.index.read(document).await[0])
    }

    /// The kinds of the nodes that link to their file.
    async fn linked(&self) -> Vec<String> {
        let linked = test_sql!(
            "SELECT DISTINCT kind FROM datalib_nodes WHERE source_url IS NOT NULL ORDER BY kind"
        );
        self.index.read(linked).await
    }

    async fn deleted(&self) -> Vec<String> {
        let marked = test_sql!(
            "SELECT kind || ' ' || deleted_upstream_at_utc FROM datalib_nodes \
              WHERE deleted_upstream_at_utc IS NOT NULL ORDER BY kind"
        );
        self.index.read(marked).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_pdf_still_says_what_it_said_or_goes() {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("raw");
    let log = dir.path().join("logs/log.pdf");
    std::fs::create_dir_all(&raw).unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let fixtures = std::env::var("PDF_FIXTURE_DIR").expect("the build sets it");
    std::fs::copy(format!("{fixtures}/captains_log.pdf"), &log).unwrap();
    let source = Pdf {
        source_id: "tng".into(),
    };
    let ship = Ship {
        index: Followed::new(source, &raw),
        dir,
    };
    ship.sync(KeepLocalCopy).await;
    assert!(ship.deleted().await.is_empty());
    let there = ship.page().await;
    let said = there.find("data-section-uuid").expect("a page");
    let body = there[said..].to_string();
    assert_eq!(ship.linked().await, ["PDF Document", "PDF Page"]);

    std::fs::remove_file(&log).unwrap();
    ship.sync(KeepLocalCopy).await;
    let kept = ship.page().await;
    assert!(kept.contains("was deleted from its folder"), "{kept}");
    assert!(kept.ends_with(&body), "{kept}");
    assert!(ship.linked().await.is_empty(), "no file is there to open");
    let at = "2370-01-01T20:00:00.000000+00:00";
    assert_eq!(
        ship.deleted().await,
        [format!("PDF Document {at}"), format!("PDF Page {at}")]
    );

    ship.sync(DeleteLocalCopy).await;
    let left = test_sql!("SELECT kind FROM datalib_nodes");
    assert_eq!(ship.index.read(left).await, Vec::<String>::new());
}
