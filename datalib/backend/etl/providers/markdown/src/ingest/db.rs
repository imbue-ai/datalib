//! Doltlite-backed raw store for the `markdown` provider.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::bulk::{bulk_upsert_first_seen_in_tx, bulk_upsert_in_tx};
use datalib_etl_files::deleted_files::{self, ByPath, Settled};
use datalib_etl_files::file_changes_scan::ScannedFile;
use datalib_etl_files::file_checkpoint;
use datalib_problems::{Problem, Severity};
use datalib_time::IsoOffsetTimestamp;

use super::schema_raw::{
    full_ddl, MarkdownAttachmentRow, MarkdownFileRow, MarkdownScanMetaRow, LADDER,
    MARKDOWN_DELETED_FILES, MARKDOWN_FILES,
};
use datalib_sql::sql;

pub fn db_path_for(raw_dir: &Path) -> PathBuf {
    datalib_etl::raw_layout::entities_db(raw_dir)
}

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

impl RawDb {
    /// Record where this scan ran. A root that did not move commits
    /// nothing.
    pub async fn write_scan_meta(
        &self,
        row: &MarkdownScanMetaRow,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin scan_meta tx")?;
        bulk_upsert_first_seen_in_tx(&mut tx, std::slice::from_ref(row), now)
            .await
            .context("upsert markdown_scan_meta")?;
        tx.commit().await.context("commit scan_meta tx")?;
        Ok(())
    }

    /// Store one file's note and stamp the file as read, in one
    /// transaction: a crash between the two cannot leave a stamp claiming
    /// a note that never landed. `problem` is what this read could not
    /// use, kept until the file is read again.
    pub async fn write_file(
        &self,
        row: &MarkdownFileRow,
        scope: &str,
        file: &ScannedFile,
        problem: Option<(Severity, Problem)>,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin note tx")?;
        bulk_upsert_in_tx(&mut tx, std::slice::from_ref(row), now)
            .await
            .context("upsert markdown_files")?;
        file_checkpoint::record_file_with_problem(&mut tx, scope, file, problem, now).await?;
        tx.commit().await.context("commit note tx")?;
        Ok(())
    }

    /// Store an image's bytes in the blob store, then its row and the
    /// file's stamp in one transaction: the bytes are committed before
    /// any row names them.
    pub async fn write_attachment(
        &self,
        path: &str,
        bytes: &[u8],
        content_type: Option<&str>,
        scope: &str,
        file: &ScannedFile,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let blake3 = self
            .cas()
            .put(bytes, content_type)
            .await
            .with_context(|| format!("put {path} in the blob store"))?;
        let row = MarkdownAttachmentRow::new(path, blake3);
        let mut tx = self.pool().begin().await.context("begin image tx")?;
        sql!(
            "markdown.write_attachment",
            "INSERT INTO markdown_attachments (id, owner_id, name, blake3) VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET blake3 = excluded.blake3
             WHERE blake3 IS NOT excluded.blake3"
        )
        .query()
        .bind(&row.id)
        .bind(&row.owner_id)
        .bind(&row.name)
        .bind(&row.blake3)
        .execute(&mut *tx)
        .await
        .context("write markdown_attachments")?;
        file_checkpoint::record_file_with_problem(&mut tx, scope, file, None, now).await?;
        tx.commit().await.context("commit image tx")?;
        Ok(())
    }

    /// Every note and image held, by path.
    pub async fn held(&self) -> Result<ByPath> {
        let rows: Vec<(String, String)> = sql!(
            "markdown.list_file_hashes",
            "SELECT id, blake3 FROM markdown_files
              UNION ALL
             SELECT name, blake3 FROM markdown_attachments WHERE blake3 IS NOT NULL"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("load the paths held")?;
        Ok(rows.into_iter().collect())
    }

    /// Mark the files that are gone and kept, and delete the note or image of
    /// each of the others with its sidecar row, its problems and its row in
    /// `ingested_files` — in one transaction, so a crash leaves them stamped
    /// and the next run retries. A kept file's stamp goes too, so one that
    /// comes back is read again.
    pub async fn settle(
        &self,
        scope: &str,
        settled: &Settled,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin delete tx")?;
        let gone = serde_json::to_string(&settled.delete)?;
        for sql in [
            sql!(
                "markdown.delete_files.delete_markdown_files",
                "DELETE FROM markdown_files WHERE id IN (SELECT value FROM json_each(?))"
            ),
            sql!(
                "markdown.delete_files.delete_markdown_files_bookkeeping",
                "DELETE FROM markdown_files_bookkeeping WHERE id IN (SELECT value FROM json_each(?))"
            ),
            sql!(
                "markdown.delete_files.delete_markdown_attachments",
                "DELETE FROM markdown_attachments INDEXED BY markdown_attachments_by_name
                  WHERE name IN (SELECT value FROM json_each(?))"
            ),
        ] {
            sql.query()
                .bind(&gone)
                .execute(&mut *tx)
                .await
                .context("delete notes and images")?;
        }
        let deleted: Vec<&str> = settled.delete.iter().map(String::as_str).collect();
        datalib_etl::download_problems::delete_record_problems(&mut tx, MARKDOWN_FILES, &deleted)
            .await?;
        for path in deleted
            .into_iter()
            .chain(settled.mark.keys().map(String::as_str))
        {
            file_checkpoint::delete_file_stamp(&mut tx, scope, path).await?;
        }
        deleted_files::write(&mut tx, MARKDOWN_DELETED_FILES, settled, now).await?;
        tx.commit().await.context("commit delete tx")
    }
}
