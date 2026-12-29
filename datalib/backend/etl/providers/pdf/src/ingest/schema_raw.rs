//! Raw-store schema for the `pdf` provider.

use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::Sqlite;

use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::doltlite_raw::{self as dr, Migration};
use datalib_etl_files::in_place::{self, InPlace};

/// The tables this source shares with every one indexed in place:
/// `pdf_paths` and those beside it.
pub struct Pdfs;

impl InPlace for Pdfs {
    const TABLES: in_place::Tables = datalib_etl_files::in_place_tables!("pdf");
    const CONTENT_TYPE: &'static str = "application/pdf";
    /// One stream of a PDF may decode to a gigabyte (`expansion::LIMITS`).
    const BYTES_AT_ONCE: u64 = 0;
    type Content = PdfDocumentRow;
}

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
        dr::bookkeeping_ddl_for("pdf_documents"),
    ];
    out.extend(in_place::ddl::<Pdfs>());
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
    fn bound_column_counts_match_the_ddl() {
        // A mismatch here binds values into the wrong columns, which
        // sqlite will happily accept for same-typed neighbours.
        let doc_cols = PdfDocumentRow::TYPED_COLUMNS.len() + 1; // + PK
        assert_eq!(doc_cols, PDF_DOCUMENTS_DDL.matches(',').count() + 1);
    }
}
