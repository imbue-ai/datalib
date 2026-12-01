//! The remote media a person let a source's documents load, fetched into
//! that source's own blob store, so a page links the copy by its key and
//! the media's host is asked once. Every source that lists its documents'
//! references (`datalib_etl::remote_media::list`) runs this after its own
//! download, over its `<source>_remote_media` edge table.
//!
//! An edge without bytes whose URL an allow row covers (the URL, its host,
//! the document it is in, or the whole source:
//! `app_schema::remote_media::covering`) is owed, and is fetched through
//! `datalib_remote_fetch`, which reaches only public addresses and keeps
//! only media. A reference nobody let load is listed and never fetched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::{covering, Loading};
use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobCas, CasEdgeRow};
use datalib_etl::control::DownloadControl;
use datalib_etl::processor::RunCtx;
use datalib_etl::raw_store::Sealer;
use datalib_etl::run_problems;
use datalib_problems::Reason;
use datalib_remote_fetch::{fetch, host_key, Refusal, RemotePolicy, MAX_BYTES};
use datalib_sql::{sql_id, Sql};
use sqlx::{Row, Sqlite, SqlitePool, Transaction};

use crate::owed::{self, BatchError, Fetched, Fetcher, Listed, Outcome};
use crate::owed_files::{self, File, Got, HeldFiles};

const FETCHES_AT_ONCE: usize = 4;

pub struct Options<'a> {
    pub pool: &'a SqlitePool,
    pub cas: &'a BlobCas,
    pub source_id: &'a str,
    pub allows: &'a [RemoteMediaAllowRow],
    pub blob_size_limit_bytes: Option<u64>,
    /// `RemotePolicy::current()` but in a test whose stand-in host is on
    /// this machine.
    pub policy: RemotePolicy,
    pub control: &'a DownloadControl,
    pub sealer: Option<&'a Sealer>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Media a person let load that the store did not hold.
    pub owed: usize,
    pub fetched: usize,
    pub failed: usize,
}

impl Summary {
    pub fn line(&self) -> String {
        format!(
            "remote_media(owed={} fetched={} failed={})",
            self.owed, self.fetched, self.failed
        )
    }
}

/// Fetches every edge of `E` an allow row covers that holds no bytes.
/// `document_of` names the document an edge's owner is rendered in, which
/// a `document` row is judged by.
pub async fn fetch_allowed<E: CasEdgeRow>(
    o: Options<'_>,
    document_of: impl Fn(&str) -> Option<String>,
) -> Result<Summary> {
    let owed = owed_urls::<E>(&o, &document_of).await?;
    let mut s = Summary {
        owed: owed.len(),
        ..Summary::default()
    };
    if owed.is_empty() || o.control.stop.requested() {
        return Ok(s);
    }
    let held: HeldFiles = Mutex::new(held_urls::<E>(o.pool).await?);
    let fetcher = MediaFetcher::<E> {
        cas: o.cas,
        urls: owed
            .iter()
            .map(|(id, url)| (id.clone(), url.clone()))
            .collect(),
        max_bytes: o
            .blob_size_limit_bytes
            .map_or(MAX_BYTES, |l| (l as usize).min(MAX_BYTES)),
        held: &held,
        policy: o.policy,
        edge: std::marker::PhantomData,
    };
    let listed: Vec<Listed> = owed
        .into_keys()
        .map(|id| Listed::new(id, None::<String>))
        .collect();
    let drained = run_problems::collecting_sealed(o.pool, &o.control.stop, o.sealer, |found| {
        let fetcher = &fetcher;
        async move {
            let the_loop = owed::Loop {
                pool: o.pool,
                table: E::TABLE,
                phase: "remote media",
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

/// [`fetch_allowed`] as a download step runs it, from what its run holds:
/// the source, the allow rows, the stop flag.
pub async fn fetch_in_run<E: CasEdgeRow>(
    pool: &SqlitePool,
    cas: &BlobCas,
    ctx: &RunCtx<'_>,
    sealer: Option<&Sealer>,
    document_of: impl Fn(&str) -> Option<String>,
) -> Result<Summary> {
    fetch_allowed::<E>(
        Options {
            pool,
            cas,
            source_id: ctx.name,
            allows: &ctx.allows(),
            blob_size_limit_bytes: None,
            policy: RemotePolicy::current(),
            control: ctx.control,
            sealer,
        },
        document_of,
    )
    .await
}

/// `edge id → URL` of each listed reference the store does not hold that
/// an allow row covers.
async fn owed_urls<E: CasEdgeRow>(
    o: &Options<'_>,
    document_of: &impl Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, String>> {
    if o.allows.is_empty() {
        return Ok(BTreeMap::new());
    }
    // Audited: the table and columns are `E`'s literals.
    let rows = Sql::dynamic(
        sql_id!("etl_web.remote_media.list_unheld"),
        format!(
            "SELECT id, {o} AS owner, {r} AS url FROM {t} WHERE blake3 IS NULL",
            t = E::TABLE,
            o = E::OWNING_COLUMN,
            r = E::REF_COLUMN,
        ),
    )
    .query()
    .fetch_all(o.pool)
    .await
    .with_context(|| format!("list the references {} does not hold", E::TABLE))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (id, owner, url): (String, String, String) = (
            row.try_get("id")?,
            row.try_get("owner")?,
            row.try_get("url")?,
        );
        let document = document_of(&owner);
        let host = url::Url::parse(&url)
            .map(|u| host_key(&u))
            .unwrap_or_default();
        let what = Loading {
            url: &url,
            host: &host,
            document: document.as_deref(),
            source: Some(o.source_id),
        };
        if covering(o.allows, &what).is_some() {
            out.insert(id, url);
        }
    }
    Ok(out)
}

/// `URL → blake3` of every reference held, under any owner.
async fn held_urls<E: CasEdgeRow>(pool: &SqlitePool) -> Result<HashMap<String, String>> {
    // Audited: the table and column are `E`'s literals.
    let rows = Sql::dynamic(
        sql_id!("etl_web.remote_media.list_held"),
        format!(
            "SELECT {r} AS url, blake3 FROM {t} WHERE blake3 IS NOT NULL",
            t = E::TABLE,
            r = E::REF_COLUMN,
        ),
    )
    .query()
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("url")?, r.try_get("blake3")?)))
        .collect()
}

struct MediaFetcher<'a, E> {
    cas: &'a BlobCas,
    urls: HashMap<String, String>,
    max_bytes: usize,
    held: &'a HeldFiles,
    policy: RemotePolicy,
    edge: std::marker::PhantomData<fn() -> E>,
}

impl<E> MediaFetcher<'_, E> {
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
            // What no later run would answer differently: the edge goes.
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
impl<E: CasEdgeRow> Fetcher<File> for MediaFetcher<'_, E> {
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
