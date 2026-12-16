//! End-to-end over the fixture corpus: scan → store → render.

use std::path::PathBuf;

use anyhow::Result;
use sqlx::Row;

use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_pdf::ingest::{self, RawDb};
use datalib_etl_pdf_render::render;
use datalib_etl_render::section::join;
use datalib_sql::test_sql;

const NOW: &str = "2364-04-13T08:45:00-07:00";

fn fixture_dir() -> PathBuf {
    let rel = std::env::var("PDF_FIXTURE_DIR").expect("PDF_FIXTURE_DIR must be set by the build");
    // Under `bazel test` the runfiles root is CWD; under `cargo test`
    // the env var is repo-relative from the workspace root.
    let p = PathBuf::from(&rel);
    if p.is_dir() {
        return p;
    }
    let up = PathBuf::from("../../../../..").join(&rel);
    assert!(
        up.is_dir(),
        "fixture dir not found: {rel} (cwd {:?})",
        std::env::current_dir()
    );
    up
}

/// The stanza name this harness renders under: the render's
/// `source_id`, as the step wires it (`processor.rs`).
const STANZA: &str = "logs";

struct Harness {
    _tmp: tempfile::TempDir,
    raw_dir: PathBuf,
    root: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let raw_dir = tmp.path().join("raw");
        std::fs::create_dir_all(&raw_dir).unwrap();
        Self {
            root: fixture_dir(),
            _tmp: tmp,
            raw_dir,
        }
    }

    /// A writable copy of the fixture corpus, for the tests that edit
    /// it between scans.
    fn on_a_copy() -> Self {
        let h = Self::new();
        let root = h._tmp.path().join("corpus");
        copy_tree(&fixture_dir(), &root);
        Self { root, ..h }
    }

    async fn head(&self) -> Result<Option<String>> {
        let db = self.db().await;
        let head = datalib_etl::doltlite_raw::head_commit(db.pool()).await?;
        db.close().await;
        Ok(head)
    }

    /// The tables changed since `before`. A scan that found nothing new
    /// changes its own `sync_runs` row alone.
    async fn changed_since(&self, before: &Option<String>) -> Result<Vec<String>> {
        let db = self.db().await;
        let after = datalib_etl::doltlite_raw::head_commit(db.pool()).await?;
        let changed = datalib_etl::doltlite_raw::tables_changed(
            db.pool(),
            before.as_deref().expect("a commit before"),
            after.as_deref().expect("a commit after"),
        )
        .await?;
        db.close().await;
        Ok(changed)
    }

    async fn scan(&self) -> Result<ingest::FetchSummary> {
        self.scan_at(NOW).await
    }

    async fn scan_at(&self, now: &str) -> Result<ingest::FetchSummary> {
        self.scan_with(now, None).await
    }

    async fn scan_with(&self, now: &str, max_bytes: Option<u64>) -> Result<ingest::FetchSummary> {
        let db = RawDb::open(&ingest::db_path_for(&self.raw_dir)).await?;
        // A temp cache per harness: tests must never read or write this
        // host's real one.
        let cache = FingerprintCache::open(&self.raw_dir.join("fingerprints.sqlite")).await?;
        let summary = ingest::fetch(ingest::FetchOptions {
            db: db.clone(),
            source_id: STANZA.to_string(),
            root: self.root.clone(),
            ignore: vec![],
            cache: cache.clone(),
            max_bytes,
            now: now.to_string(),
            progress: datalib_etl::progress::Progress::noop(),
        })
        .await;
        // Commit what the scan wrote, the way the processor's
        // `RawStoreSession::run` does in production: render pins HEAD, so
        // an uncommitted row is invisible to it.
        if summary.is_ok() {
            datalib_etl::doltlite_raw::commit_run(db.pool(), "test: pdf scan").await?;
        }
        // Closed, not dropped: `db` and `render` both reopen this store,
        // and one doltlite file takes one connection at a time.
        db.close().await;
        summary
    }

    async fn render(
        &self,
    ) -> Result<(
        render::RenderSummary,
        Vec<datalib_etl_render::grid_index::RenderedDocument>,
    )> {
        let mut emitted = Vec::new();
        let mut sink = |md| {
            emitted.push(md);
            Ok(())
        };
        let s = render::render(
            &self.raw_dir,
            STANZA,
            &datalib_etl::progress::Progress::noop(),
            &mut sink,
        )
        .await?;
        Ok((s, emitted))
    }

    /// A handle for the assertions. Close it before any further `scan`
    /// or `render` — see [`Self::scan`].
    async fn db(&self) -> RawDb {
        RawDb::open(&ingest::db_path_for(&self.raw_dir))
            .await
            .unwrap()
    }
}

