//! Doltlite-backed raw store for the `pdf` provider.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::Row;

use datalib_etl::bulk::bulk_upsert_first_seen_in_tx;
use datalib_etl::download_problems::SkippedRecord;
use datalib_problems::{Problem, Reason, Severity};
use datalib_time::IsoOffsetTimestamp;

use super::schema_raw::{
    document_is_renderable, full_ddl, PdfDocumentRow, PdfPathRow, PdfScanMetaRow, DATA_TABLES,
    LADDER,
};
use datalib_sql::{sql, sql_id, Sql};

/// The part of a scan's `skipped:` rows that says which documents never
/// render.
pub const DOCUMENTS_WITHOUT_TEXT: &str = "documents_without_text";

pub fn db_path_for(raw_dir: &Path) -> PathBuf {
    datalib_etl::raw_layout::entities_db(raw_dir)
}

/// What a previous scan already knows, loaded once before the rebuild
/// so the walk never touches the database.
#[derive(Default)]
pub struct PrevCache {
    /// Which path held which content, last time. The caller's half of
    /// "what changed since I last looked".
    pub paths: HashMap<String, String>,
    /// Documents already in `pdf_documents`, by hex blake3. A path
    /// whose hash we reused *and* whose document row exists needs no
    /// work at all.
    pub known_docs: HashSet<String>,
}

datalib_etl::raw_db!(pub RawDb: EntityStore, full_ddl(), LADDER);

impl RawDb {
    /// What this source already ingested. Must run **before**
    /// [`Self::reset_paths`].
    ///
    /// Only the caller's half: which path held which content. The stat
    /// cursor is host state and lives in the shared
    /// [`datalib_etl_files::fingerprint_cache`], which
    /// [`datalib_etl_files::file_changes_scan`] consults on our behalf.
    pub async fn load_prev(&self) -> Result<PrevCache> {
        let mut cache = PrevCache::default();

        let rows = sql!("pdf.list_paths", "SELECT id, blake3 FROM pdf_paths")
            .query()
            .fetch_all(self.pool())
            .await
            .context("load pdf_paths")?;
        for r in rows {
            cache
                .paths
                .insert(r.get("id"), r.get::<String, _>("blake3"));
        }

        let docs = sql!(
            "pdf.list_document_hashes",
            "SELECT blake3 FROM pdf_documents"
        )
        .query()
        .fetch_all(self.pool())
        .await
        .context("load pdf_documents ids")?;
        for r in docs {
            cache.known_docs.insert(r.get::<String, _>("blake3"));
        }
        Ok(cache)
    }

    /// Truncate the **path** table so deletions fall out naturally: a
    /// path present last scan and absent now is simply not re-inserted.
    /// Its sidecar stays, so a path written again keeps the stamp from
    /// when it was first seen; [`Self::prune_unnamed`] drops the rest.
    pub async fn reset_paths(&self) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin truncate tx")?;
        for table in DATA_TABLES {
            // Audited: `table` iterates a `&'static str` const array of our own table
            // names; no runtime data reaches the statement.
            Sql::dynamic(
                sql_id!("pdf.clear_data_table"),
                format!("DELETE FROM {table}"),
            )
            .query()
            .execute(&mut *tx)
            .await
            .with_context(|| format!("truncate {table}"))?;
        }
        tx.commit().await.context("commit truncate tx")?;
        Ok(())
    }

    /// Delete the path sidecars and the documents no `pdf_paths` row
    /// names, with the documents' bookkeeping. Returns how many documents
    /// went.
    pub async fn prune_unnamed(&self) -> Result<u64> {
        let mut tx = self
            .pool()
            .begin()
            .await
            .context("begin document prune tx")?;
        let mut removed = 0;
        for sql in [
            sql!("pdf.prune_unnamed.delete_pdf_paths_bookkeeping", "DELETE FROM pdf_paths_bookkeeping WHERE id NOT IN (SELECT id FROM pdf_paths)"),
            sql!("pdf.prune_unnamed.delete_pdf_documents_bookkeeping", "DELETE FROM pdf_documents_bookkeeping WHERE id NOT IN (SELECT blake3 FROM pdf_paths)"),
            sql!("pdf.prune_unnamed.delete_pdf_documents", "DELETE FROM pdf_documents WHERE blake3 NOT IN (SELECT blake3 FROM pdf_paths)"),
        ] {
            removed = sql
                .query()
                .execute(&mut *tx)
                .await
                .context("prune unnamed documents")?
                .rows_affected();
        }
        tx.commit().await.context("commit document prune tx")?;
        Ok(removed)
    }

    /// Record where this scan ran, so the render step does not have to
    /// be told again. See [`super::schema_raw::PDF_SCAN_META_DDL`].
    pub async fn write_scan_meta(
        &self,
        row: &PdfScanMetaRow,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin scan_meta tx")?;
        bulk_upsert_first_seen_in_tx(&mut tx, std::slice::from_ref(row), now)
            .await
            .context("upsert pdf_scan_meta")?;
        tx.commit().await.context("commit scan_meta tx")?;
        Ok(())
    }

    pub async fn write_batch(
        &self,
        docs: &[PdfDocumentRow],
        paths: &[PdfPathRow],
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin write tx")?;
        bulk_upsert_first_seen_in_tx(&mut tx, docs, now)
            .await
            .context("upsert pdf_documents")?;
        bulk_upsert_first_seen_in_tx(&mut tx, paths, now)
            .await
            .context("upsert pdf_paths")?;
        tx.commit().await.context("commit write tx")?;
        Ok(())
    }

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
    use crate::ingest::schema_raw::{PdfDocumentRow, PdfKind};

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

    fn path_row(id: &str, blake3: &str) -> PdfPathRow {
        PdfPathRow {
            id: id.to_string(),
            blake3: blake3.to_string(),
        }
    }

    /// A document that renders, or that no path names, is no part of the
    /// warning, and a tree where everything renders has none.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_warning_counts_what_the_tree_holds_and_will_not_render() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = RawDb::open(&tmp.path().join("entities.doltlite_db")).await?;
        let now = NOW.parse().unwrap();

        db.write_batch(&[doc("aa", 2, 0, false)], &[path_row("aa.pdf", "aa")], &now)
            .await?;
        assert!(db.documents_without_text().await?.is_none());

        db.write_batch(&[doc("cc", 4, 4, false)], &[], &now).await?;
        assert!(db.documents_without_text().await?.is_none(), "no path");

        let scan = path_row("bridge/plans.pdf", "cc");
        let copy = path_row("archive/plans.pdf", "cc");
        db.write_batch(&[], &[scan, copy], &now).await?;
        let said = db.documents_without_text().await?.unwrap().problem.sample;
        assert!(
            said.starts_with("1 PDF is "),
            "two copies, one document: {said}"
        );
        assert!(said.ends_with("One is archive/plans.pdf"), "{said}");
        Ok(())
    }
}
