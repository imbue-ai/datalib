//! The remote media a person let a page load, fetched after the download
//! (`datalib_etl_web::remote_media`). A `document` allow row is judged by
//! the page's own document.

use std::collections::HashMap;

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use datalib_etl::control::DownloadControl;
use datalib_etl::raw_store::Sealer;
use datalib_etl_web::remote_media::{fetch_allowed, Options, Summary};
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::sql;

use super::db::RawDb;
use super::schema_raw::NotionRemoteMediaRow;

pub async fn fetch(
    db: &RawDb,
    source_id: &str,
    allows: &[RemoteMediaAllowRow],
    policy: RemotePolicy,
    control: &DownloadControl,
    sealer: Option<&Sealer>,
) -> Result<Summary> {
    let documents = if allows.is_empty() {
        HashMap::new()
    } else {
        unheld_pages(db, source_id).await?
    };
    fetch_allowed::<NotionRemoteMediaRow>(
        Options {
            pool: db.pool(),
            cas: db.cas(),
            source_id,
            allows,
            blob_size_limit_bytes: None,
            policy,
            control,
            sealer,
        },
        |page_id| documents.get(page_id).cloned(),
    )
    .await
}

/// `page id → its document` of each page with media the store does not
/// hold.
async fn unheld_pages(db: &RawDb, source_id: &str) -> Result<HashMap<String, String>> {
    let rows: Vec<(String, Option<String>)> = sql!(
        "notion.remote_media.list_unheld_pages",
        "SELECT DISTINCT t.id, t.created_time
           FROM notion_remote_media r JOIN tree t ON t.id = r.page_id
          WHERE r.blake3 IS NULL"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("list the pages of the remote media not held")?;
    Ok(rows
        .into_iter()
        .map(|(id, created)| {
            let uuid = super::ids::page(source_id, &id, created.as_deref()).uuid;
            (id, uuid)
        })
        .collect())
}
