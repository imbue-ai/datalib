//! Doltlite-backed raw store for the `markdown` provider.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::Row;

use datalib_etl::bulk::{bulk_upsert_first_seen_in_tx, bulk_upsert_in_tx};
use datalib_etl_files::file_changes_scan::ScannedFile;
use datalib_etl_files::file_checkpoint;
use datalib_problems::{Outcome, Problem};
use datalib_time::IsoOffsetTimestamp;

use super::schema_raw::{
    full_ddl, MarkdownAttachmentRow, MarkdownFileRow, MarkdownScanMetaRow, LADDER, MARKDOWN_FILES,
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
        problem: Option<(Outcome, Problem)>,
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

    /// Delete the note or image of a file that is gone, with its sidecar row, its
    /// problems and its row in `ingested_files` — in one transaction, so a
    /// crash leaves the file stamped and the next run retries.
    pub async fn delete_file(&self, scope: &str, rel: &str) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin delete tx")?;
        for sql in [
            sql!(
                "markdown.delete_file.delete_markdown_files",
                "DELETE FROM markdown_files WHERE id = ?"
            ),
            sql!(
                "markdown.delete_file.delete_markdown_files_bookkeeping",
                "DELETE FROM markdown_files_bookkeeping WHERE id = ?"
            ),
            sql!(
                "markdown.delete_file.delete_markdown_attachments",
                "DELETE FROM markdown_attachments INDEXED BY markdown_attachments_by_name
                  WHERE name = ?"
            ),
        ] {
            sql.query()
                .bind(rel)
                .execute(&mut *tx)
                .await
                .context("delete a note or an image")?;
        }
        datalib_etl::download_problems::delete_record_problems(&mut tx, MARKDOWN_FILES, &[rel])
            .await?;
        file_checkpoint::delete_file_stamp(&mut tx, scope, rel).await?;
        tx.commit().await.context("commit delete tx")?;
        Ok(())
    }

    /// The scan's root, as the config names it, and the
    /// `markdown_scan_meta` row it came from: every rendered note reads
    /// it, since its link to the file on disk is built from that root.
    pub async fn scan_root(&self) -> Result<Option<(String, PathBuf)>> {
        let row = sql!(
            "markdown.read_scan_root",
            "SELECT id, root FROM markdown_scan_meta ORDER BY id LIMIT 1"
        )
        .query()
        .fetch_optional(self.pool())
        .await
        .context("read markdown_scan_meta")?;
        Ok(row.map(|r| {
            (
                r.get::<String, _>("id"),
                PathBuf::from(r.get::<String, _>("root")),
            )
        }))
    }

    /// The path of every note, and of every image with the BLAKE3 its
    /// bytes are kept under, each in path order.
    pub async fn paths(&self) -> Result<(Vec<String>, Vec<(String, Option<String>)>)> {
        let notes = sql!(
            "markdown.list_note_paths",
            "SELECT id FROM markdown_files ORDER BY id"
        )
        .query_scalar()
        .fetch_all(self.pool())
        .await
        .context("read markdown_files' paths")?;
        let images = sql!(
            "markdown.list_image_paths",
            "SELECT name, blake3 FROM markdown_attachments INDEXED BY markdown_attachments_by_name
              ORDER BY name"
        )
        .query_as()
        .fetch_all(self.pool())
        .await
        .context("read markdown_attachments' paths")?;
        Ok((notes, images))
    }

    /// The image rows `ids` name, those still held.
    pub async fn attachments(&self, ids: &[String]) -> Result<Vec<MarkdownAttachmentRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sql!(
            "markdown.list_attachments_named",
            "SELECT id, owner_id, name, blake3 FROM markdown_attachments
              WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id"
        )
        .query()
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool())
        .await
        .context("read markdown_attachments")?;
        Ok(rows
            .into_iter()
            .map(|r| MarkdownAttachmentRow {
                id: r.get("id"),
                owner_id: r.get("owner_id"),
                name: r.get("name"),
                blake3: r.get("blake3"),
            })
            .collect())
    }

    /// The notes whose text, ASCII-lowercased, holds any of `words`.
    pub async fn notes_mentioning(&self, words: &[String]) -> Result<Vec<String>> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        sql!(
            "markdown.list_notes_mentioning",
            "SELECT id FROM markdown_files
              WHERE EXISTS (SELECT 1 FROM json_each(?)
                             WHERE instr(lower(markdown_files.text), value) > 0)"
        )
        .query_scalar()
        .bind(serde_json::to_string(words)?)
        .fetch_all(self.pool())
        .await
        .context("find the notes that mention a name")
    }

    /// Every stored note, or the ones `only` names, in path order.
    pub async fn notes(&self, only: Option<&HashSet<String>>) -> Result<Vec<MarkdownFileRow>> {
        let rows = match only {
            None => sql!(
                "markdown.list_notes",
                "SELECT id, blake3, size_bytes, modified_at, text FROM markdown_files ORDER BY id"
            )
            .query()
            .fetch_all(self.pool())
            .await
            .context("read markdown_files")?,
            Some(ids) => {
                let mut ids: Vec<&String> = ids.iter().collect();
                ids.sort();
                sql!(
                    "markdown.list_notes_named",
                    "SELECT id, blake3, size_bytes, modified_at, text FROM markdown_files
                      WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id"
                )
                .query()
                .bind(serde_json::to_string(&ids)?)
                .fetch_all(self.pool())
                .await
                .context("read markdown_files")?
            }
        };
        Ok(rows
            .into_iter()
            .map(|r| MarkdownFileRow {
                id: r.get("id"),
                blake3: r.get("blake3"),
                size_bytes: r.get("size_bytes"),
                modified_at: r.get("modified_at"),
                text: r.get("text"),
            })
            .collect())
    }
}
