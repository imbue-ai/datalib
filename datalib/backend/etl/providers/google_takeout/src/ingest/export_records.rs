//! The feeds of `export_records`: products whose files are each the whole
//! of their records, kept as Google wrote them. What a product's page
//! shows is render's to say, so a new one is a [`Feed`] and a `parse`.

use anyhow::Result;
use datalib_etl::doltlite_raw::WirePayload;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::file_changes_scan;
use serde_json::Value;
use strum::{EnumString, IntoStaticStr, VariantArray};

use super::db::RawDb;
use super::per_file::{self, Counts, Feed, FromFile};
use super::schema_raw::{ns_id, ExportRecordRow};
use super::{google_meet, keep, my_activity, notebooklm, play_store, tasks, SyncFlags};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum ExportFeed {
    Keep,
    Tasks,
    MyActivity,
    Notebooklm,
    PlayStore,
    GoogleMeet,
}

type Parse = fn(&str, &[u8]) -> Result<Vec<Record>>;

impl ExportFeed {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    pub const fn feed(self) -> &'static Feed {
        match self {
            Self::Keep => &keep::FEED,
            Self::Tasks => &tasks::FEED,
            Self::MyActivity => &my_activity::FEED,
            Self::Notebooklm => &notebooklm::FEED,
            Self::PlayStore => &play_store::FEED,
            Self::GoogleMeet => &google_meet::FEED,
        }
    }

    pub const fn is_on(self, sync: &SyncFlags) -> bool {
        match self {
            Self::Keep => sync.keep,
            Self::Tasks => sync.tasks,
            Self::MyActivity => sync.my_activity,
            Self::Notebooklm => sync.notebooklm,
            Self::PlayStore => sync.play_store,
            Self::GoogleMeet => sync.google_meet,
        }
    }

    fn parser(self) -> Parse {
        match self {
            Self::Keep => keep::parse,
            Self::Tasks => tasks::parse,
            Self::MyActivity => my_activity::parse,
            Self::Notebooklm => notebooklm::parse,
            Self::PlayStore => play_store::parse,
            Self::GoogleMeet => google_meet::parse,
        }
    }

    pub fn reads(self, rel: &str) -> bool {
        let feed = self.feed();
        file_changes_scan::is_under(rel, feed.dir) && (feed.reads)(rel)
    }
}

/// One record of a file: what its id is made from, unique in its feed.
pub struct Record {
    pub key: String,
    pub payload: Value,
    pub occurred_at: Option<String>,
}

impl FromFile for ExportRecordRow {
    const BY_FILE_INDEX: &'static str = super::schema_raw::EXPORT_RECORDS_BY_FILE;
    fn file(&self) -> &str {
        &self.file
    }
}

pub async fn ingest(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    feed: ExportFeed,
    progress: &Progress,
    found: &RunProblems,
) -> Result<Counts> {
    let parse = feed.parser();
    let n = per_file::ingest(db, scan, feed.feed(), found, |f, bytes| {
        let records = parse(&f.rel, bytes)?;
        Ok(records
            .into_iter()
            .map(|r| ExportRecordRow {
                id_and_payload: WirePayload {
                    id: ns_id(&format!("{}:{}", feed.as_str(), r.key)),
                    payload: r.payload.to_string(),
                },
                feed: feed.as_str().to_string(),
                file: f.rel.clone(),
                occurred_at: r.occurred_at,
            })
            .collect())
    })
    .await?;
    progress.set_message(&format!("{}: {}", feed.as_str(), n.written));
    Ok(n)
}

pub(super) fn str_of(v: &Value, pointer: &str) -> Option<String> {
    let s = v.pointer(pointer)?.as_str()?;
    (!s.is_empty()).then(|| s.to_string())
}
