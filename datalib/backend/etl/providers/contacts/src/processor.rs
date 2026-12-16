//! The contacts source's download processor, [`ContactsIngest`]: Google's
//! People API, a CardDAV server, or a tree of `.vcf` files, chosen by
//! which method table the config sets. [`plan_ingest`] makes that choice,
//! so `datalib_step`'s dispatch reads nothing of the config itself. The
//! render processor is in `datalib_etl_contacts_render`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use async_trait::async_trait;

use datalib_etl::processor::{DataProcessor, PlanContext, RunCtx};
use datalib_etl_files::fingerprint_cache::{self, FingerprintCache};
use datalib_etl_web::http::LatchkeySettings;

use datalib_etl_contacts_config::{ContactsConfig, ContactsMethod};

use crate::ingest;

/// The ladder, then the photos of the cards already stored into the blob
/// store: a store an older build filled holds cards whose photos it
/// never kept, and an address book's sync-token says nothing changed, so
/// no download would bring them.
pub async fn migrate(raw_dir: &std::path::Path) -> anyhow::Result<()> {
    let db = ingest::RawDb::open(&datalib_etl::raw_layout::entities_db(raw_dir)).await?;
    let kept = db.put_photos_of_held_cards().await;
    db.close().await;
    let kept = kept?;
    if kept > 0 {
        tracing::info!(
            photos = kept,
            "every stored card's photo is in the blob store"
        );
    }
    Ok(())
}

/// `google` → the People API; `fastmail` or `carddav` → a CardDAV server;
/// `vcf` → the `.vcf` tree under its `path`, no account override.
pub fn plan_ingest(
    ctx: PlanContext,
    config: ContactsConfig,
) -> Result<Vec<Box<dyn DataProcessor>>> {
    let name = ctx.name;
    let raw_path = config.common.raw_path().to_path_buf();
    let latchkey = config.latchkey_settings.clone();
    let mode = match config
        .method()
        .with_context(|| format!("contacts source {name}"))?
    {
        ContactsMethod::Google { labels } => DownloadMode::Google {
            labels: labels.to_vec(),
            blob_size_limit_bytes: config.common.blob_size_limit_bytes,
        },
        ContactsMethod::Carddav {
            server_url,
            addressbooks,
        } => DownloadMode::Server {
            server_url: server_url.to_string(),
            addressbooks: addressbooks.to_vec(),
        },
        ContactsMethod::Vcf(vcf) => DownloadMode::File {
            input_path: vcf.path(),
            account_id_override: None,
        },
    };
    Ok(vec![Box::new(ContactsIngest {
        id: format!("contacts/{name}/download"),
        raw_path,
        mode,
        latchkey,
    })])
}

/// Which download path contacts takes for this source.
enum DownloadMode {
    /// Google's People API.
    Google {
        labels: Vec<String>,
        blob_size_limit_bytes: Option<u64>,
    },
    /// Live CardDAV server sync.
    Server {
        server_url: String,
        addressbooks: Vec<String>,
    },
    /// File-backed `.vcf` ingest (e.g. a Google/Fastmail export).
    File {
        input_path: PathBuf,
        account_id_override: Option<String>,
    },
}

/// Contacts' download processor. Owns its raw doltlite store end to end.
pub struct ContactsIngest {
    id: String,
    raw_path: PathBuf,
    mode: DownloadMode,
    /// Which latchkey identity to authenticate as, forwarded whole from
    /// the source's `latchkey_settings:` block. Unused by the file-backed
    /// `.vcf` mode, which makes no requests.
    latchkey: LatchkeySettings,
}

#[async_trait]
impl DataProcessor for ContactsIngest {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RunCtx<'_>) -> Result<String> {
        let db = ingest::RawDb::open(&ingest::db_path_for(&self.raw_path)).await?;
        let (pool, cas_pool) = (db.pool().clone(), db.cas().map(|c| c.pool().clone()));
        ctx.run_store(pool, cas_pool, |sealer| async {
            Ok(match &self.mode {
                DownloadMode::Google {
                    labels,
                    blob_size_limit_bytes,
                } => {
                    let s = ingest::google::fetch(ingest::google::FetchOptions {
                        db,
                        labels: labels.clone(),
                        blob_size_limit_bytes: *blob_size_limit_bytes,
                        latchkey: self.latchkey.clone(),
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                        sealer: Some(sealer),
                    })
                    .await?;
                    format!(
                        "new={} updated={} deleted={} photos={} errors={} requests={}",
                        s.contacts_new,
                        s.contacts_updated,
                        s.contacts_deleted,
                        s.photos,
                        s.errors,
                        s.requests,
                    )
                }
                DownloadMode::Server {
                    server_url,
                    addressbooks,
                } => {
                    let s = ingest::fetch(ingest::FetchOptions {
                        db,
                        server_url: server_url.clone(),
                        addressbooks: addressbooks.clone(),
                        latchkey: self.latchkey.clone(),
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                        sealer: Some(sealer),
                    })
                    .await?;
                    format!(
                        "addressbooks={} new={} updated={} deleted={} errors={} requests={}",
                        s.addressbooks,
                        s.contacts_new,
                        s.contacts_updated,
                        s.contacts_deleted,
                        s.errors,
                        s.requests,
                    )
                }
                DownloadMode::File {
                    input_path,
                    account_id_override,
                } => {
                    let s = ingest::vcf_dir::fetch(ingest::vcf_dir::FetchOptions {
                        db,
                        input_path: input_path.clone(),
                        cache: FingerprintCache::open(&fingerprint_cache::default_cache_path()?)
                            .await?,
                        account_id_override: account_id_override.clone(),
                        progress: ctx.progress.clone(),
                        control: ctx.control.clone(),
                        now: ctx.run_now()?,
                    })
                    .await?;
                    format!(
                        "addressbooks={} new={} updated={} deleted={} files_skipped={} files_removed={} errors={}",
                        s.addressbooks,
                        s.contacts_new,
                        s.contacts_updated,
                        s.contacts_deleted,
                        s.files_skipped,
                        s.files_removed,
                        s.errors,
                    )
                }
            })
        })
        .await
    }
}
