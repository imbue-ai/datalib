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
//! A URL the server's retired proxy kept a copy of (`Options::kept`) is
//! taken from that copy instead, since its host may no longer have it.
//!
//! A source's own files a body loads (an upload to a GitHub or GitLab
//! body) are keyed the same way, on an edge of their own, and
//! [`fetch_own`] fetches every one without bytes, as the source's own
//! account: no allow row is asked.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::{covering, Kept, Loading};
use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobCas, CasEdgeRow};
use datalib_etl::control::DownloadControl;
use datalib_etl::processor::RunCtx;
use datalib_etl::raw_store::Sealer;
use datalib_etl::run_problems;
use datalib_problems::Reason;
use datalib_remote_fetch::{
    fetch, host_key, target, Fetched as Media, Refusal, RemotePolicy, MAX_BYTES,
};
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
    /// `RemotePolicy::default()` but in a test whose stand-in host is on
    /// this machine.
    pub policy: RemotePolicy,
    pub control: &'a DownloadControl,
    pub sealer: Option<&'a Sealer>,
    /// What the server's retired proxy kept, taken before a host is asked.
    pub kept: Arc<Kept>,
    /// The run's now, which every sidecar row it writes is stamped with.
    pub now: datalib_time::IsoOffsetTimestamp,
}

impl<'a> Options<'a> {
    /// What a download step's run holds: its source, the allow rows it
    /// read, its stop flag, its now. No size limit but the fetch's own.
    pub fn of_run(
        pool: &'a SqlitePool,
        cas: &'a BlobCas,
        ctx: &RunCtx<'a>,
        allows: &'a [RemoteMediaAllowRow],
        sealer: Option<&'a Sealer>,
    ) -> Result<Self> {
        Ok(Self {
            pool,
            cas,
            source_id: ctx.name,
            allows,
            blob_size_limit_bytes: None,
            policy: RemotePolicy::default(),
            control: ctx.control,
            sealer,
            kept: ctx.kept(),
            now: ctx.run_now()?,
        })
    }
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
        self.line_of("remote_media")
    }

    /// The summary as a run's line names `what` was fetched.
    pub fn line_of(&self, what: &str) -> String {
        format!(
            "{what}(owed={} fetched={} failed={})",
            self.owed, self.fetched, self.failed
        )
    }
}

/// How a source gets one of its own files: `url`, which a text of
/// `owner` loads, as media of at most `max_bytes`. A refusal is judged as
/// [`fetch_allowed`]'s are: a 404 or a 410 drops the edge.
#[async_trait]
pub trait OwnFiles: Sync {
    async fn get(
        &self,
        owner: &str,
        url: &str,
        policy: &RemotePolicy,
        max_bytes: usize,
    ) -> std::result::Result<Media, Refusal>;
}

/// Fetches every edge of `E` an allow row covers that holds no bytes.
/// `document_of` names the document an edge's owner is rendered in, which
/// a `document` row is judged by.
pub async fn fetch_allowed<E: CasEdgeRow>(
    o: Options<'_>,
    document_of: impl Fn(&str) -> Option<String>,
) -> Result<Summary> {
    let owed = if o.allows.is_empty() {
        BTreeMap::new()
    } else {
        allowed(&o, unheld::<E>(o.pool).await?, &document_of)
    };
    drain::<E>(&o, owed, None).await
}

/// Fetches every edge of `E` that holds no bytes through `files`, whatever
/// the allow rows say: the source's own files, which its own account
/// reaches.
pub async fn fetch_own<E: CasEdgeRow>(o: Options<'_>, files: &dyn OwnFiles) -> Result<Summary> {
    let owed = unheld::<E>(o.pool).await?;
    drain::<E>(&o, owed, Some(files)).await
}

async fn drain<E: CasEdgeRow>(
    o: &Options<'_>,
    owed: BTreeMap<String, (String, String)>,
    own: Option<&dyn OwnFiles>,
) -> Result<Summary> {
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
            .map(|(id, edge)| (id.clone(), edge.clone()))
            .collect(),
        max_bytes: o
            .blob_size_limit_bytes
            .map_or(MAX_BYTES, |l| (l as usize).min(MAX_BYTES)),
        held: &held,
        policy: o.policy,
        kept: &o.kept,
        own,
        edge: std::marker::PhantomData,
    };
    let listed: Vec<Listed> = owed
        .into_keys()
        .map(|id| Listed::new(id, None::<String>))
        .collect();
    let drained =
        run_problems::collecting_sealed(o.pool, &o.control.stop, o.sealer, &o.now, |found| {
            let fetcher = &fetcher;
            async move {
                let the_loop = owed::Loop {
                    pool: o.pool,
                    table: E::TABLE,
                    phase: if own.is_some() {
                        "own files"
                    } else {
                        "remote media"
                    },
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

/// `edge id → (owner, URL)` of each listed reference the store does not
/// hold.
async fn unheld<E: CasEdgeRow>(pool: &SqlitePool) -> Result<BTreeMap<String, (String, String)>> {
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
    .fetch_all(pool)
    .await
    .with_context(|| format!("list the references {} does not hold", E::TABLE))?;
    rows.iter()
        .map(|row| {
            let id: String = row.try_get("id")?;
            Ok((id, (row.try_get("owner")?, row.try_get("url")?)))
        })
        .collect()
}

/// Those of `unheld` an allow row covers.
fn allowed(
    o: &Options<'_>,
    unheld: BTreeMap<String, (String, String)>,
    document_of: &impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    for (id, (owner, url)) in unheld {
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
            out.insert(id, (owner, url));
        }
    }
    out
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
    /// `edge id → (owner, URL)`.
    urls: HashMap<String, (String, String)>,
    max_bytes: usize,
    held: &'a HeldFiles,
    policy: RemotePolicy,
    kept: &'a Kept,
    /// How a source's own file is fetched; `None` for remote media.
    own: Option<&'a dyn OwnFiles>,
    edge: std::marker::PhantomData<fn() -> E>,
}

impl<E> MediaFetcher<'_, E> {
    /// The bytes the retired proxy kept for `url`, where it kept them. It
    /// keyed each by the URL as `target` writes it. A row whose file is
    /// gone kept nothing.
    async fn kept_copy(&self, url: &str) -> Option<std::result::Result<Media, Refusal>> {
        let keyed = target(url).ok()?;
        let (path, content_type) = self.kept.of(keyed.as_str())?;
        let body = match tokio::fs::read(&path).await {
            Ok(body) => body,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                let why = format!("read the kept copy {}: {e}", path.display());
                return Some(Err(Refusal::Transport(why)));
            }
        };
        Some(if body.len() > self.max_bytes {
            Err(Refusal::TooLarge)
        } else {
            Ok(Media {
                content_type: content_type.to_string(),
                body,
            })
        })
    }

    async fn one(&self, id: &str, fresh: &mut HashSet<String>) -> Outcome<File> {
        let Some((owner, url)) = self.urls.get(id) else {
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
        let got = match (self.kept_copy(url).await, self.own) {
            (Some(kept), _) => kept,
            (None, Some(own)) => own.get(owner, url, &self.policy, self.max_bytes).await,
            (None, None) => fetch(url, &self.policy, self.max_bytes).await,
        };
        match got {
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
