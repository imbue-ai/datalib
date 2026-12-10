//! Raw-store schema for the `pdf` provider.

use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::Sqlite;

use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw::{self as dr, Migration};

/// Entity tables truncated and rebuilt by a scan. `pdf_paths` is
/// rebuilt so deletions fall out naturally (a path absent this scan is
/// simply not re-inserted); `pdf_documents` is **not** in this list —
/// see [`DATA_TABLES`] docs below.
pub const DATA_TABLES: &[&str] = &["pdf_paths"];

/// All tables, for DDL.
pub const ALL_TABLES: &[&str] = &["pdf_documents", "pdf_paths", "pdf_scan_meta"];

pub const PDF_DOCUMENTS_DDL: &str = "CREATE TABLE IF NOT EXISTS pdf_documents (
    blake3                   TEXT PRIMARY KEY,
    size_bytes               INTEGER NOT NULL,
    page_count               INTEGER NOT NULL,
    pdf_type                 TEXT NOT NULL,
    confidence               REAL NOT NULL,
    needs_ocr                INTEGER NOT NULL,
    ocr_page_count           INTEGER NOT NULL,
    has_encoding_issues      INTEGER NOT NULL,
    title                    TEXT NULL,
    author                   TEXT NULL,
    doc_created_at           TEXT NULL,
    doc_modified_at          TEXT NULL,
    content_blake3           TEXT NULL,
    pdf_id_permanent         TEXT NULL,
    xmp_document_id          TEXT NULL,
    xmp_instance_id          TEXT NULL,
    xmp_original_document_id TEXT NULL
)";

pub const PDF_PATHS_DDL: &str = "CREATE TABLE IF NOT EXISTS pdf_paths (
    id               TEXT PRIMARY KEY,
    blake3           TEXT NOT NULL
)";

/// Where the scan actually ran.
pub const PDF_SCAN_META_DDL: &str = "CREATE TABLE IF NOT EXISTS pdf_scan_meta (
    id             TEXT PRIMARY KEY,
    root       TEXT NOT NULL
)";

pub const PDF_PATHS_INDEXES: &[&str] = &[
    // The render side walks documents and needs their paths; the grid
    // row's `source_url` wants one representative location per doc.
    "CREATE INDEX IF NOT EXISTS idx_pdf_paths_blake3 ON pdf_paths (blake3)",
];

/// The tables written through the paired sidecar: when a row was first
/// written is `<table>_bookkeeping.fetched_at_utc`, not a column of the
/// row, and later scans leave it alone, so a scan that finds nothing
/// changed changes nothing.
pub const STAMPED_TABLES: &[&str] = &["pdf_documents", "pdf_paths", "pdf_scan_meta"];

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "the indexes no statement reads are dropped",
        apply: |conn| Box::pin(dr::run_statements(conn, &UNREAD_INDEXES)),
    },
    Migration {
        version: 2,
        name: "pdf_documents.size is size_bytes",
        apply: |conn| {
            Box::pin(dr::rename_columns(
                conn,
                "pdf_documents",
                &[("size", "size_bytes")],
            ))
        },
    },
    Migration {
        version: 3,
        name: "pdf_scan_meta.abs_root is root: it is the folder as the config names it, often relative",
        apply: |conn| {
            Box::pin(dr::rename_columns(
                conn,
                "pdf_scan_meta",
                &[("abs_root", "root")],
            ))
        },
    },
];

/// Rung 1.
const UNREAD_INDEXES: [dr::Statement; 3] = [
    dr::Statement {
        what: "dropping idx_pdf_documents_content",
        sql: "DROP INDEX IF EXISTS idx_pdf_documents_content",
    },
    dr::Statement {
        what: "dropping idx_pdf_documents_xmp_doc",
        sql: "DROP INDEX IF EXISTS idx_pdf_documents_xmp_doc",
    },
    dr::Statement {
        what: "dropping idx_pdf_documents_pdf_id",
        sql: "DROP INDEX IF EXISTS idx_pdf_documents_pdf_id",
    },
];

