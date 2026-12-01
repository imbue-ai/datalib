//! The remote media a transcript's records load (`record_remote_media`):
//! an image a message names by a URL on another host. A transcript's are
//! listed whole each time its file is read, and fetched once a person
//! lets them load (`datalib_etl_web::remote_media::fetch_in_run`).

use anyhow::Result;
use datalib_etl::remote_media;
use datalib_etl_macros::CasEdgeRow;
use datalib_sql::sql;
use serde_json::Value;
use sqlx::SqliteConnection;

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

/// The rung that adds `record_remote_media` to a store, listing what the
/// records it holds load.
pub async fn list_stored(conn: &mut SqliteConnection) -> Result<()> {
    remote_media::add_and_list_stored::<RecordRemoteMediaRow>(
        conn,
        sql!(
            "etl.agent_sessions.rung_remote_media.list_records",
            "SELECT transcript_id, json(payload) FROM records WHERE instr(json(payload), '//') > 0"
        ),
    )
    .await
}
