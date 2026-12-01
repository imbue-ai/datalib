//! The remote images a person let an email load, fetched into this
//! source's own blob store, so its documents link the copy and its
//! sender's host is asked once.
//!
//! Every method runs this after its own download. First it lists the
//! remote images of each email whose `.eml` it holds and has not read
//! for them (`email_remote_media`, `email_remote_scans`). Then it fetches
//! the ones a person let load (`datalib_etl_web::remote_media`, which
//! judges a `document` allow row by the email's thread).

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use datalib_etl::control::DownloadControl;
use datalib_etl::raw_store::Sealer;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_web::remote_media as fetch_media;
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::sql;
use sqlx::Row;

use super::db::RawDb;
use super::schema_raw::RemoteMediaRow;

/// `.eml` files read for their images per transaction.
const SCAN_BATCH: i64 = 200;

pub struct Options<'a> {
    pub db: &'a RawDb,
    pub source_id: &'a str,
    pub allows: Arc<Vec<RemoteMediaAllowRow>>,
    pub blob_size_limit_bytes: Option<u64>,
    /// `RemotePolicy::current()` but in a test whose stand-in host is on
    /// this machine.
    pub policy: RemotePolicy,
    pub control: &'a DownloadControl,
    pub sealer: Option<&'a Sealer>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Emails read for their remote images this run.
    pub scanned: usize,
    /// Images a person let load that the store did not hold.
    pub owed: usize,
    pub fetched: usize,
    pub failed: usize,
}

impl Summary {
    pub fn line(&self) -> String {
        format!(
            "remote_images(scanned={} owed={} fetched={} failed={})",
            self.scanned, self.owed, self.fetched, self.failed
        )
    }
}

pub async fn fetch_allowed(o: Options<'_>) -> Result<Summary> {
    let scanned = list(o.db).await?;
    let threads = if o.allows.is_empty() {
        HashMap::new()
    } else {
        unheld_threads(o.db, o.source_id).await?
    };
    let fetched = fetch_media::fetch_allowed::<RemoteMediaRow>(
        fetch_media::Options {
            pool: o.db.pool(),
            cas: o.db.cas(),
            source_id: o.source_id,
            allows: &o.allows,
            blob_size_limit_bytes: o.blob_size_limit_bytes,
            policy: o.policy,
            control: o.control,
            sealer: o.sealer,
        },
        |email_id| threads.get(email_id).cloned(),
    )
    .await?;
    Ok(Summary {
        scanned,
        owed: fetched.owed,
        fetched: fetched.fetched,
        failed: fetched.failed,
    })
}

/// `email id → its thread's document` of each email with an image the
/// store does not hold, which a `document` allow row is judged by.
async fn unheld_threads(db: &RawDb, source_id: &str) -> Result<HashMap<String, String>> {
    let rows = sql!(
        "email.remote_images.list_unheld_threads",
        "SELECT DISTINCT e.id, e.account_id, e.thread_id
           FROM email_remote_media r JOIN emails e ON e.id = r.email_id
          WHERE r.blake3 IS NULL"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("list the threads of the remote images not held")?;
    rows.iter()
        .map(|row| {
            let (account, thread): (String, String) =
                (row.try_get("account_id")?, row.try_get("thread_id")?);
            Ok((
                row.try_get("id")?,
                super::ids::thread(source_id, &account, &thread).uuid,
            ))
        })
        .collect()
}

/// Lists the remote images of every email whose held `.eml` was not read
/// for them, a batch per transaction. How many emails it read.
async fn list(db: &RawDb) -> Result<usize> {
    let mut scanned = 0;
    loop {
        let unread = sql!(
            "email.remote_images.list_unread_emls",
            "SELECT b.email_id, b.blake3 FROM email_blobs b
              WHERE b.blake3 IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM email_remote_scans s
                                 WHERE s.email_id = b.email_id AND s.eml_blake3 = b.blake3)
              ORDER BY b.email_id LIMIT ?"
        )
        .query()
        .bind(SCAN_BATCH)
        .fetch_all(db.pool())
        .await
        .context("list the emails not yet read for remote images")?;
        if unread.is_empty() {
            return Ok(scanned);
        }
        let mut found: Vec<(String, String, Vec<String>)> = Vec::with_capacity(unread.len());
        for row in &unread {
            let email_id: String = row.try_get("email_id")?;
            let blake3: String = row.try_get("blake3")?;
            let urls = match db.cas().get(&blake3).await? {
                Some(eml) => urls_of(&eml.bytes),
                None => Vec::new(),
            };
            found.push((email_id, blake3, urls));
        }
        let mut tx = db.pool().begin().await?;
        for (email_id, blake3, urls) in &found {
            remote_media::list::<RemoteMediaRow>(&mut tx, email_id, urls, true).await?;
            sql!(
                "email.remote_images.mark_read",
                "INSERT INTO email_remote_scans (email_id, eml_blake3) VALUES (?, ?)
                 ON CONFLICT(email_id) DO UPDATE SET eml_blake3 = excluded.eml_blake3"
            )
            .query()
            .bind(email_id)
            .bind(blake3)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        scanned += found.len();
    }
}

/// The remote URLs an `.eml`'s HTML parts load.
pub fn urls_of(eml: &[u8]) -> Vec<String> {
    let Some(msg) = mail_parser::MessageParser::default().parse(eml) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for html in msg.html_bodies() {
        for url in remote_media::urls(Text::Html, &html) {
            if !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}