/// Scanning an unchanged tree again, five minutes later, changes
/// nothing in the store but its own `sync_runs` row, its sidecars
/// included. Under one `now` a re-stamped sidecar would hide — the same
/// stamp is written twice — so the second scan gets a later one. Any
/// other table changed here means a stamp moved:
/// the store grows on every sync, and a stamp in a content table sends
/// render, which diffs these tables to decide what to re-convert, back
/// over every document. The corrupt fixture stays: a problem recorded
/// again unchanged changes nothing either.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_scan_of_an_unchanged_tree_commits_only_its_run() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let db = h.db().await;
    let first = datalib_etl::doltlite_raw::head_commit(db.pool()).await?;
    db.close().await;

    h.scan_at("2364-04-13T08:50:00-07:00").await?;
    assert_eq!(
        h.changed_since(&first).await?,
        ["sync_runs"],
        "scanning an unchanged tree again changes nothing in the store but its run's row"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn scan_dedups_by_content_and_records_scanned_docs() -> Result<()> {
    let h = Harness::new();
    let s = h.scan().await?;

    // 9 .pdf files in the tree; readme.txt must not be among them.
    assert_eq!(s.pdfs_seen, 9, "walker should find exactly the .pdf files");

    // captains_log.pdf and its two copies under archive/ are byte-identical,
    // so the 9 paths collapse to 7 distinct contents — minus the corrupt
    // one, which fails to identify. 6 real documents, 4 of them
    // convertible (neither scanned blueprint is; the mixed hull survey
    // is, for its one text page).
    let db = h.db().await;
    let n_docs: i64 = test_sql!("SELECT COUNT(*) AS c FROM pdf_documents")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("c");
    let n_paths: i64 = test_sql!("SELECT COUNT(*) AS c FROM pdf_paths")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("c");
    assert!(
        n_paths > n_docs,
        "duplicate copies must share one document row (paths={n_paths} docs={n_docs})"
    );

    // The duplicate pair points at one blake3.
    let dupes: i64 = test_sql!(
        "SELECT COUNT(*) AS c FROM pdf_paths
          WHERE blake3 = (SELECT blake3 FROM pdf_paths WHERE id = 'captains_log.pdf')"
    )
    .query()
    .fetch_one(db.pool())
    .await?
    .get("c");
    assert_eq!(dupes, 3, "every copy should resolve to the same document");

    // The image-only pages are recorded, not silently dropped. Three
    // documents carry one: the blueprint, its retitled twin, and the
    // mixed hull survey — whose *other* page still renders.
    assert_eq!(
        s.needs_ocr, 3,
        "every document with an unreadable page must be on the OCR work list"
    );
    let flagged: i64 = test_sql!("SELECT COUNT(*) AS c FROM pdf_documents WHERE needs_ocr = 1")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("c");
    assert_eq!(flagged, 3);
    Ok(())
}

/// Regression for #173: a `Mixed` document — some pages readable, some
/// not — must render the pages that are.
#[tokio::test(flavor = "multi_thread")]
async fn a_mixed_document_renders_its_readable_pages() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let db = h.db().await;

    // The premise: this fixture really is the Mixed case, and really is
    // on the OCR work list. Without these the test below could pass on
    // a document that simply had nothing to skip.
    let r = test_sql!(
        "SELECT d.pdf_type, d.needs_ocr, d.page_count, d.ocr_page_count,
                d.has_encoding_issues
           FROM pdf_documents d JOIN pdf_paths p ON p.blake3 = d.blake3
          WHERE p.id = 'engineering/hull_survey.pdf'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert_eq!(r.get::<String, _>("pdf_type"), "mixed");
    assert_eq!(r.get::<i64, _>("needs_ocr"), 1, "page 2 needs OCR");
    assert_eq!(r.get::<i64, _>("page_count"), 2);
    assert_eq!(r.get::<i64, _>("ocr_page_count"), 1);
    // Detect-only cannot see garbled *text*, only garbled fonts, and
    // this document has neither. If this ever flips true the render gate
    // suppresses the document and the assertions below stop meaning what
    // they say.
    assert_eq!(r.get::<i64, _>("has_encoding_issues"), 0);
    db.close().await;

    let (_, emitted) = h.render().await?;
    let survey = emitted
        .iter()
        .find(|m| {
            m.rows
                .iter()
                .any(|x| x.name.as_deref() == Some("Hull Integrity Survey"))
        })
        .expect("the mixed document must render");

    // Each page is a node; only page 1 has text.
    let page_rows: Vec<_> = survey
        .rows
        .iter()
        .filter(|x| x.kind == "PDF Page")
        .collect();
    assert_eq!(page_rows.len(), 2, "both pages are nodes");
    assert_eq!(page_rows[0].message_index, Some(1));
    assert!(page_rows[0].preview.contains("Ablative plating"));
    assert_eq!(page_rows[1].preview, "", "no search finds the note");

    // Page 2 is in the markdown as a note, not as a hole, the body of
    // its page's node.
    let body = join(&survey.sections);
    assert!(body.contains("Ablative plating"), "page 1 body missing");
    assert!(
        body.contains(&datalib_etl_pdf_render::render::convert::note_for_page(2)),
        "page 2 must leave a note; got:\n{body}"
    );
    assert!(
        body.contains(&format!(
            r#"data-section-uuid="{}""#,
            datalib_etl_pdf_render::render::datalib_nodes::page(
                STANZA,
                &survey.rows[0].upstream_id.clone().unwrap(),
                2,
                survey.rows[0].created_at.as_deref(),
            )
            .uuid
        )),
        "an unreadable page is its node's body"
    );
    Ok(())
}

/// The payoff of `ingest::content_hash`, asserted against the store
/// rather than against the pure function: two files that differ only in
/// their metadata land as two rows sharing one content identity.
#[tokio::test(flavor = "multi_thread")]
async fn a_metadata_only_variant_shares_one_content_hash() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let db = h.db().await;

    let rows = test_sql!(
        "SELECT p.id AS path, d.blake3 AS blake3, d.content_blake3 AS content_blake3,
                d.title AS title
           FROM pdf_paths p JOIN pdf_documents d ON d.blake3 = p.blake3
          WHERE p.id LIKE 'holodeck/scanned_blueprint%'
          ORDER BY p.id"
    )
    .query()
    .fetch_all(db.pool())
    .await?;
    assert_eq!(rows.len(), 2, "the blueprint and its retitled twin");

    let file_hashes: Vec<String> = rows.iter().map(|r| r.get("blake3")).collect();
    let titles: Vec<Option<String>> = rows.iter().map(|r| r.get("title")).collect();
    let content: Vec<Option<String>> = rows.iter().map(|r| r.get("content_blake3")).collect();

    // The premise. Without these two the equality below would be
    // trivially true and would prove nothing.
    assert_ne!(
        file_hashes[0], file_hashes[1],
        "the files really must differ in their bytes"
    );
    assert_ne!(titles[0], titles[1], "and really must differ in metadata");

    assert!(content[0].is_some(), "content hash must be populated");
    assert_eq!(
        content[0], content[1],
        "a retitle and a fresh /ID must not change content identity \
         (titles {titles:?}, file hashes {file_hashes:?})"
    );
    Ok(())
}

