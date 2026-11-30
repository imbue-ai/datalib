//! The remote images a person let a document load, fetched into the
//! source's own blob store so its documents link the copy and the host
//! is asked once. A source lists, in a CAS edge table of its own, each
//! URL its records load from another host, keyed by that URL; it hands
//! this the ones it does not hold, each with the document it is in. This
//! keeps the ones an allow row covers (`app_schema::remote_media::covering`)
//! and fetches them through `datalib_remote_fetch`, which reaches only
//! public addresses and keeps only media.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::{covering, Loading};
use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobCas, CasEdgeRow};
use datalib_etl::control::DownloadControl;
use datalib_etl::raw_store::Sealer;
use datalib_etl::run_problems;
use datalib_problems::Reason;
use datalib_remote_fetch::{fetch, host_key, Refusal, RemotePolicy, MAX_BYTES};
use datalib_sql::{sql_id, Sql};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};

use crate::owed::{self, BatchError, Fetched, Fetcher, Listed, Outcome};
use crate::owed_files::{self, File, Got, HeldFiles};

const FETCHES_AT_ONCE: usize = 4;

/// One listed image the store does not hold: its edge, its URL, and the
/// `markdown_uuid` of the document it is in.
pub struct Unheld {
    pub id: String,
    pub url: String,
    pub document: String,
}

pub struct Options<'a> {
    pub pool: &'a SqlitePool,
    pub cas: &'a BlobCas,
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
pub struct Drained {
    /// Images a person let load that the store did not hold.
    pub owed: usize,
    pub fetched: usize,
    pub failed: usize,
}

/// `edge id → URL` of each of `unheld` an allow row covers.
pub fn owed(
    unheld: Vec<Unheld>,
    allows: &[RemoteMediaAllowRow],
    source_id: &str,
) -> BTreeMap<String, String> {
    unheld
        .into_iter()
        .filter(|u| {
            let host = url::Url::parse(&u.url)
                .map(|parsed| host_key(&parsed))
                .unwrap_or_default();
            let what = Loading {
                url: &u.url,
                host: &host,
                document: Some(&u.document),
                source: Some(source_id),
            };
            covering(allows, &what).is_some()
        })
        .map(|u| (u.id, u.url))
        .collect()
}

/// Fetches and stores, in `E`'s edges, each of `unheld` an allow row
/// covers.
pub async fn fetch_allowed<E: CasEdgeRow + Send + Sync>(
    o: &Options<'_>,
    unheld: Vec<Unheld>,
) -> Result<Drained> {
    let owed = owed(unheld, &o.allows, o.source_id);
    let mut out = Drained {
        owed: owed.len(),
        ..Drained::default()
    };
    if owed.is_empty() || o.control.stop.requested() {
        return Ok(out);
    }
    let held: HeldFiles = Mutex::new(held_urls::<E>(o.pool).await?);
    let listed: Vec<Listed> = owed
        .keys()
        .map(|id| Listed::new(id.clone(), None::<String>))
        .collect();
    let fetcher = ImageFetcher::<E> {
        cas: o.cas,
        urls: owed.into_iter().collect(),
        max_bytes: o
            .blob_size_limit_bytes
            .map_or(MAX_BYTES, |l| (l as usize).min(MAX_BYTES)),
        held: &held,
        policy: o.policy,
        edge: PhantomData,
    };
    let drained = run_problems::collecting_sealed(o.pool, &o.control.stop, o.sealer, |found| {
        let fetcher = &fetcher;
        async move {
            let the_loop = owed::Loop {
                pool: o.pool,
                table: E::TABLE,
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
    out.fetched = drained.got;
    out.failed = drained.failed;
    Ok(out)
}

/// `URL → blake3` of every image `E` holds, under any record.
async fn held_urls<E: CasEdgeRow>(pool: &SqlitePool) -> Result<HashMap<String, String>> {
    // Audited: the table and column are `E`'s `&'static str` constants.
    let rows = Sql::dynamic(
        sql_id!("etl_web.remote_images.list_held"),
        format!(
            "SELECT {url} AS url, blake3 FROM {table} WHERE blake3 IS NOT NULL",
            url = E::REF_COLUMN,
            table = E::TABLE
        ),
    )
    .query()
    .fetch_all(pool)
    .await
    .with_context(|| format!("list the remote images {} holds", E::TABLE))?;
    rows.iter()
        .map(|r| Ok((r.try_get("url")?, r.try_get("blake3")?)))
        .collect()
}

struct ImageFetcher<'a, E> {
    cas: &'a BlobCas,
    urls: HashMap<String, String>,
    max_bytes: usize,
    held: &'a HeldFiles,
    policy: RemotePolicy,
    edge: PhantomData<E>,
}

impl<E> ImageFetcher<'_, E> {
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
            // and the record is not read for it again.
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
impl<E: CasEdgeRow + Send + Sync> Fetcher<File> for ImageFetcher<'_, E> {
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
        owed_files::store::<E>(self.cas, tx, batch, self.held).await?;
        Ok(())
    }

    fn weight(&self, content: &File) -> usize {
        content.weight()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_schema::remote_media::AllowScope;

    fn allow(scope: AllowScope, key: &str) -> RemoteMediaAllowRow {
        RemoteMediaAllowRow {
            allow_uuid: format!("{}:{key}", scope.as_str()),
            scope: scope.as_str().to_string(),
            key: key.to_string(),
            created_at_utc: String::new(),
            tz_offset: None,
        }
    }

    fn unheld(id: &str, url: &str, document: &str) -> Unheld {
        Unheld {
            id: id.into(),
            url: url.into(),
            document: document.into(),
        }
    }

    /// An image is owed only where a row covers it: its URL, its host,
    /// its document, or the whole source. Nothing is owed with no rows.
    #[test]
    fn only_what_a_row_covers_is_owed() {
        let listed = || {
            vec![
                unheld("e1", "https://cdn.example/a.png", "doc-1"),
                unheld("e2", "https://other.example/b.png", "doc-1"),
                unheld("e3", "https://other.example/c.png", "doc-2"),
                unheld("e4", "https://third.example/d.png", "doc-3"),
            ]
        };
        let keys = |rows: &[RemoteMediaAllowRow]| -> Vec<String> {
            owed(listed(), rows, "mail").into_keys().collect()
        };
        assert!(keys(&[]).is_empty());
        assert_eq!(keys(&[allow(AllowScope::Host, "cdn.example")]), ["e1"]);
        assert_eq!(keys(&[allow(AllowScope::Document, "doc-1")]), ["e1", "e2"]);
        assert_eq!(
            keys(&[allow(AllowScope::Url, "https://other.example/c.png")]),
            ["e3"]
        );
        assert_eq!(keys(&[allow(AllowScope::Source, "mail")]).len(), 4);
        assert!(keys(&[allow(AllowScope::Source, "other-mail")]).is_empty());
    }
}
