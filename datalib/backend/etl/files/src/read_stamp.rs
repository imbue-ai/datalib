//! Whether a source that reads its whole input or none of it would read
//! anything new: every input file and the settings the read depends on,
//! compared with what its last complete read saw. The files are kept in
//! the store's `ingested_files` under one scope, and the settings in
//! `read_settings` under the same; README.md § "Skipping a whole read".

use anyhow::{Context, Result};
use datalib_sql::sql;
use sqlx::SqlitePool;

use crate::file_changes_scan::{FileScanCursor, Scan, ScannedFile};
use crate::file_checkpoint;

/// The settings a scope's last complete read used, as the source wrote
/// them, and when that read finished.
pub const READ_SETTINGS_DDL: &str = "CREATE TABLE IF NOT EXISTS read_settings (
    scope TEXT PRIMARY KEY,
    settings TEXT NOT NULL,
    last_finished_at_utc TEXT NOT NULL,
    tz_offset TEXT NULL
)";

pub struct ReadStamp {
    scope: &'static str,
    rows: Vec<ScannedFile>,
    settings: String,
}

impl ReadStamp {
    /// `None` when the scan could not see every file: an input part of
    /// which cannot be read is never the one last read.
    pub fn of(scope: &'static str, scan: &Scan, settings: &str) -> Option<Self> {
        if !scan.errors.is_empty() || !scan.unreadable.is_empty() {
            return None;
        }
        Some(Self {
            scope,
            rows: scan.files.clone(),
            settings: settings.to_string(),
        })
    }

    /// Whether the last complete read saw exactly these files with these
    /// settings.
    pub async fn is_current(&self, pool: &SqlitePool) -> Result<bool> {
        let read = file_checkpoint::load_cursor(pool, self.scope).await?;
        let now: FileScanCursor = self
            .rows
            .iter()
            .map(|f| (f.rel.clone(), f.blake3))
            .collect();
        let settings: Option<String> = sql!(
            "etl.files.read_stamp.read_settings",
            "SELECT settings FROM read_settings WHERE scope = ?"
        )
        .query_scalar()
        .bind(self.scope)
        .fetch_optional(pool)
        .await
        .context("read the last read's settings")?;
        Ok(read == now && settings.as_deref() == Some(self.settings.as_str()))
    }

    /// Call only after a read that finished: stopped, or with a file or a
    /// record it could not read, it would vouch for what it never stored.
    pub async fn record(
        &self,
        pool: &SqlitePool,
        now: &datalib_time::IsoOffsetTimestamp,
    ) -> Result<()> {
        let held = file_checkpoint::load_cursor(pool, self.scope).await?;
        let mut tx = pool.begin().await.context("begin read stamp tx")?;
        for rel in held.keys() {
            if !self.rows.iter().any(|f| &f.rel == rel) {
                file_checkpoint::delete_file_stamp(&mut tx, self.scope, rel).await?;
            }
        }
        for f in &self.rows {
            file_checkpoint::record_file(&mut tx, self.scope, f, now).await?;
        }
        let (at_utc, tz_offset) = now.to_utc_and_offset();
        sql!(
            "etl.files.read_stamp.record_settings",
            "INSERT INTO read_settings (scope, settings, last_finished_at_utc, tz_offset)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(scope) DO UPDATE SET settings = excluded.settings,
                 last_finished_at_utc = excluded.last_finished_at_utc,
                 tz_offset = excluded.tz_offset"
        )
        .query()
        .bind(self.scope)
        .bind(&self.settings)
        .bind(at_utc)
        .bind(tz_offset)
        .execute(&mut *tx)
        .await
        .context("record the read's settings")?;
        tx.commit().await.context("commit read stamp tx")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_changes_scan::{self, ScanOptions};
    use crate::fingerprint_cache::FingerprintCache;
    use std::path::Path;

    use datalib_sql::{test_sql_id, Sql};
    const SCOPE: &str = "test/read";

    async fn pool(dir: &Path) -> SqlitePool {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.join("store.sqlite"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap();
        for ddl in [
            crate::file_checkpoint::INGESTED_FILES_DDL,
            READ_SETTINGS_DDL,
            datalib_etl::doltlite_raw::PROBLEMS_DDL,
        ]
        .into_iter()
        .chain(
            datalib_etl::doltlite_raw::SHARED_LOOKUP_INDEXES
                .iter()
                .copied(),
        ) {
            Sql::dynamic(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        pool
    }

    async fn stamp(cache: &FingerprintCache, input: &Path, settings: &str) -> ReadStamp {
        let scan = file_changes_scan::scan(cache, input, &ScanOptions::default(), |_| true)
            .await
            .unwrap();
        ReadStamp::of(SCOPE, &scan, settings).unwrap()
    }

    /// Current only once recorded, and only for the same bytes, the same
    /// files and the same settings.
    #[tokio::test]
    async fn current_means_same_files_same_bytes_same_settings() {
        let work = tempfile::tempdir().unwrap();
        let input = work.path().join("in");
        std::fs::create_dir(&input).unwrap();
        std::fs::write(input.join("a.mbox"), "one").unwrap();
        let cache = FingerprintCache::open(&work.path().join("cache.sqlite"))
            .await
            .unwrap();
        let pool = pool(work.path()).await;

        let first = stamp(&cache, &input, "labels=[]").await;
        assert!(!first.is_current(&pool).await.unwrap(), "never read");
        first
            .record(&pool, &datalib_time::IsoOffsetTimestamp::now_local())
            .await
            .unwrap();
        assert!(stamp(&cache, &input, "labels=[]")
            .await
            .is_current(&pool)
            .await
            .unwrap());
        assert!(
            !stamp(&cache, &input, "labels=[Inbox]")
                .await
                .is_current(&pool)
                .await
                .unwrap(),
            "settings changed"
        );

        std::fs::write(input.join("b.mbox"), "two").unwrap();
        let added = stamp(&cache, &input, "labels=[]").await;
        assert!(!added.is_current(&pool).await.unwrap(), "a file added");
        added
            .record(&pool, &datalib_time::IsoOffsetTimestamp::now_local())
            .await
            .unwrap();

        std::fs::remove_file(input.join("b.mbox")).unwrap();
        let removed = stamp(&cache, &input, "labels=[]").await;
        assert!(!removed.is_current(&pool).await.unwrap(), "a file removed");
        removed
            .record(&pool, &datalib_time::IsoOffsetTimestamp::now_local())
            .await
            .unwrap();
        assert!(removed.is_current(&pool).await.unwrap());

        std::fs::write(input.join("a.mbox"), "ONE").unwrap();
        assert!(
            !stamp(&cache, &input, "labels=[]")
                .await
                .is_current(&pool)
                .await
                .unwrap(),
            "a file rewritten"
        );
    }
}