/// Every document we could parse gets a content hash; the ones we could
/// not are NULL rather than absent or wrong.
#[tokio::test(flavor = "multi_thread")]
async fn content_hash_is_populated_for_every_parseable_document() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let db = h.db().await;

    let missing: i64 =
        test_sql!("SELECT COUNT(*) AS c FROM pdf_documents WHERE content_blake3 IS NULL")
            .query()
            .fetch_one(db.pool())
            .await?
            .get("c");
    assert_eq!(
        missing, 0,
        "every fixture document is parseable and unencrypted"
    );

    // Distinct documents must not collide. The two blueprints share a
    // content hash by design, so the corpus has one fewer content
    // identity than it has documents.
    let docs: i64 = test_sql!("SELECT COUNT(*) AS c FROM pdf_documents")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("c");
    let identities: i64 =
        test_sql!("SELECT COUNT(DISTINCT content_blake3) AS c FROM pdf_documents")
            .query()
            .fetch_one(db.pool())
            .await?
            .get("c");
    assert_eq!(
        identities,
        docs - 1,
        "only the retitled blueprint may share an identity ({identities} of {docs})"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_columns_are_populated_and_absent_metadata_is_null() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let db = h.db().await;

    let r = test_sql!(
        "SELECT d.title, d.author, d.pdf_id_permanent, d.xmp_document_id, d.doc_created_at
           FROM pdf_documents d JOIN pdf_paths p ON p.blake3 = d.blake3
          WHERE p.id = 'captains_log.pdf'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert_eq!(
        r.get::<Option<String>, _>("title").as_deref(),
        Some("Captain's Log")
    );
    // From the Info dict's /Author.
    assert_eq!(
        r.get::<Option<String>, _>("author").as_deref(),
        Some("Jean-Luc Picard")
    );
    assert_eq!(
        r.get::<Option<String>, _>("pdf_id_permanent").as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(
        r.get::<Option<String>, _>("xmp_document_id").as_deref(),
        Some("uuid:enterprise-ncc-1701-d")
    );
    // Offset preserved verbatim, per AGENTS.md §"Timestamp convention".
    assert_eq!(
        r.get::<Option<String>, _>("doc_created_at").as_deref(),
        Some("2364-04-13T08:45:00-07:00")
    );

    // The document with no Info dict, no /ID and no XMP: every *identity*
    // column must come back NULL rather than the scan failing. `title` is
    // deliberately not asserted NULL — pdf-inspector may infer one from the
    // page's largest text, which is a better grid label than nothing.
    let u = test_sql!(
        "SELECT d.author, d.pdf_id_permanent, d.xmp_document_id
           FROM pdf_documents d JOIN pdf_paths p ON p.blake3 = d.blake3
          WHERE p.id = 'engineering/warp_core_manual.pdf'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert!(u.get::<Option<String>, _>("pdf_id_permanent").is_none());
    assert!(u.get::<Option<String>, _>("xmp_document_id").is_none());
    // This one has NO Info /Author, only XMP `dc:creator` — so a value
    // here proves the fallback path, not just the Info-dict path.
    assert_eq!(
        u.get::<Option<String>, _>("author").as_deref(),
        Some("Geordi La Forge")
    );
    Ok(())
}

/// Two revisions of one document: two distinct content identities,
/// joinable by the lineage column (`xmp_document_id`).
#[tokio::test(flavor = "multi_thread")]
async fn revisions_are_distinct_documents_joined_by_lineage() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let db = h.db().await;

    let rows = test_sql!(
        "SELECT blake3, xmp_instance_id FROM pdf_documents
          WHERE xmp_document_id = 'uuid:enterprise-ncc-1701-d'
          ORDER BY xmp_instance_id"
    )
    .query()
    .fetch_all(db.pool())
    .await?;

    assert_eq!(rows.len(), 2, "v1 and v2 are separate content identities");
    let a: String = rows[0].get("blake3");
    let b: String = rows[1].get("blake3");
    assert_ne!(a, b, "different bytes must be different documents");
    assert_eq!(
        rows[0]
            .get::<Option<String>, _>("xmp_instance_id")
            .as_deref(),
        Some("uuid:instance-0001")
    );
    assert_eq!(
        rows[1]
            .get::<Option<String>, _>("xmp_instance_id")
            .as_deref(),
        Some("uuid:instance-0002")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn rescan_reuses_hashes_and_is_idempotent() -> Result<()> {
    let h = Harness::new();
    let first = h.scan().await?;
    assert!(first.hashed > 0);
    assert_eq!(first.reused, 0, "nothing to reuse on a cold scan");

    let second = h.scan().await?;
    // Nothing is re-read — the host fingerprint cache vouches for every
    // byte, `holodeck/corrupt.pdf` included. That file is still *retried*,
    // because the retry is gated on `pdf_documents` rather than on the hash
    // being stale: it has no document row, so `identify` runs and fails
    // again. A PDF that failed to parse must not be cached as permanently
    // broken.
    assert_eq!(
        second.hashed, 0,
        "the shared cache should vouch for every byte on a rescan"
    );
    assert!(second.reused > 0, "the rescan cursor should have hit");
    assert!(
        second.errors >= 1,
        "the unparseable file must be retried, not cached as broken"
    );

    // Row counts must not drift between identical scans.
    let db = h.db().await;
    let n: i64 = test_sql!("SELECT COUNT(*) AS c FROM pdf_paths")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("c");
    assert_eq!(
        n as usize,
        second.pdfs_seen - second.too_large - 1 /* corrupt */
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn render_emits_markdown_with_page_anchors_matching_datalib_nodes() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let (s, emitted) = h.render().await?;

    // Exactly the four renderable documents, and 5 pages between them.
    // Pinned rather than bounded: every page here is embedded when the
    // fixture's search index is built, so growth should be a deliberate
    // edit rather than silent drift.
    assert_eq!(s.converted, 4, "four renderable documents");
    assert_eq!(s.failed, 0);
    let read_pages: usize = emitted
        .iter()
        .flat_map(|m| &m.rows)
        .filter(|r| r.kind == "PDF Page" && !r.preview.is_empty())
        .count();
    assert_eq!(read_pages, 5, "the corpus is budgeted at 5 rendered pages");

    // The load-bearing invariant, checked across every document: each
    // page row's uuid must appear as a section anchor in its markdown,
    // or row→preview navigation silently breaks (see `etl::section`).
    for m in &emitted {
        let body = m.markdown();
        assert!(body.contains("provider: pdf"), "frontmatter missing");
        let page_rows: Vec<_> = m.rows.iter().filter(|r| r.kind == "PDF Page").collect();
        assert!(!page_rows.is_empty(), "a rendered doc must have pages");
        for r in &page_rows {
            assert!(
                body.contains(&format!(r#"data-section-uuid="{}""#, r.uuid)),
                "page row {} has no anchor in {}",
                r.uuid,
                m.document_uuid
            );
        }
        // What the `unified_grid_and_search_index` step consumes rides on the emitted
        // document itself.
        assert!(!m.rows.is_empty(), "{} projected no rows", m.document_uuid);
    }

    // The two-page v2 log specifically: it is the revision, so it has
    // the addendum that v1 does not. Selected by page count, since the
    // two revisions share a title.
    let v2 = emitted
        .iter()
        .find(|m| {
            m.rows.iter().filter(|r| r.kind == "PDF Page").count() == 2
                && m.rows
                    .iter()
                    .any(|r| r.name.as_deref() == Some("Captain's Log"))
        })
        .expect("the two-page captains log revision should have rendered");
    let body = join(&v2.sections);
    assert!(body.contains("Deneb IV"), "body text missing");
    assert!(body.contains("Addendum filed"), "v2's second page missing");

    // ...and the one-page v1 must NOT have it.
    let v1 = emitted
        .iter()
        .find(|m| {
            m.rows.iter().filter(|r| r.kind == "PDF Page").count() == 1
                && m.rows
                    .iter()
                    .any(|r| r.name.as_deref() == Some("Captain's Log"))
        })
        .expect("the one-page captains log should have rendered");
    let body1 = join(&v1.sections);
    assert!(
        !body1.contains("Addendum filed"),
        "v1 must not carry v2 content"
    );
    Ok(())
}

/// Regression: every row a document emits names that document.
#[tokio::test(flavor = "multi_thread")]
async fn every_row_names_the_document_it_rides_on() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let (_, emitted) = h.render().await?;
    assert!(
        !emitted.is_empty(),
        "nothing rendered; the test proves nothing"
    );

    for m in &emitted {
        assert!(!m.rows.is_empty(), "a rendered doc must emit rows");
        for r in &m.rows {
            assert_eq!(
                r.document_uuid.as_deref(),
                Some(m.document_uuid.as_str()),
                "{} row {} names a different document",
                r.kind,
                r.uuid
            );
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn scanned_documents_are_recorded_but_not_rendered() -> Result<()> {
    let h = Harness::new();
    h.scan().await?;
    let (_, emitted) = h.render().await?;

    // No emitted document may come from the image-only fixture.
    for m in &emitted {
        let body = m.markdown();
        assert!(
            !body.contains("scanned_blueprint"),
            "the scanned fixture must not render until OCR lands"
        );
    }
    Ok(())
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        // Bazel's runfiles are symlinks; follow them.
        if std::fs::metadata(entry.path()).unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

async fn problems(h: &Harness) -> Result<Vec<(String, String)>> {
    let db = h.db().await;
    let rows = test_sql!("SELECT scope_key, sample FROM problems ORDER BY scope_key")
        .query_as()
        .fetch_all(db.pool())
        .await?;
    db.close().await;
    Ok(rows)
}

/// The rows about one path or listing, without the one summing up the tree.
async fn problem_keys(h: &Harness) -> Result<Vec<String>> {
    let rows = problems(h).await?;
    Ok(rows
        .into_iter()
        .map(|r| r.0)
        .filter(|key| !key.starts_with("skipped:documents_without_text:"))
        .collect())
}

/// The severity, reason, outcome and sample of the row on this key.
async fn problem_row(h: &Harness, key: &str) -> Result<Option<(String, String, String, String)>> {
    let db = h.db().await;
    let row =
        test_sql!("SELECT severity, reason, outcome, sample FROM problems WHERE scope_key = ?")
            .query_as()
            .bind(key)
            .fetch_optional(db.pool())
            .await?;
    db.close().await;
    Ok(row)
}

async fn paths(h: &Harness) -> Result<Vec<String>> {
    let db = h.db().await;
    let rows = test_sql!("SELECT id FROM pdf_paths ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await?;
    db.close().await;
    Ok(rows)
}

async fn documents(h: &Harness) -> Result<Vec<String>> {
    let db = h.db().await;
    let rows = test_sql!("SELECT blake3 FROM pdf_documents ORDER BY blake3")
        .query_scalar()
        .fetch_all(db.pool())
        .await?;
    db.close().await;
    Ok(rows)
}

async fn blake3_of(h: &Harness, rel: &str) -> Result<String> {
    let db = h.db().await;
    let b = test_sql!("SELECT blake3 FROM pdf_paths WHERE id = ?")
        .query_scalar()
        .bind(rel)
        .fetch_one(db.pool())
        .await?;
    db.close().await;
    Ok(b)
}

/// A document that will not identify is a row naming its path, retried
/// every scan, and the scan that identifies it clears the row.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_that_will_not_identify_is_a_row_until_it_does() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let rows = problems(&h).await?;
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| r.0.starts_with("pdf_paths:"))
        .collect();
    assert_eq!(
        rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["pdf_paths:holodeck/corrupt.pdf"]
    );
    assert!(rows[0].1.starts_with("classify: "), "{}", rows[0].1);
    assert!(
        !rows[0].1.contains(&*h.root.to_string_lossy()),
        "the fixture pins the sample, so it names no machine's path: {}",
        rows[0].1
    );

    std::fs::copy(
        h.root.join("captains_log.pdf"),
        h.root.join("holodeck/corrupt.pdf"),
    )?;
    let s = h.scan().await?;
    assert_eq!(s.errors, 0, "{s:?}");
    assert_eq!(problem_keys(&h).await?, Vec::<String>::new());
    Ok(())
}

/// A document the scan cannot see at all is not tried again, so its row
/// stands rather than clearing.
#[tokio::test(flavor = "multi_thread")]
async fn an_unseen_document_keeps_its_row() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let corrupt = h.root.join("holodeck/corrupt.pdf");
    std::fs::remove_file(&corrupt)?;
    std::os::unix::fs::symlink(h.root.join("nowhere.pdf"), &corrupt)?;
    h.scan().await?;
    let keys: Vec<String> = problem_keys(&h).await?;
    assert_eq!(keys, ["listing:files", "pdf_paths:holodeck/corrupt.pdf"]);
    Ok(())
}

/// A walk that could not read part of the tree drops no path: a file it
/// did not see may be one it could not see. The next clean walk drops
/// what is really gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_walk_with_errors_drops_no_path() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let before = paths(&h).await?;
    std::fs::remove_file(h.root.join("engineering/hull_survey.pdf"))?;
    let dead = h.root.join("engineering/dead.pdf");
    std::os::unix::fs::symlink(h.root.join("nowhere.pdf"), &dead)?;

    h.scan().await?;
    assert_eq!(paths(&h).await?, before);
    let keys: Vec<String> = problem_keys(&h).await?;
    assert_eq!(keys, ["listing:files", "pdf_paths:holodeck/corrupt.pdf"]);

    std::fs::remove_file(&dead)?;
    h.scan().await?;
    let after = paths(&h).await?;
    assert!(!after.contains(&"engineering/hull_survey.pdf".to_string()));
    assert_eq!(after.len(), before.len() - 1);
    let keys: Vec<String> = problem_keys(&h).await?;
    assert_eq!(keys, ["pdf_paths:holodeck/corrupt.pdf"]);
    Ok(())
}

/// A file over `max_bytes` was left out of the rebuilt path table, so a
/// document still on disk lost its path. It keeps the row the last scan
/// wrote.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_over_max_bytes_keeps_its_path() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let before = paths(&h).await?;

    // `captains_log_v2.pdf` is the one fixture over 1900 bytes.
    let s = h.scan_with(NOW, Some(1900)).await?;
    assert_eq!(s.too_large, 1, "{s:?}");
    assert_eq!(paths(&h).await?, before);
    Ok(())
}

/// A file over `max_bytes` that no scan had read left no row of any kind:
/// it was only a count in a summary string, so nothing a person sees said
/// it was missing from the mirror. The warning goes when the limit rises,
/// when the file shrinks and when the file goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_over_max_bytes_says_so_until_it_is_read() -> Result<()> {
    const OVER: &str = "files:captains_log_v2.pdf";
    let h = Harness::on_a_copy();

    // `captains_log_v2.pdf` is the one fixture over 1900 bytes.
    h.scan_with(NOW, Some(1900)).await?;
    assert!(
        !paths(&h)
            .await?
            .contains(&"captains_log_v2.pdf".to_string()),
        "no scan has read it, so nothing else says it is here"
    );
    let row = problem_row(&h, OVER).await?.expect("a row for the file");
    assert_eq!(
        (row.0.as_str(), row.1.as_str()),
        ("warning", "over_size_limit")
    );
    assert!(row.3.contains("max_bytes"), "{}", row.3);

    let before = h.head().await?;
    h.scan_with(NOW, Some(1900)).await?;
    assert_eq!(
        h.changed_since(&before).await?,
        ["sync_runs"],
        "a standing row commits nothing"
    );

    h.scan_with(NOW, None).await?;
    assert_eq!(problem_row(&h, OVER).await?, None, "the limit rose");

    h.scan_with(NOW, Some(1900)).await?;
    assert!(problem_row(&h, OVER).await?.is_some());
    let small = std::fs::read(h.root.join("captains_log.pdf"))?;
    assert!(small.len() as u64 <= 1900);
    std::fs::write(h.root.join("captains_log_v2.pdf"), small)?;
    h.scan_with(NOW, Some(1900)).await?;
    assert_eq!(problem_row(&h, OVER).await?, None, "the file shrank");

    std::fs::write(h.root.join("captains_log_v2.pdf"), vec![b' '; 4096])?;
    h.scan_with(NOW, Some(1900)).await?;
    assert!(problem_row(&h, OVER).await?.is_some());
    std::fs::remove_file(h.root.join("captains_log_v2.pdf"))?;
    h.scan_with(NOW, Some(1900)).await?;
    assert_eq!(problem_row(&h, OVER).await?, None, "the file is gone");
    Ok(())
}

/// A fully scanned document, or one whose fonts do not decode, renders
/// nothing, so it was absent from search with nothing on any screen to
/// say so. It is one warning for the whole tree, with a count: a folder
/// of scans is thousands of documents and should not be thousands of
/// warnings.
#[tokio::test(flavor = "multi_thread")]
async fn documents_that_never_render_are_one_warning_with_a_count() -> Result<()> {
    async fn unrendered(h: &Harness) -> Result<Vec<String>> {
        let db = h.db().await;
        let rows = test_sql!(
            "SELECT sample FROM problems WHERE scope_key LIKE 'skipped:documents_without_text:%'"
        )
        .query_scalar()
        .fetch_all(db.pool())
        .await?;
        db.close().await;
        Ok(rows)
    }
    let h = Harness::on_a_copy();
    h.scan().await?;

    let rows = unrendered(&h).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].starts_with("2 PDFs "), "{}", rows[0]);
    assert!(
        rows[0].contains("holodeck/scanned_blueprint"),
        "{}",
        rows[0]
    );

    let before = h.head().await?;
    h.scan().await?;
    assert_eq!(
        h.changed_since(&before).await?,
        ["sync_runs"],
        "a standing row commits nothing"
    );

    std::fs::remove_file(h.root.join("holodeck/scanned_blueprint_retitled.pdf"))?;
    h.scan().await?;
    let rows = unrendered(&h).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].starts_with("1 PDF "), "{}", rows[0]);

    std::fs::remove_file(h.root.join("holodeck/scanned_blueprint.pdf"))?;
    h.scan().await?;
    assert_eq!(unrendered(&h).await?, Vec::<String>::new());
    Ok(())
}

/// A document no path names any more stayed in `pdf_documents` for good.
/// After a clean walk it goes; a copy elsewhere keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_no_path_names_goes() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let hull = blake3_of(&h, "engineering/hull_survey.pdf").await?;
    let log = blake3_of(&h, "captains_log.pdf").await?;
    let before = documents(&h).await?;

    std::fs::remove_file(h.root.join("engineering/hull_survey.pdf"))?;
    std::fs::remove_file(h.root.join("captains_log.pdf"))?;
    h.scan().await?;
    let after = documents(&h).await?;
    assert!(!after.contains(&hull), "no path names the survey");
    assert!(
        after.contains(&log),
        "archive/ still holds a copy of the log"
    );
    assert_eq!(after.len(), before.len() - 1);
    Ok(())
}

