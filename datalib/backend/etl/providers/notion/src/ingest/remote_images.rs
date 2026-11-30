//! The images, videos and sounds a page's body loads from a host other
//! than Notion's, fetched into this source's blob store once a person
//! lets them load. Notion's own uploads are attachments, owed by the
//! download whatever anyone allows; these are what a page embeds from
//! elsewhere.
//!
//! Each run ends with one pass. It lists the remote images of every held
//! body not read at its held version (`notion_remote_media`,
//! `notion_remote_scans`), then hands the ones it does not hold, each with
//! its page's document, to `datalib_etl_web::remote_images`, which fetches
//! what an allow row covers. Render points each held one at its copy
//! through the same bundle as an attachment.

use std::sync::{Arc, LazyLock};

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use datalib_etl::control::DownloadControl;
use datalib_etl::raw_store::Sealer;
use datalib_etl_web::remote_images::{self, Unheld};
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::sql;
use regex::Regex;
use sqlx::Row;

use super::db::RawDb;
use super::schema_raw::NotionRemoteMediaRow;
use super::slots::is_slot;

/// Bodies read for their images per transaction.
const SCAN_BATCH: i64 = 200;

static IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\((https?://[^)\s]+)\)").unwrap());
static PLAYER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<(?:video|audio)\b[^>]*?\ssrc="(https?://[^"]+)""#).unwrap());

/// The remote URLs `markdown` loads when it is shown, as it writes them:
/// an image's, a video's or a sound's, not a Notion upload's slot. A link
/// or an embed loads nothing until it is followed.
pub fn urls(markdown: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in IMAGE
        .captures_iter(markdown)
        .chain(PLAYER.captures_iter(markdown))
    {
        let url = &c[1];
        if !is_slot(url) && !out.iter().any(|u| u == url) {
            out.push(url.to_string());
        }
    }
    out
}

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
    /// Bodies read for their remote images this run.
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
    let unheld = if o.allows.is_empty() {
        Vec::new()
    } else {
        unheld(o.db, o.source_id).await?
    };
    let drained = remote_images::fetch_allowed::<NotionRemoteMediaRow>(
        &remote_images::Options {
            pool: o.db.pool(),
            cas: o.db.cas(),
            source_id: o.source_id,
            allows: o.allows,
            blob_size_limit_bytes: o.blob_size_limit_bytes,
            policy: o.policy,
            control: o.control,
            sealer: o.sealer,
        },
        unheld,
    )
    .await?;
    Ok(Summary {
        scanned,
        owed: drained.owed,
        fetched: drained.fetched,
        failed: drained.failed,
    })
}

/// Lists the remote images of every held body not read at its held
/// version, a batch per transaction. How many bodies it read.
async fn list(db: &RawDb) -> Result<usize> {
    let mut scanned = 0;
    loop {
        let unread = sql!(
            "notion.remote_images.list_unread_bodies",
            "SELECT m.id, m.markdown, b.held_version
               FROM page_markdown m LEFT JOIN page_markdown_bookkeeping b ON b.id = m.id
              WHERE NOT EXISTS (SELECT 1 FROM notion_remote_scans s
                                 WHERE s.page_id = m.id AND s.held_version IS b.held_version)
              ORDER BY m.id LIMIT ?"
        )
        .query()
        .bind(SCAN_BATCH)
        .fetch_all(db.pool())
        .await
        .context("list the bodies not yet read for remote images")?;
        if unread.is_empty() {
            return Ok(scanned);
        }
        let mut tx = db.pool().begin().await?;
        for row in &unread {
            let page_id: String = row.try_get("id")?;
            let markdown: Option<String> = row.try_get("markdown")?;
            let held_version: Option<String> = row.try_get("held_version")?;
            for url in urls(markdown.as_deref().unwrap_or_default()) {
                let edge = NotionRemoteMediaRow::new(&page_id, &url);
                sql!(
                    "notion.remote_images.insert_edge",
                    "INSERT INTO notion_remote_media (id, page_id, url, blake3)
                     VALUES (?, ?, ?, NULL) ON CONFLICT(id) DO NOTHING"
                )
                .query()
                .bind(&edge.id)
                .bind(&edge.page_id)
                .bind(&edge.url)
                .execute(&mut *tx)
                .await?;
            }
            sql!(
                "notion.remote_images.mark_read",
                "INSERT INTO notion_remote_scans (page_id, held_version) VALUES (?, ?)
                 ON CONFLICT(page_id) DO UPDATE SET held_version = excluded.held_version"
            )
            .query()
            .bind(&page_id)
            .bind(&held_version)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        scanned += unread.len();
    }
}

/// Each listed image the store does not hold, with its page's document.
async fn unheld(db: &RawDb, source_id: &str) -> Result<Vec<Unheld>> {
    let rows = sql!(
        "notion.remote_images.list_unheld",
        "SELECT r.id, r.url, r.page_id, p.created_time
           FROM notion_remote_media r JOIN pages p ON p.id = r.page_id
          WHERE r.blake3 IS NULL"
    )
    .query()
    .fetch_all(db.pool())
    .await
    .context("list the remote images not held")?;
    rows.iter()
        .map(|row| {
            let page_id: String = row.try_get("page_id")?;
            let created: Option<String> = row.try_get("created_time")?;
            Ok(Unheld {
                id: row.try_get("id")?,
                url: row.try_get("url")?,
                document: super::ids::page(source_id, &page_id, created.as_deref()).uuid,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a body loads from elsewhere: an image, a video, a sound. Not a
    /// Notion upload, a link, or an embed, which load nothing until followed.
    #[test]
    fn a_body_loads_its_images_and_players_not_its_links() {
        let body = "# Away team\n\
            ![shield](https://cdn.example/shield.png)\n\
            ![upload](https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/9c/scan.png)\n\
            [the log](https://cdn.example/log.txt)\n\
            <video src=\"https://cdn.example/drill.mp4\"></video>\n\
            <audio src=\"https://cdn.example/hail.ogg\"></audio>\n\
            <embed src=\"https://www.youtube.com/watch?v=x\"></embed>\n\
            ![shield again](https://cdn.example/shield.png)";
        assert_eq!(
            urls(body),
            [
                "https://cdn.example/shield.png",
                "https://cdn.example/drill.mp4",
                "https://cdn.example/hail.ogg",
            ]
        );
    }
}
