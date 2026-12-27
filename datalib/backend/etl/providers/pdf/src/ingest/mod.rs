//! The `pdf` download side: walk a tree, identify the PDFs in it, and
//! record what each one *is* — without converting anything.

pub mod content_hash;
pub mod db;
pub mod expansion;
pub mod identity;
pub mod schema_raw;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::stop::StopFlag;
use datalib_etl_files::in_place::{self, Folder};

pub use db::{db_path_for, RawDb};
use schema_raw::{PdfDocumentRow, PdfKind, Pdfs};

#[derive(Debug, Default, Clone)]
pub struct FetchSummary {
    pub scan: in_place::Summary,
    /// Documents this scan met with at least one page an OCR engine would
    /// have to read. Not the same as "skipped": a document can be on this
    /// list and still render, for the pages that do carry text.
    pub needs_ocr: usize,
}

/// Scan `folder` into `db`. `now` is the run's.
pub async fn fetch(db: &RawDb, folder: &Folder, now: &str) -> Result<FetchSummary> {
    fetch_with(db, folder, now, identify).await
}

/// What reads one PDF into its row: [`identify`], or in a test, one
/// that panics.
type Identify = fn(&Path, &[u8]) -> Result<PdfDocumentRow>;

async fn fetch_with(
    db: &RawDb,
    folder: &Folder,
    now: &str,
    identify: Identify,
) -> Result<FetchSummary> {
    // The scan has no stop to honour, so it always covers the whole tree.
    let never_stops = StopFlag::new();
    let now =
        datalib_time::parse_strict(now).with_context(|| format!("parse the run's now {now:?}"))?;
    run_problems::collecting(db.pool(), &never_stops, &now, |found| {
        scan(db, folder, found, identify)
    })
    .await
}

async fn scan(
    db: &RawDb,
    folder: &Folder,
    found: RunProblems,
    identify: Identify,
) -> Result<FetchSummary> {
    let needs_ocr = AtomicUsize::new(0);
    let scan = in_place::scan::<Pdfs>(db, folder, &found, is_pdf, |path, bytes| {
        let row = identify(path, bytes)?;
        needs_ocr.fetch_add(usize::from(row.needs_ocr), Ordering::Relaxed);
        Ok(row)
    })
    .await?;
    found.skipped(
        db::DOCUMENTS_WITHOUT_TEXT,
        db.documents_without_text().await?,
    );
    Ok(FetchSummary {
        scan,
        needs_ocr: needs_ocr.into_inner(),
    })
}