/// The source's folders are the ones a PDF is in, at any depth: one that
/// holds only PDFs that never render is one, one that holds no PDF or
/// nothing at all is not, and one emptied of its PDFs goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_one_a_pdf_is_in() -> Result<()> {
    let h = Harness::on_a_copy();
    std::fs::create_dir_all(h.root.join("holodeck/programs/empty"))?;
    std::fs::create_dir_all(h.root.join("sickbay"))?;
    std::fs::write(h.root.join("sickbay/notes.txt"), b"not a PDF")?;
    h.scan().await?;
    let folders = || async {
        let db = h.db().await;
        let folders = db.folders().await;
        db.close().await;
        folders
    };
    assert_eq!(
        folders().await?,
        [
            "archive",
            "archive/2364",
            "archive/2364/stardate_41153",
            "engineering",
            "holodeck",
        ]
    );
    std::fs::remove_dir_all(h.root.join("engineering"))?;
    h.scan().await?;
    assert!(!folders().await?.contains(&"engineering".to_string()));
    Ok(())
}

/// A file rewritten under a hash the host cache still vouched for was
/// classified from its new bytes and filed under the old bytes' hash. The
/// document is named by the hash of what was read.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_the_scan_misjudged_is_named_by_what_was_read() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let path = h.root.join("engineering/hull_survey.pdf");
    let old = blake3_of(&h, "engineering/hull_survey.pdf").await?;

    let mut bytes = std::fs::read(&path)?;
    bytes.extend_from_slice(b"\n");
    std::fs::write(&path, &bytes)?;
    let cache = FingerprintCache::open(&h.raw_dir.join("fingerprints.sqlite")).await?;
    cache.restamp_for_test(&path).await?;
    cache.pool().close().await;
    // Delete the document's row, so the scan reads the file rather than taking
    // the stored document for it.
    let db = h.db().await;
    test_sql!("DELETE FROM pdf_documents WHERE blake3 = ?")
        .query()
        .bind(&old)
        .execute(db.pool())
        .await?;
    datalib_etl::doltlite_raw::commit_run(db.pool(), "test: forget a document").await?;
    db.close().await;

    h.scan().await?;
    let read = datalib_etl::blob_cas::blake3_hex(&bytes);
    assert_eq!(blake3_of(&h, "engineering/hull_survey.pdf").await?, read);
    assert!(documents(&h).await?.contains(&read));
    Ok(())
}