pub fn full_ddl() -> Vec<String> {
    let mut out = vec![
        PDF_DOCUMENTS_DDL.to_string(),
        PDF_PATHS_DDL.to_string(),
        PDF_SCAN_META_DDL.to_string(),
    ];
    out.extend(
        STAMPED_TABLES
            .iter()
            .map(|t| datalib_etl::doltlite_raw::bookkeeping_ddl_for(t)),
    );
    out.extend(PDF_PATHS_INDEXES.iter().map(|s| s.to_string()));
    out
}

/// How the classifier read a document. Round-trips through the stored
/// string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfKind {
    /// Has extractable text operators. Convertible today.
    TextBased,
    /// Image-only. Needs OCR; recorded and skipped.
    Scanned,
    /// Mostly images, minimal text.
    ImageBased,
    /// Some pages have text, some don't. Converted for the pages that
    /// do, with the rest recorded in `ocr_page_count`.
    Mixed,
}

impl PdfKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PdfKind::TextBased => "text_based",
            PdfKind::Scanned => "scanned",
            PdfKind::ImageBased => "image_based",
            PdfKind::Mixed => "mixed",
        }
    }
}

pub fn document_is_renderable(
    page_count: i64,
    ocr_page_count: i64,
    has_encoding_issues: bool,
) -> bool {
    !has_encoding_issues && page_count > ocr_page_count
}

/// One row in [`PDF_DOCUMENTS_DDL`].
#[derive(Debug, Clone)]
pub struct PdfDocumentRow {
    /// Lowercase hex blake3 of the file bytes. The document's identity.
    pub blake3: String,
    pub size_bytes: i64,
    pub page_count: i64,
    pub pdf_type: PdfKind,
    pub confidence: f64,
    /// True when at least one page carries no extractable text.
    pub needs_ocr: bool,
    pub ocr_page_count: i64,
    pub has_encoding_issues: bool,
    pub title: Option<String>,
    /// Info `/Author` or XMP `dc:creator`. Usually NULL — see
    /// [`super::identity::DocIdentity::author`].
    pub author: Option<String>,
    pub doc_created_at: Option<String>,
    pub doc_modified_at: Option<String>,
    /// Hash over the document's *content* — every object reachable from
    /// the catalog, metadata stripped — so retitling a PDF or letting a
    /// tool regenerate its trailer `/ID` does not read as a new
    /// document. `None` when the file is encrypted or unparseable. See
    /// [`super::content_hash`], and `INGEST.md` §"What the metadata is
    /// actually worth" for why it is still a hint and not the key.
    pub content_blake3: Option<String>,
    pub pdf_id_permanent: Option<String>,
    pub xmp_document_id: Option<String>,
    pub xmp_instance_id: Option<String>,
    pub xmp_original_document_id: Option<String>,
}

impl BulkUpsertable for PdfDocumentRow {
    const TABLE: &'static str = "pdf_documents";
    // Not the framework's usual `id`: this table's key IS the content
    // hash, and calling the column `blake3` keeps that legible in every
    // ad-hoc query and join against `pdf_paths.blake3`.
    const ID_COLUMN: &'static str = "blake3";
    const TYPED_COLUMNS: &'static [&'static str] = &[
        "size_bytes",
        "page_count",
        "pdf_type",
        "confidence",
        "needs_ocr",
        "ocr_page_count",
        "has_encoding_issues",
        "title",
        "author",
        "doc_created_at",
        "doc_modified_at",
        "content_blake3",
        "pdf_id_permanent",
        "xmp_document_id",
        "xmp_instance_id",
        "xmp_original_document_id",
    ];
    const PAYLOAD_COLUMN: Option<&'static str> = None;

    fn id(&self) -> &str {
        &self.blake3
    }

    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.blake3)
            .bind(self.size_bytes)
            .bind(self.page_count)
            .bind(self.pdf_type.as_str())
            .bind(self.confidence)
            .bind(i64::from(self.needs_ocr))
            .bind(self.ocr_page_count)
            .bind(i64::from(self.has_encoding_issues))
            .bind(self.title.as_deref())
            .bind(self.author.as_deref())
            .bind(self.doc_created_at.as_deref())
            .bind(self.doc_modified_at.as_deref())
            .bind(self.content_blake3.as_deref())
            .bind(self.pdf_id_permanent.as_deref())
            .bind(self.xmp_document_id.as_deref())
            .bind(self.xmp_instance_id.as_deref())
            .bind(self.xmp_original_document_id.as_deref())
    }
}

