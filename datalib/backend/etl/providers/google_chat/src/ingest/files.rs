//! The files people uploaded to stored messages, fetched into the blob
//! CAS through `datalib_etl_web::owed`, with the account's credential:
//! Google serves an upload only to someone in its space.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl_web::http::{latchkey_curl, HttpError, LatchkeySettings};
use datalib_etl_web::owed::{BatchError, Fetched, Fetcher, Listed, Outcome};
use datalib_etl_web::owed_files::{self, File, Got, HeldFiles, SizeLimit};
use datalib_problems::Reason;
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use super::api;
use super::db::{OwedFile, RawDb};
use super::schema_raw::GoogleChatAttachmentRow;

pub struct FileFetcher<'a> {
    pub db: &'a RawDb,
    pub latchkey: &'a LatchkeySettings,
    pub size_limit: SizeLimit,
    /// What each owed edge points at, read before the requests go out:
    /// the store's one connection is the writer's.
    pub owed: BTreeMap<String, OwedFile>,
    pub held: &'a HeldFiles,
    pub requests: &'a AtomicU64,
    pub downloaded: &'a AtomicUsize,
}

#[async_trait]
impl Fetcher<File> for FileFetcher<'_> {
    async fn fetch(
        &self,
        batch: Vec<Listed>,
    ) -> std::result::Result<Vec<Fetched<File>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let outcome = self.one(&listed.key).await?;
            out.push(Fetched { listed, outcome });
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<File>],
    ) -> Result<()> {
        let landed =
            owed_files::store::<GoogleChatAttachmentRow>(self.db.cas(), tx, batch, self.held)
                .await?;
        self.downloaded.fetch_add(landed, Ordering::Relaxed);
        Ok(())
    }

    fn weight(&self, content: &File) -> usize {
        content.weight()
    }
}

impl FileFetcher<'_> {
    async fn one(&self, key: &str) -> std::result::Result<Outcome<File>, BatchError> {
        // An edge whose message no longer carries the file points at
        // nothing.
        let Some(owed) = self.owed.get(key).filter(|o| !o.attachment.is_null()) else {
            return Ok(Outcome::Gone);
        };
        let resource = owed.resource_name.as_str();
        let file = |got| File {
            ref_id: resource.to_string(),
            got,
        };
        if let Some(held) = self.held.lock().unwrap().get(resource).cloned() {
            return Ok(Outcome::Got(file(Got::Held(held))));
        }
        let limit = self.size_limit.of(resource);
        let Some(req) = api::media_request(resource, limit) else {
            return Ok(Outcome::Failed(
                "its resource name does not name a file in Google Chat's media path".to_string(),
            ));
        };
        let req = req.latchkey(self.latchkey.clone());
        self.requests.fetch_add(1, Ordering::Relaxed);
        let content_type = owed
            .attachment
            .get("contentType")
            .and_then(Value::as_str)
            .map(String::from);
        match latchkey_curl(&req).await {
            Ok(resp) if resp.status == 200 => {
                // Google names no size before the bytes come, so the limit
                // is judged on what came.
                let size = Some(resp.body.len() as u64);
                Ok(
                    owed_files::over_limit(size, limit).unwrap_or(Outcome::Got(file(
                        Got::Fetched {
                            bytes: resp.body,
                            content_type,
                        },
                    ))),
                )
            }
            Ok(resp) if resp.status == 404 => Ok(Outcome::Gone),
            Ok(resp) => Ok(Outcome::Failed(format!("HTTP {}", resp.status))),
            Err(e @ HttpError::Interrupted { .. }) => Err(BatchError::Batch(e.into())),
            Err(e @ HttpError::TooLarge { .. }) => {
                Ok(Outcome::Skipped(Reason::OverSizeLimit, e.to_string()))
            }
            Err(e) => Ok(Outcome::Failed(e.to_string())),
        }
    }
}