/// A file changed since the download read it has no bytes left to convert
/// under the document's hash. Its document stays, as a page saying so
/// with a problem row, rather than vanishing or keeping a page a cold
/// render could not produce.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_whose_file_changed_since_the_download_is_a_stand_in() -> Result<()> {
    let h = Harness::on_a_copy();
    h.scan().await?;
    let hull = blake3_of(&h, "engineering/hull_survey.pdf").await?;
    let path = h.root.join("engineering/hull_survey.pdf");
    let mut bytes = std::fs::read(&path)?;
    bytes.extend_from_slice(b"\n");
    std::fs::write(&path, &bytes)?;

    let (s, emitted) = h.render().await?;
    assert_eq!(
        s.changed, 1,
        "converted={} failed={}",
        s.converted, s.failed
    );
    assert_eq!(s.failed, 0);
    let doc = emitted
        .iter()
        .find(|d| d.render_unit_key.as_deref() == Some(hull.as_str()))
        .expect("the document is still emitted");
    assert_eq!(doc.rows.len(), 1, "its document row, and no pages");
    assert_eq!(doc.problems.len(), 1);
    assert!(
        doc.problems[0]
            .sample
            .starts_with("engineering/hull_survey.pdf: "),
        "{}",
        doc.problems[0].sample
    );
    let page = doc.markdown();
    assert!(
        page.contains("has changed since the last sync read it"),
        "{page}"
    );
    Ok(())
}