fn is_pdf(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Classify one PDF and read its metadata, and name it by the hash of the
/// bytes.
fn identify(path: &Path, bytes: &[u8]) -> Result<PdfDocumentRow> {
    identify_within(path, bytes, &expansion::LIMITS)
}

fn identify_within(
    _path: &Path,
    bytes: &[u8],
    limits: &expansion::Limits,
) -> Result<PdfDocumentRow> {
    let checked = expansion::check_within(bytes, limits)?;

    // Detect-only: we want the classification and page census here, not
    // the markdown. Conversion is the render step's job and happens
    // against a different cache key.
    let det = pdf_inspector::process_pdf_mem_with_options(
        bytes,
        pdf_inspector::PdfOptions::detect_only(),
    )
    .map_err(|e| anyhow::anyhow!("classify: {e}"))?;

    // One parse feeds both: the metadata fields and the content hash
    // want the same `lopdf::Document`, and building it is the expensive
    // half of each.
    let (ident, content_blake3) = identity::extract_with_content_hash(bytes);
    // A hash over part of a document could agree with a different one. Say
    // nothing rather than something false, as for an encrypted one.
    let content_blake3 = content_blake3.filter(|_| checked.object_streams_left_out == 0);

    let kind = match det.pdf_type {
        pdf_inspector::PdfType::TextBased => PdfKind::TextBased,
        pdf_inspector::PdfType::Scanned => PdfKind::Scanned,
        pdf_inspector::PdfType::ImageBased => PdfKind::ImageBased,
        pdf_inspector::PdfType::Mixed => PdfKind::Mixed,
    };

    // Deliberately *inclusive*: true when any page is unreadable, whether one
    // scanned insert or all 200. It is the work list for an OCR engine we have
    // not built yet, NOT the render gate — that is
    // [`schema_raw::document_is_renderable`], per document. Conflating the two
    // is what issue #173 was.
    let needs_ocr = !det.pages_needing_ocr.is_empty();

    // Which pages we cannot read, and whether any is unreadable because its
    // *font* is broken rather than because it is an image. That separates a
    // gap from mojibake: a scanned page yields nothing and can be noted, while
    // a page decoding to garbage would be indexed as if it meant something.
    let has_encoding_issues = det.ocr_reasons_by_page.iter().any(|p| {
        p.reasons
            .iter()
            .any(|r| r == pdf_inspector::OCR_REASON_SUSPECTED_GARBLED_TEXT)
    });

    Ok(PdfDocumentRow {
        blake3: blake3_hex(bytes),
        size_bytes: bytes.len() as i64,
        page_count: i64::from(det.page_count),
        pdf_type: kind,
        confidence: f64::from(det.confidence),
        needs_ocr,
        ocr_page_count: det.pages_needing_ocr.len() as i64,
        has_encoding_issues,
        // Prefer the PDF's own Info-dict title; fall back to whatever
        // the extractor inferred from the page.
        title: ident.title.clone().or(det.title),
        author: ident.author,
        doc_created_at: ident.created_at,
        doc_modified_at: ident.modified_at,
        content_blake3,
        pdf_id_permanent: ident.pdf_id_permanent,
        xmp_document_id: ident.xmp_document_id,
        xmp_instance_id: ident.xmp_instance_id,
        xmp_original_document_id: ident.xmp_original_document_id,
    })
}

#[cfg(test)]
mod tests {
    use super::content_hash::tests::doc;
    use super::*;

    use datalib_etl::progress::Progress;
    use datalib_etl_files::fingerprint_cache::FingerprintCache;
    use datalib_sql::{test_sql, Sql};
    fn panics_on_red_alert(path: &Path, bytes: &[u8]) -> Result<PdfDocumentRow> {
        if path.ends_with("red_alert.pdf") {
            panic!("a parser met bytes it did not expect");
        }
        identify(path, bytes)
    }

    async fn scan(root: &Path, raw: &Path, db: &RawDb, identify: Identify) -> FetchSummary {
        let cache = FingerprintCache::open(&raw.join("fingerprints.sqlite"))
            .await
            .unwrap();
        let folder = Folder {
            source_id: "tng_pdf".into(),
            root: root.to_path_buf(),
            ignore: vec![],
            max_bytes: None,
            when_deleted: Default::default(),
            cache: cache.clone(),
            progress: Progress::noop(),
        };
        let summary = fetch_with(db, &folder, "2364-04-13T08:45:00-07:00", identify)
            .await
            .unwrap();
        cache.pool().close().await;
        summary
    }

    async fn column(db: &RawDb, sql: Sql) -> Vec<String> {
        sql.query_scalar().fetch_all(db.pool()).await.unwrap()
    }

    /// A parser that panicked on one PDF ended the whole scan, and the
    /// file was never stored, so every later run met it again and the
    /// source never synced another file.
    #[tokio::test]
    async fn a_file_whose_parser_panics_costs_only_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let (root, raw) = (dir.path().join("logs"), dir.path().join("raw"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&raw).unwrap();
        for (name, body) in [
            ("bridge.pdf", "warp core nominal"),
            ("red_alert.pdf", "shields up"),
            ("ten_forward.pdf", "tea, Earl Grey, hot"),
        ] {
            std::fs::write(root.join(name), doc(body, name, "01", None)).unwrap();
        }
        let db = RawDb::open(&db_path_for(&raw)).await.unwrap();

        let summary = scan(&root, &raw, &db, panics_on_red_alert).await;
        assert_eq!((summary.scan.new_contents, summary.scan.errors), (2, 1));
        assert_eq!(
            column(&db, test_sql!("SELECT id FROM pdf_paths ORDER BY id")).await,
            ["bridge.pdf", "ten_forward.pdf"]
        );
        let problems: Vec<(String, String)> = test_sql!("SELECT scope_key, sample FROM problems")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(
            problems,
            [(
                "pdf_paths:red_alert.pdf".to_string(),
                "panicked: a parser met bytes it did not expect".to_string()
            )]
        );

        scan(&root, &raw, &db, identify).await;
        assert_eq!(
            column(&db, test_sql!("SELECT id FROM pdf_paths ORDER BY id")).await,
            ["bridge.pdf", "red_alert.pdf", "ten_forward.pdf"],
            "the next run tries the file again"
        );
        assert!(column(&db, test_sql!("SELECT scope_key FROM problems"))
            .await
            .is_empty());
        db.pool().close().await;
    }

    /// A PDF that will not open is still there: truncating `pdf_paths` lost
    /// its path, and the prune then lost its document, until it opened again.
    #[cfg(unix)]
    #[tokio::test]
    #[cfg_attr(
        target_os = "linux",
        ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
    )]
    async fn a_file_that_will_not_open_keeps_its_path_and_document() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (root, raw) = (dir.path().join("logs"), dir.path().join("raw"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&raw).unwrap();
        for (name, body) in [("bridge.pdf", "warp core"), ("sickbay.pdf", "tricorder")] {
            std::fs::write(root.join(name), doc(body, name, "01", None)).unwrap();
        }
        let db = RawDb::open(&db_path_for(&raw)).await.unwrap();
        scan(&root, &raw, &db, identify).await;

        let locked = root.join("sickbay.pdf");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(
            std::fs::read(&locked).is_err(),
            "this user reads a mode-000 file"
        );
        let summary = scan(&root, &raw, &db, identify).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(summary.scan.errors, 1);
        assert_eq!(
            column(&db, test_sql!("SELECT id FROM pdf_paths ORDER BY id")).await,
            ["bridge.pdf", "sickbay.pdf"]
        );
        assert_eq!(
            column(&db, test_sql!("SELECT blake3 FROM pdf_documents"))
                .await
                .len(),
            2
        );
        db.pool().close().await;
    }

    fn refuses_past_a_kilobyte(path: &Path, bytes: &[u8]) -> Result<PdfDocumentRow> {
        identify_within(
            path,
            bytes,
            &expansion::Limits {
                stream_bytes: 1024,
                ..expansion::LIMITS
            },
        )
    }

    /// A crafted file is that file's problem: the rest of the tree syncs, and
    /// a person is told which file and why.
    #[tokio::test]
    async fn a_pdf_that_expands_too_far_costs_only_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let (root, raw) = (dir.path().join("logs"), dir.path().join("raw"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&raw).unwrap();
        std::fs::write(root.join("bridge.pdf"), doc("warp core", "Log", "01", None)).unwrap();
        std::fs::write(
            root.join("crafted.pdf"),
            doc(&"warp core ".repeat(200), "Log", "02", None),
        )
        .unwrap();
        let db = RawDb::open(&db_path_for(&raw)).await.unwrap();

        let summary = scan(&root, &raw, &db, refuses_past_a_kilobyte).await;
        assert_eq!((summary.scan.new_contents, summary.scan.errors), (1, 1));
        assert_eq!(
            column(&db, test_sql!("SELECT id FROM pdf_paths")).await,
            ["bridge.pdf"]
        );
        let problems: Vec<(String, String)> = test_sql!("SELECT scope_key, sample FROM problems")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].0, "pdf_paths:crafted.pdf");
        assert!(
            problems[0].1.contains("more than 1024 bytes"),
            "{}",
            problems[0].1
        );
        db.pool().close().await;
    }

    /// A document with an object stream the loaders leave out is read, and
    /// keeps no content hash, which would cover only part of it.
    #[test]
    fn an_object_stream_the_loaders_leave_out_costs_the_content_hash_alone() {
        let whole = expansion::tests::with_object_stream(4096);
        let row = identify(Path::new("whole.pdf"), &whole).unwrap();
        assert!(row.content_blake3.is_some());

        let over = expansion::EXPANDED_OBJECT_STREAM_BYTES + 1;
        let part = expansion::tests::with_object_stream(over);
        let row = identify(Path::new("part.pdf"), &part).unwrap();
        assert_eq!(row.page_count, 1);
        assert_eq!(row.content_blake3, None);
    }

    #[test]
    fn pdf_extension_match_is_case_insensitive() {
        assert!(is_pdf(Path::new("a.pdf")));
        assert!(is_pdf(Path::new("a.PDF")));
        assert!(is_pdf(Path::new("a.Pdf")));
        assert!(!is_pdf(Path::new("a.txt")));
        assert!(!is_pdf(Path::new("pdf")));
    }
}
