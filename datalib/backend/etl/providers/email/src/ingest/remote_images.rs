//! The remote images a person let an email load, fetched into this
//! source's own blob store, so its documents link the copy and its
//! sender's host is asked once.
//!
//! Every method runs this after its own download. First it lists the
//! remote images of each email whose `.eml` it holds and has not read
//! for them (`email_remote_media`, `email_remote_scans`). Then it fetches
//! the ones a person let load (`datalib_etl_web::remote_media`), judging
//! a `document` allow row by the email's thread ([`unheld_threads`]).

use std::collections::HashMap;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl::remote_media::{self, Text};
use datalib_sql::sql;
use sqlx::Row;

use super::db::RawDb;
use super::schema_raw::RemoteMediaRow;

/// `.eml` files read for their images per transaction.
const SCAN_BATCH: i64 = 200;

/// `email id → its thread's document` of each email with an image the
/// store does not hold, which a `document` allow row is judged by.
pub async fn unheld_threads(db: &RawDb, source_id: &str) -> Result<HashMap<String, String>> {
    let rows = sql!(
        "email.remote_images.list_unheld_threads",
        "SELECT DISTINCT e.id, e.account_id, e.thread_id
           FROM email_remote_media r JOIN emails e ON e.id = r.owner_id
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
/// for them, a batch per transaction, saying on the step's status line how
/// far it has got. How many emails it read.
pub async fn list(db: &RawDb, progress: &Progress) -> Result<usize> {
    let owed: i64 = sql!(
        "email.remote_images.count_unread_emls",
        "SELECT count(*) FROM email_blobs b INDEXED BY email_blobs_by_owner_id
          WHERE b.blake3 IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM email_remote_scans s
                             WHERE s.email_id = b.owner_id AND s.eml_blake3 = b.blake3)"
    )
    .query_scalar()
    .fetch_one(db.pool())
    .await
    .context("count the emails not yet read for remote images")?;
    let mut scanned = 0;
    // Each batch starts after the last email of the one before: started
    // from the first, every batch walks past all those already read, and
    // the pass grows with the square of the store. An email has one `.eml`
    // edge, so `owner_id` alone orders the walk.
    let mut after = String::new();
    loop {
        let unread = sql!(
            "email.remote_images.list_unread_emls",
            "SELECT b.owner_id, b.blake3 FROM email_blobs b INDEXED BY email_blobs_by_owner_id
              WHERE b.owner_id > ?
                AND b.blake3 IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM email_remote_scans s
                                 WHERE s.email_id = b.owner_id AND s.eml_blake3 = b.blake3)
              ORDER BY b.owner_id LIMIT ?"
        )
        .query()
        .bind(&after)
        .bind(SCAN_BATCH)
        .fetch_all(db.pool())
        .await
        .context("list the emails not yet read for remote images")?;
        let Some(last) = unread.last() else {
            return Ok(scanned);
        };
        after = last.try_get("owner_id")?;
        let mut found: Vec<(String, String, Vec<String>)> = Vec::with_capacity(unread.len());
        for row in &unread {
            let email_id: String = row.try_get("owner_id")?;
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
        progress.set_message(&format!(
            "reading emails for remote images: {scanned} of {owed}"
        ));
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
