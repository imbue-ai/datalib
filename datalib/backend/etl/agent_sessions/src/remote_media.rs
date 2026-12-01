//! The remote media a transcript's records load (`record_remote_media`):
//! an image a message names by a URL on another host. A transcript's are
//! listed whole each time its file is read, and fetched once a person
//! lets them load (`datalib_etl_web::remote_media`).

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::BlobCas;
use datalib_etl::processor::RunCtx;
use datalib_etl::remote_media;
use datalib_etl_macros::CasEdgeRow;
use datalib_etl_web::remote_media::{fetch_allowed, Options, Summary};
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::sql;
use futures::TryStreamExt;
use serde_json::Value;
use sqlx::{SqliteConnection, SqlitePool};

#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "record_remote_media")]
pub struct RecordRemoteMediaRow {
    pub id: String,
    pub transcript_id: String,
    pub url: String,
    pub blake3: Option<String>,
}

pub const REMOTE_MEDIA: &str = <RecordRemoteMediaRow as datalib_etl::bulk::BulkUpsertable>::TABLE;

/// What one transcript's records load, from every string in them.
#[derive(Debug, Default)]
pub struct TranscriptMedia {
    pub transcript_id: String,
    pub urls: Vec<String>,
}

impl TranscriptMedia {
    pub fn of<'a>(transcript_id: &str, records: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut urls: Vec<String> = Vec::new();
        for record in records {
            for url in remote_media::urls_in_json(record) {
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
        }
        Self {
            transcript_id: transcript_id.to_string(),
            urls,
        }
    }
}

/// Fetches what a person let a transcript load, after the download.
/// `document_of` names a transcript's document.
pub async fn fetch(
    pool: &SqlitePool,
    cas: &BlobCas,
    ctx: &RunCtx<'_>,
    document_of: impl Fn(&str) -> String,
) -> Result<Summary> {
    fetch_allowed::<RecordRemoteMediaRow>(
        Options {
            pool,
            cas,
            source_id: ctx.name,
            allows: &ctx.allows(),
            blob_size_limit_bytes: None,
            policy: RemotePolicy::current(),
            control: ctx.control,
            sealer: None,
        },
        |transcript_id| Some(document_of(transcript_id)),
    )
    .await
}

/// The rung that adds `record_remote_media` to a store, listing what the
/// records it holds load.
pub async fn list_stored(conn: &mut SqliteConnection) -> Result<()> {
    remote_media::add_tables::<RecordRemoteMediaRow>(conn).await?;
    let mut by_transcript: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let mut rows = sql!(
            "etl.agent_sessions.rung_remote_media.list_records",
            "SELECT transcript_id, json(payload) FROM records WHERE instr(json(payload), '//') > 0"
        )
        .query_as::<(String, String)>()
        .fetch(&mut *conn);
        while let Some((transcript_id, payload)) = rows.try_next().await? {
            let record: Value = serde_json::from_str(&payload)
                .with_context(|| format!("a record of {transcript_id} is not JSON"))?;
            let urls = by_transcript.entry(transcript_id).or_default();
            for url in remote_media::urls_in_json(&record) {
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
        }
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    for (transcript_id, urls) in by_transcript {
        remote_media::list::<RecordRemoteMediaRow>(&mut tx, &transcript_id, &urls, false).await?;
    }
    tx.commit().await?;
    Ok(())
}
