//! The remote images a person let an email load, fetched into this
//! source's own blob store, so its documents link the copy and its
//! sender's host is asked once.
//!
//! Every method runs this after its own download. First it lists the
//! remote images of each email whose `.eml` it holds and has not read
//! for them (`email_remote_media`, `email_remote_scans`). Then it fetches
//! the ones an allow row covers (`app_schema::remote_media::covering`: a
//! URL, its host, the email's thread's document, or the whole source)
//! through `datalib_remote_fetch`, which reaches only public addresses
//! and keeps only media. An image nobody let load is listed and never
//! fetched.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::{covering, Loading};
use async_trait::async_trait;
use datalib_etl::control::DownloadControl;
use datalib_etl::raw_store::Sealer;
use datalib_etl::run_problems;
use datalib_etl_web::owed::{self, BatchError, Fetched, Fetcher, Listed, Outcome};
use datalib_etl_web::owed_files::{self, File, Got, HeldFiles};
use datalib_problems::Reason;
use datalib_remote_fetch::{fetch, host_key, Refusal, RemotePolicy, MAX_BYTES};
use datalib_sql::sql;
use sqlx::{Row, Sqlite, Transaction};

use super::db::RawDb;
use super::schema_raw::{RemoteMediaRow, REMOTE_MEDIA};

/// `.eml` files read for their images per transaction.
const SCAN_BATCH: i64 = 200;
const FETCHES_AT_ONCE: usize = 4;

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
    let mut s = Summary {
        scanned: list(o.db).await?,
        ..Summary::default()
    };
    let owed = owed_urls(&o).await?;
    s.owed = owed.len();
    if owed.is_empty() || o.control.stop.requested() {
        return Ok(s);
    }
    let held: HeldFiles = Mutex::new(held_urls(o.db).await?);
    let fetcher = ImageFetcher {
        db: o.db,
        urls: owed
            .iter()
            .map(|(id, url)| (id.clone(), url.clone()))
            .collect(),
        max_bytes: o
            .blob_size_limit_bytes
            .map_or(MAX_BYTES, |l| (l as usize).min(MAX_BYTES)),
        held: &held,
        policy: o.policy,
    };
    let listed: Vec<Listed> = owed
        .into_keys()
        .map(|id| Listed::new(id, None::<String>))
        .collect();
    let drained =
        run_problems::collecting_sealed(o.db.pool(), &o.control.stop, o.sealer, |found| {
            let fetcher = &fetcher;
            async move {
                let the_loop = owed::Loop {
                    pool: o.db.pool(),
                    table: REMOTE_MEDIA,
                    phase: "remote images",
                    stop: &o.control.stop,
                    found: &found,
                    sealer: o.sealer,
                    batch: 1,
                    concurrency: FETCHES_AT_ONCE,
                    flush: 16,
                    flush_bytes: 32 << 20,
                    failures_in_a_row: 0,
                };
                owed::drain(&the_loop, listed, fetcher).await
            }
        })
        .await?;
    s.fetched = drained.got;
    s.failed = drained.failed;
    Ok(s)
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
            for url in urls {
                let edge = RemoteMediaRow::new(email_id, url);
                sql!(
                    "email.remote_images.insert_edge",
                    "INSERT INTO email_remote_media (id, email_id, url, blake3)
                     VALUES (?, ?, ?, NULL) ON CONFLICT(id) DO NOTHING"
                )
                .query()
                .bind(&edge.id)
                .bind(&edge.email_id)
                .bind(&edge.url)
                .execute(&mut *tx)
                .await?;
            }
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
        for url in super::remote_refs::urls(&html) {
            if !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

/// `edge id → URL` of each listed image the store does not hold that an
/// allow row covers.
async fn owed_urls(o: &Options<'_>) -> Result<std::collections::BTreeMap<String, String>> {
    if o.allows.is_empty() {
        return Ok(Default::default());
    }
    let rows = sql!(
        "email.remote_images.list_unheld",
        "SELECT r.id, r.url, e.account_id, e.thread_id
           FROM email_remote_media r JOIN emails e ON e.id = r.email_id
          WHERE r.blake3 IS NULL"
    )
    .query()
    .fetch_all(o.db.pool())
    .await
    .context("list the remote images not held")?;
    let mut out = std::collections::BTreeMap::new();
    for row in rows {
        let (id, url): (String, String) = (row.try_get("id")?, row.try_get("url")?);
        let (account, thread): (String, String) =
            (row.try_get("account_id")?, row.try_get("thread_id")?);
        let document = super::ids::thread(o.source_id, &account, &thread).uuid;
        let host = url::Url::parse(&url)
            .map(|u| host_key(&u))
            .unwrap_or_default();
        let what = Loading {
            url: &url,
            host: &host,
            document: Some(&document),
            source: Some(o.source_id),
        };
        if covering(&o.allows, &what).is_some() {
            out.insert(id, url);
        }
    }
    Ok(out)
}

/// `URL → blake3` of every image held, under any email.
async fn held_urls(db: &RawDb) -> Result<HashMap<String, String>> {
    let rows = sql!(
        "email.remote_images.list_held",
        "SELECT url, blake3 FROM email_remote_media WHERE blake3 IS NOT NULL"
    )
    .query()
    .fetch_all(db.pool())
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("url")?, r.try_get("blake3")?)))
        .collect()
}

struct ImageFetcher<'a> {
    db: &'a RawDb,
    urls: HashMap<String, String>,
    max_bytes: usize,
    held: &'a HeldFiles,
    policy: RemotePolicy,
}

impl ImageFetcher<'_> {
    async fn one(&self, id: &str, fresh: &mut HashSet<String>) -> Outcome<File> {
        let Some(url) = self.urls.get(id) else {
            return Outcome::Gone;
        };
        let file = |got| File {
            ref_id: url.clone(),
            got,
        };
        if let Some(blake3) = self.held.lock().unwrap().get(url).cloned() {
            return Outcome::Got(file(Got::Held(blake3)));
        }
        if fresh.contains(url) {
            return Outcome::Got(file(Got::FetchedAbove));
        }
        match fetch(url, &self.policy, self.max_bytes).await {
            Ok(got) => {
                fresh.insert(url.clone());
                Outcome::Got(file(Got::Fetched {
                    bytes: got.body,
                    content_type: Some(got.content_type),
                }))
            }
            Err(e @ Refusal::TooLarge) => Outcome::Skipped(Reason::OverSizeLimit, e.to_string()),
            // What no later run would answer differently: the edge goes,
            // and the email is not read for it again.
            Err(
                Refusal::NotHttp(_)
                | Refusal::NoHost
                | Refusal::PrivateAddress(_)
                | Refusal::NotMedia(_)
                | Refusal::TooManyRedirects
                | Refusal::UpstreamStatus(404 | 410),
            ) => Outcome::Gone,
            Err(e) => Outcome::Failed(e.logged()),
        }
    }
}

#[async_trait]
impl Fetcher<File> for ImageFetcher<'_> {
    async fn fetch(
        &self,
        batch: Vec<Listed>,
    ) -> std::result::Result<Vec<Fetched<File>>, BatchError> {
        let mut fresh = HashSet::new();
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let outcome = self.one(&listed.key, &mut fresh).await;
            out.push(Fetched { listed, outcome });
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<File>],
    ) -> Result<()> {
        owed_files::store::<RemoteMediaRow>(self.db.cas(), tx, batch, self.held).await?;
        Ok(())
    }

    fn weight(&self, content: &File) -> usize {
        content.weight()
    }
}
