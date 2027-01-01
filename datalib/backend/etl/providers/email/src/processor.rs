//! The `DataProcessor` for the email source's download: it runs the
//! download mode the config names.

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use datalib_etl_web::http::LatchkeySettings;

use datalib_etl_email_config::{
    AppleMailSync, EmailConfig, EmailGmailApi, EmailLiveMode, EmailSync, GmailFetch, MboxSync,
};
use std::path::PathBuf;

use crate::ingest;

pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    db.close().await;
    Ok(())
}

/// The download step's processor: a live table (`jmap`, `gmail`) selects
/// a server mode; `mbox` reads the `.mbox` at its `path`, or beside
/// `gmail` is the Takeout that mode starts from; `apple_mail` reads
/// Mail's folder.
pub fn plan_ingest(ctx: PlanContext, config: EmailConfig) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    if config.outlink_format.is_some() || !config.only_render_labels.is_empty() {
        anyhow::bail!(
            "email `outlink_format` / `only_render_labels` are render knobs — \
             put them in the render step's params instead"
        );
    }
    let raw_path = config.common.raw_path().to_path_buf();
    let blob_size_limit_bytes = config.common.blob_size_limit_bytes;
    let latchkey = config.latchkey_settings.clone();

    // Live-server modes are mutually exclusive (`live_mode` enforces
    // that, and `validate` refuses `jmap` beside `mbox`).
    let mode = match config.live_mode()? {
        Some(EmailLiveMode::Jmap(sync)) => Some(ExtractMode::Jmap(sync.clone())),
        Some(EmailLiveMode::GmailApi(gmail)) => Some(ExtractMode::GmailApi {
            gmail: gmail.clone(),
            takeout: config.takeout(),
            fetch: config.gmail_fetch(),
        }),
        // Planning never touches the filesystem — `datalib-pipeline check`
        // and the schema tests run where the data is not — so whether the
        // path really is an mbox is checked when the download runs.
        None => match (&config.apple_mail, &config.mbox) {
            (Some(apple_mail), _) => Some(ExtractMode::AppleMail(apple_mail.clone())),
            (None, mbox) => mbox.clone().map(|mbox| ExtractMode::Mbox {
                input_path: mbox.path(),
                account_config: mbox,
            }),
        },
    };

    let mut procs: Vec<Box<dyn DataProcessor>> = Vec::new();
    if let Some(mode) = mode {
        procs.push(Box::new(EmailIngest {
            id: format!("email/{name}/download"),
            raw_path,
            mode,
            blob_size_limit_bytes,
            latchkey,
            only_extract_labels: config.only_extract_labels.clone(),
            whole_threads: config.whole_threads(),
        }));
    }
    Ok(procs)
}

/// Which download path email takes for this source.
enum ExtractMode {
    /// Live JMAP server sync.
    Jmap(EmailSync),
    /// Gmail REST API sync, starting from a Google Takeout when one is
    /// named.
    GmailApi {
        gmail: EmailGmailApi,
        takeout: Option<PathBuf>,
        fetch: Vec<GmailFetch>,
    },
    /// File-backed `.mbox` ingest (e.g. a Google Takeout export).
    Mbox {
        input_path: PathBuf,
        account_config: MboxSync,
    },
    /// The accounts of the Mail app on this Mac.
    AppleMail(AppleMailSync),
}

/// Email's download processor. Owns its raw doltlite store end to end.
pub struct EmailIngest {
    id: String,
    raw_path: PathBuf,
    mode: ExtractMode,
    blob_size_limit_bytes: Option<u64>,
    /// Which latchkey identity to authenticate as, forwarded whole from
    /// the source's `latchkey_settings:` block. Both live modes use it
    /// (JMAP's `fastmail`, Gmail's `google-gmail`); the mbox and Apple
    /// Mail modes make no requests and ignore it.
    latchkey: LatchkeySettings,
    /// Full mailbox label paths to limit extraction to (empty = every
    /// mailbox). Every mode.
    only_extract_labels: Vec<String>,
    /// Keep the rest of the thread of a message `only_extract_labels`
    /// keeps. Every mode.
    whole_threads: bool,
}