/// One row in [`PDF_PATHS_DDL`].
#[derive(Debug, Clone)]
pub struct PdfPathRow {
    /// Root-relative, slash-separated path.
    pub id: String,
    /// Hex blake3 of the bytes at this path — the FK into
    /// `pdf_documents`.
    pub blake3: String,
}

impl BulkUpsertable for PdfPathRow {
    const TABLE: &'static str = "pdf_paths";
    const TYPED_COLUMNS: &'static [&'static str] = &["blake3"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;

    fn id(&self) -> &str {
        &self.id
    }

    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.id).bind(&self.blake3)
    }
}

/// One row in [`PDF_SCAN_META_DDL`].
#[derive(Debug, Clone)]
pub struct PdfScanMetaRow {
    /// The source name from config (`tng_pdfs`), not the path.
    pub id: String,
    pub root: String,
}

impl BulkUpsertable for PdfScanMetaRow {
    const TABLE: &'static str = "pdf_scan_meta";
    const TYPED_COLUMNS: &'static [&'static str] = &["root"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;

    fn id(&self) -> &str {
        &self.id
    }

    fn bind_into<'q>(
        &'q self,
        q: Query<'q, Sqlite, SqliteArguments>,
    ) -> Query<'q, Sqlite, SqliteArguments> {
        q.bind(&self.id).bind(&self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_kind_strings_round_trip_the_documented_values() {
        // These strings are on disk; changing one is a schema change.
        assert_eq!(PdfKind::TextBased.as_str(), "text_based");
        assert_eq!(PdfKind::Scanned.as_str(), "scanned");
        assert_eq!(PdfKind::ImageBased.as_str(), "image_based");
        assert_eq!(PdfKind::Mixed.as_str(), "mixed");
    }

    #[test]
    fn a_document_renders_when_any_page_carries_text() {
        // The #173 case: three scanned inserts in a 200-page report
        // must not cost the other 197 pages.
        assert!(document_is_renderable(200, 3, false));
        // ...and the degenerate ends still behave.
        assert!(document_is_renderable(1, 0, false));
        assert!(!document_is_renderable(4, 4, false), "fully scanned");
        assert!(!document_is_renderable(0, 0, false), "no pages at all");
    }

    #[test]
    fn encoding_issues_suppress_a_document_that_would_otherwise_render() {
        // Mojibake reads as text to everything downstream, so it would
        // be indexed and searched as if it meant something. A gap is
        // recoverable; a poisoned index is not.
        assert!(!document_is_renderable(200, 3, true));
        assert!(!document_is_renderable(1, 0, true));
    }

    #[test]
    fn documents_table_is_not_truncated_between_scans() {
        // Truncating it would drop the document's bookkeeping and re-convert every
        // document whose path merely moved. Only the path table is
        // rebuilt.
        assert_eq!(DATA_TABLES, &["pdf_paths"]);
        assert!(ALL_TABLES.contains(&"pdf_documents"));
    }

    #[test]
    fn bound_column_counts_match_the_ddl() {
        // A mismatch here binds values into the wrong columns, which
        // sqlite will happily accept for same-typed neighbours.
        let doc_cols = PdfDocumentRow::TYPED_COLUMNS.len() + 1; // + PK
        assert_eq!(doc_cols, PDF_DOCUMENTS_DDL.matches(',').count() + 1);
        let path_cols = PdfPathRow::TYPED_COLUMNS.len() + 1;
        assert_eq!(path_cols, PDF_PATHS_DDL.matches(',').count() + 1);
        let meta_cols = PdfScanMetaRow::TYPED_COLUMNS.len() + 1;
        assert_eq!(meta_cols, PDF_SCAN_META_DDL.matches(',').count() + 1);
    }
}
