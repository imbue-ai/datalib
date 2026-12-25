//! Doltlite-backed raw store for the `perseus` provider.

use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::bulk::bulk_upsert_entity_in_tx;
use datalib_etl_files::file_changes_scan::ScannedFile;
use datalib_etl_files::file_checkpoint;
use datalib_sql::sql;
use datalib_time::IsoOffsetTimestamp;

use super::schema_raw::{full_ddl, PerseusFileRow, LADDER};

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

impl RawDb {
    /// Store a file, whose bytes are in the blob store before a row names
    /// them. One a scan read is stamped as read in the same transaction.
    pub async fn write_file(
        &self,
        name: &str,
        bytes: &[u8],
        scanned: Option<(&str, &ScannedFile, &IsoOffsetTimestamp)>,
    ) -> Result<()> {
        let blake3 = self.cas().put(bytes, Some("application/xml")).await;
        let blake3 = blake3.with_context(|| format!("put {name} in the blob store"))?;
        let row = PerseusFileRow::new(name, blake3);
        let mut tx = self.pool().begin().await.context("begin file tx")?;
        bulk_upsert_entity_in_tx(&mut tx, &[row]).await?;
        if let Some((scope, file, now)) = scanned {
            file_checkpoint::record_file_with_problem(&mut tx, scope, file, None, now).await?;
        }
        tx.commit().await.context("commit file tx")
    }

    pub async fn delete_scanned(&self, scope: &str, name: &str) -> Result<()> {
        let mut tx = self.pool().begin().await.context("begin delete tx")?;
        sql!(
            "perseus.delete_file",
            "DELETE FROM perseus_files INDEXED BY perseus_files_by_name WHERE name = ?"
        )
        .query()
        .bind(name)
        .execute(&mut *tx)
        .await
        .context("delete a file")?;
        file_checkpoint::delete_file_stamp(&mut tx, scope, name).await?;
        tx.commit().await.context("commit delete tx")
    }

    /// Builds before this store kept the files themselves in the step's own
    /// folder, `raw_dir`. Take in each the store has no row of, and delete
    /// them once it is committed, with the problems file those builds kept
    /// beside them.
    pub async fn adopt_files_in(&self, raw_dir: &Path) -> Result<usize> {
        let mut files = Vec::new();
        let listing = std::fs::read_dir(raw_dir);
        for entry in listing.with_context(|| format!("list {}", raw_dir.display()))? {
            let path = entry?.path();
            let name = path.file_name().and_then(|n| n.to_str());
            let Some(name) = name.filter(|n| n.ends_with(".xml")) else {
                continue;
            };
            if !self.holds(name).await? {
                let bytes = std::fs::read(&path);
                let bytes = bytes.with_context(|| format!("read {}", path.display()))?;
                self.write_file(name, &bytes, None).await?;
            }
            files.push(path);
        }
        if files.is_empty() {
            return Ok(0);
        }
        let said = format!("adopt {} TEI file(s) an earlier build kept", files.len());
        datalib_etl::doltlite_raw::commit_run(self.pool(), &said).await?;
        for path in files.iter().chain([&raw_dir.join("problems.sqlite")]) {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("delete {}", path.display()));
                }
                _ => {}
            }
        }
        Ok(files.len())
    }

    async fn holds(&self, name: &str) -> Result<bool> {
        let held: Option<i64> = sql!(
            "perseus.read_whether_held",
            "SELECT 1 FROM perseus_files INDEXED BY perseus_files_by_name WHERE name = ?"
        )
        .query_scalar()
        .bind(name)
        .fetch_optional(self.pool())
        .await
        .context("look a file up")?;
        Ok(held.is_some())
    }
}