#[async_trait]
impl DataProcessor for EmailIngest {
    fn id(&self) -> &str {
        &self.id
    }

    /// JMAP (Fastmail) and the Gmail API seal after each batch of
    /// fetched messages and each batch of `.eml` bodies. mbox and Apple
    /// Mail are handed no `Sealer`, so they commit once at the end, which
    /// costs latency and never correctness: a consumer that gets no
    /// checkpoints runs once, when the download finishes.
    fn streams_output(&self) -> bool {
        true
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let db = ingest::RawDb::open(&ingest::db_path_for(&self.raw_path)).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().pool().clone());
        ctx.run_store(pool, Some(cas_pool), |sealer| async move {
            let method = match &self.mode {
                ExtractMode::Jmap(sync) => {
                    let s = ingest::fetch(ingest::FetchOptions {
                        db: db.clone(),
                        sealer: Some(sealer.clone()),
                        hostname: sync.hostname.clone(),
                        latchkey: self.latchkey.clone(),
                        account_id: sync.account_id.clone(),
                        only_mailbox_labels: self.only_extract_labels.clone(),
                        whole_threads: self.whole_threads,
                        blob_size_limit_bytes: self.blob_size_limit_bytes,
                        blob_download_concurrency: sync.blob_download_concurrency,
                        blob_flush_count: None,
                        blob_flush_bytes: None,
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                    })
                    .await?;
                    format!(
                        "mailboxes={} emails={} rechecked={} destroyed={} \
                         blobs(dl={} oversize={} err={})",
                        s.mailboxes_upserted,
                        s.emails_upserted,
                        s.emails_rechecked,
                        s.emails_destroyed,
                        s.blobs_downloaded,
                        s.blobs_oversize,
                        s.blobs_errored,
                    )
                }
                ExtractMode::GmailApi {
                    gmail,
                    takeout,
                    fetch,
                } => {
                    if let Some(path) = takeout
                        .as_ref()
                        .filter(|p| !ingest::mbox::is_mbox_input(p))
                    {
                        return Err(anyhow!(
                            "`mbox.path` is {} — expected a Google Takeout: its .zip or .tgz, \
                             the folder holding its parts, or an .mbox from it",
                            path.display()
                        ));
                    }
                    let now = datalib_time::parse_strict(ctx.now)?;
                    let sections = fetch
                        .iter()
                        .map(|section| {
                            let since = section
                                .since
                                .as_deref()
                                .map(|s| Ok::<_, anyhow::Error>(
                                    datalib_time::TimeBound::parse(s)?.instant(&now),
                                ))
                                .transpose()?;
                            Ok(ingest::gmail_api::Section {
                                labels: section.labels.clone(),
                                whole_threads: section.whole_threads(),
                                since,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let cache = match takeout {
                        Some(_) => Some(host_fingerprints().await?),
                        None => None,
                    };
                    let s = ingest::gmail_api::fetch(ingest::gmail_api::FetchOptions {
                        db: db.clone(),
                        sealer: Some(sealer.clone()),
                        config: gmail.clone(),
                        latchkey: self.latchkey.clone(),
                        takeout: takeout.clone(),
                        cache,
                        sections,
                        labels_setting: if gmail.fetch.is_some() {
                            ingest::gmail_api::K_FETCH_LABELS
                        } else {
                            ingest::K_ONLY_EXTRACT_LABELS
                        },
                        blob_size_limit_bytes: self.blob_size_limit_bytes,
                        flush_batch: None,
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                    })
                    .await?;
                    format!(
                        "mailboxes={} emails={} destroyed={} takeout_seeded={} \
                         takeout_unchanged={} relabeled(walks={} one_by_one={}) \
                         blobs(stored={} skipped={} oversize={}) filtered={} \
                         quota_units={} walked=[{}] budget_exhausted={}",
                        s.mailboxes_upserted,
                        s.emails_upserted,
                        s.emails_destroyed,
                        s.takeout.as_ref().map_or(0, |t| t.seeded),
                        s.takeout.as_ref().is_some_and(|t| t.unchanged),
                        s.relabeled_from_walks,
                        s.relabeled_one_by_one,
                        s.blobs_stored,
                        s.blobs_skipped,
                        s.blobs_oversize,
                        s.messages_filtered,
                        s.quota_units_spent,
                        s.walked.join(", "),
                        s.budget_exhausted,
                    )
                }
                ExtractMode::Mbox {
                    input_path,
                    account_config,
                } => {
                    if !ingest::mbox::is_mbox_input(input_path) {
                        return Err(anyhow!(
                            "`mbox.path` is {} — expected a .mbox file or a folder holding one, \
                             or a Google Takeout's .zip or .tgz or the folder holding its parts",
                            input_path.display()
                        ));
                    }
                    let s = ingest::mbox::fetch(ingest::mbox::FetchOptions {
                        db: db.clone(),
                        input_path: input_path.clone(),
                        account_config: ingest::mbox::MboxAccountConfig {
                            account_id: account_config.account_id.clone(),
                            display_name: account_config.display_name.clone(),
                            email_address: account_config.email_address.clone(),
                            is_personal: account_config.is_personal,
                        },
                        only_labels: self.only_extract_labels.clone(),
                        whole_threads: self.whole_threads,
                        cache: Some(host_fingerprints().await?),
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                        sealer: Some(sealer.clone()),
                    })
                    .await?;
                    if s.unchanged {
                        "mbox unchanged since it was last read".to_string()
                    } else {
                    format!(
                        "mailboxes={} threads={} emails={} removed={} blobs(stored={} skipped={}) parse_errors={}",
                        s.mailboxes_upserted,
                        s.threads_upserted,
                        s.emails_upserted,
                        s.emails_removed,
                        s.blobs_stored,
                        s.blobs_skipped,
                        s.parse_errors,
                    )
                    }
                }
                ExtractMode::AppleMail(sync) => {
                    let s = ingest::apple_mail::fetch(ingest::apple_mail::FetchOptions {
                        db: db.clone(),
                        path: sync.path(),
                        account: ingest::apple_mail::AppleMailAccountConfig {
                            account: sync.account.clone(),
                            account_id: sync.account_id.clone(),
                            display_name: sync.display_name.clone(),
                            email_address: sync.email_address.clone(),
                            is_personal: sync.is_personal,
                        },
                        only_labels: self.only_extract_labels.clone(),
                        whole_threads: self.whole_threads,
                        cache: host_fingerprints().await?,
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                    })
                    .await?;
                    format!(
                        "mailboxes={} threads={} emails={} unchanged={} without_file={} \
                         missing_attachments={} removed={} read_errors={}",
                        s.mailboxes_upserted,
                        s.threads_upserted,
                        s.emails_upserted,
                        s.emails_unchanged,
                        s.emails_without_file,
                        s.emails_missing_attachments,
                        s.emails_removed,
                        s.read_errors,
                    )
                }
            };
            let scanned = ingest::remote_images::list(&db, ctx.progress).await?;
            let allows = ctx.allows();
            let threads = if allows.is_empty() {
                Default::default()
            } else {
                ingest::remote_images::unheld_threads(&db, ctx.name).await?
            };
            let media = datalib_etl_web::remote_media::fetch_allowed::<
                ingest::schema_raw::RemoteMediaRow,
            >(
                datalib_etl_web::remote_media::Options {
                    blob_size_limit_bytes: self.blob_size_limit_bytes,
                    ..datalib_etl_web::remote_media::Options::of_run(
                        db.pool(),
                        db.cas(),
                        ctx,
                        &allows,
                        Some(&sealer),
                    )?
                },
                |email_id: &str| threads.get(email_id).cloned(),
            )
            .await?;
            Ok(format!("{method} remote_images(scanned={scanned}) {}", media.line()))
        })
        .await
    }
}

async fn host_fingerprints() -> Result<FingerprintCache> {
    FingerprintCache::open(&fingerprint_cache::default_cache_path()?).await
}
