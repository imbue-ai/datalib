//! Doltlite-backed raw store for the `pdf` provider.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::Row;

use datalib_etl::download_problems::SkippedRecord;
use datalib_problems::{Problem, Reason, Severity};

use super::schema_raw::{document_is_renderable, full_ddl, LADDER};
use datalib_sql::sql;

/// The part of a scan's `skipped:` rows that says which documents never
/// render.
pub const DOCUMENTS_WITHOUT_TEXT: &str = "documents_without_text";

pub fn db_path_for(raw_dir: &Path) -> PathBuf {
    datalib_etl::raw_layout::entities_db(raw_dir)
}

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

impl RawDb {
    /// The one warning on every document the tree holds that never renders.
    /// One, whatever the count: a folder of scans is thousands of them, and
    /// what a person needs is that they are not searchable.
    pub async fn documents_without_text(&self) -> Result<Option<SkippedRecord>> {
        let rows = sql!(
            "pdf.list_documents_without_text",
            "SELECT d.page_count, d.ocr_page_count, d.has_encoding_issues, MIN(p.id) AS rel_path
               FROM pdf_documents d
               JOIN pdf_paths p INDEXED BY idx_pdf_paths_blake3 ON p.blake3 = d.blake3
              GROUP BY d.blake3
              ORDER BY rel_path"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("select the documents that do not render")?;
        let unrendered: Vec<String> = rows
            .into_iter()
            .filter(|r| {
                !document_is_renderable(
                    r.get("page_count"),
                    r.get("ocr_page_count"),
                    r.get("has_encoding_issues"),
                )
            })
            .map(|r| r.get("rel_path"))
            .collect();
        let Some(first) = unrendered.first() else {
            return Ok(None);
        };
        let count = match unrendered.len() {
            1 => "1 PDF is".to_string(),
            n => format!("{n} PDFs are"),
        };
        Ok(Some(SkippedRecord {
            entry: DOCUMENTS_WITHOUT_TEXT.to_string(),
            severity: Severity::Warning,
            problem: Problem::explained(
                Reason::DeliberateLoss,
                None,
                &format!(
                    "{count} not searchable, with no text we can read (no OCR yet, or fonts \
                     that do not decode). One is {first}"
                ),
            ),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::schema_raw::{PdfDocumentRow, PdfKind, Pdfs};
    use datalib_etl::bulk::{bulk_upsert, bulk_upsert_entity_in_tx};
    use datalib_etl_files::in_place::PathRow;

    const NOW: &str = "2364-04-13T08:45:00-07:00";

    fn doc(blake3: &str, page_count: i64, ocr_page_count: i64, enc: bool) -> PdfDocumentRow {
        PdfDocumentRow {
            blake3: blake3.to_string(),
            size_bytes: 1,
            page_count,
            pdf_type: PdfKind::Mixed,
            confidence: 0.7,
            // Set the way `identify` sets it: inclusive, so this
            // column cannot be what the gate keys on.
            needs_ocr: ocr_page_count > 0,
            ocr_page_count,
            has_encoding_issues: enc,
            title: None,
            author: None,
            doc_created_at: None,
            doc_modified_at: None,
            content_blake3: None,
            pdf_id_permanent: None,
            xmp_document_id: None,
            xmp_instance_id: None,
            xmp_original_document_id: None,
        }
    }

    async fn hold(db: &RawDb, docs: &[PdfDocumentRow], paths: &[(&str, &str)]) -> Result<()> {
        bulk_upsert(db.pool(), docs, &NOW.parse().unwrap()).await?;
        let paths: Vec<PathRow<Pdfs>> = paths.iter().map(|(p, b)| PathRow::new(p, b)).collect();
        let mut tx = db.pool().begin().await?;
        bulk_upsert_entity_in_tx(&mut tx, &paths).await?;
        Ok(tx.commit().await?)
    }

    /// A document that renders, or that no path names, is no part of the
    /// warning, and a tree where everything renders has none.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_warning_counts_what_the_tree_holds_and_will_not_render() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = RawDb::open(&tmp.path().join("entities.doltlite_db")).await?;

        hold(&db, &[doc("aa", 2, 0, false)], &[("aa.pdf", "aa")]).await?;
        assert!(db.documents_without_text().await?.is_none());

        hold(&db, &[doc("cc", 4, 4, false)], &[]).await?;
        assert!(db.documents_without_text().await?.is_none(), "no path");

        let (scan, copy) = ("bridge/plans.pdf", "archive/plans.pdf");
        hold(&db, &[], &[(scan, "cc"), (copy, "cc")]).await?;
        let said = db.documents_without_text().await?.unwrap().problem.sample;
        assert!(
            said.starts_with("1 PDF is "),
            "two copies, one document: {said}"
        );
        assert!(said.ends_with("One is archive/plans.pdf"), "{said}");
        Ok(())
    }
}
