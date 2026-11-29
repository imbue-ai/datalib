//! Raw-store schema for the `claude_code` provider: one row per
//! transcript file and one per record in it. Neither table has a
//! bookkeeping sidecar: a live session's file is re-read whole on every
//! sync, and stamping thousands of unchanged rows each time would churn
//! the store for nothing (the same call `airvisual` and `file_inventory` made).

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{self, BlobCas, CasEdgeRow as _};
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl_agent_sessions::{blobs, RecordBlobRow};
use datalib_etl_macros::WirePayloadRow;
use datalib_sql::{sql, Sql};
use serde_json::Value;
use sqlx::SqliteConnection;

use super::images;

pub use datalib_etl_agent_sessions::DATA_TABLES;

/// The one file-cursor scope this provider owns.
pub const CURSOR_SCOPE: &str = "claude_code/sessions";
pub const CURSOR_SCOPE_PREFIX: &str = "claude_code/";

/// `transcripts` — one row per `.jsonl` file: a session, or one of its
/// subagents. The id is the session id Claude Code minted, or
/// `<session_id>#<agent_id>` for a subagent, whose records carry the
/// parent's `sessionId` and their own `agentId`. The payload is what
/// the file says about itself as a whole: the title records, the
/// cloud-session link, the PR links, the versions and models seen.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "transcripts")]
pub struct TranscriptRow {
    pub id_and_payload: WirePayload,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub title: Option<String>,
    /// First and last record timestamps, as Claude Code wrote them
    /// (RFC 3339, UTC).
    pub started_at: Option<String>,
    pub updated_at: Option<String>,
    /// Path relative to the scanned root, so a reader can find the file.
    pub rel_path: String,
}

/// `records` — one row per content-bearing line of a transcript, its id
/// the `uuid` Claude Code gave it. The payload is the line as written.
/// Only `user`, `assistant` and `system` records land here; the rest are
/// bookkeeping and fold into the transcript row.
///
/// `transcript_id` is the one promoted column: the writer composes it
/// (`<session_id>#<agent_id>` for a subagent) and the render's diff
/// groups its render units by it. It leads the key, so a transcript's
/// records are one range of the store, read together rather than by
/// one random read each.
/// Everything else a reader wants — `sessionId`, `type`, `timestamp`,
/// `parentUuid`, `isSidechain` — is in the payload; query it as
/// `payload->>'$.type'`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "records", cluster_by = "transcript_id")]
pub struct RecordRow {
    pub id_and_payload: WirePayload,
    pub transcript_id: String,
}

pub fn full_ddl() -> Vec<String> {
    let mut ddl = datalib_etl_agent_sessions::raw_ddl(
        TranscriptRow::ddl(),
        RecordRow::ddl(),
        RecordRow::index_ddls(),
    );
    ddl.extend(RecordBlobRow::all_ddl());
    ddl
}

/// The store's rungs (`datalib/backend/etl/README.md` § "The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "records are keyed by their transcript",
        apply: |conn| {
            Box::pin(async move { dr::run_statements(&mut *conn, &RECORDS_BY_TRANSCRIPT).await })
        },
    },
    Migration {
        version: 2,
        name: "a record's images move to the blob store",
        apply: |conn| Box::pin(move_images_to_the_blob_store(conn)),
    },
];

/// Records a rung rewrites per round trip: a page of a few hundred
/// screenshots at most, rather than every one the store holds.
const IMAGE_RECORDS_PER_PASS: usize = 200;

/// Every record still carrying an image's base64 gets what a download
/// writes now ([`images::move_out`]). A rung is handed the store's
/// connection alone, so it finds the blob store beside the file that
/// connection has open; the bytes commit there before this rung's
/// transaction commits the records that name them.
async fn move_images_to_the_blob_store(conn: &mut SqliteConnection) -> Result<()> {
    for ddl in RecordBlobRow::all_ddl() {
        // Audited: the derive's DDL, from a `&'static` table name.
        Sql::dynamic(
            datalib_sql::sql_id!("claude_code.rung_images.create_record_blobs"),
            ddl,
        )
        .query()
        .execute(&mut *conn)
        .await
        .context("create record_blobs")?;
    }
    // `"base64"` unescaped is a key or a value of the JSON itself: a
    // message that says the word has it escaped in its text.
    let ids: Vec<(String, String)> = sql!(
        "claude_code.rung_images.list_records_with_base64",
        "SELECT transcript_id, id FROM records WHERE instr(json(payload), '\"base64\"') > 0"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("find the records that carry an image")?;
    if ids.is_empty() {
        return Ok(());
    }
    let main: String = sql!(
        "claude_code.rung_images.locate_store_file",
        "SELECT file FROM pragma_database_list WHERE name = 'main'"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await
    .context("find the file this store is")?;
    let cas = BlobCas::open(&blob_cas::cas_path_for(std::path::Path::new(&main))).await?;
    let moved = move_images_of(conn, &cas, &ids).await;
    cas.close().await;
    moved
}

async fn move_images_of(
    conn: &mut SqliteConnection,
    cas: &BlobCas,
    ids: &[(String, String)],
) -> Result<()> {
    for chunk in ids.chunks(IMAGE_RECORDS_PER_PASS) {
        let record_ids: Vec<&str> = chunk.iter().map(|(_, id)| id.as_str()).collect();
        let rows: Vec<(String, String, String)> = sql!(
            "claude_code.rung_images.load_records_by_id",
            "SELECT transcript_id, id, json(payload) FROM records INDEXED BY records_by_id
              WHERE id IN (SELECT value FROM json_each(?))"
        )
        .query_as()
        .bind(serde_json::to_string(&record_ids)?)
        .fetch_all(&mut *conn)
        .await
        .context("load the records that carry an image")?;
        let mut rewritten = Vec::new();
        let mut found = Vec::new();
        for (transcript_id, id, payload) in rows {
            let mut record: Value = serde_json::from_str(&payload)
                .with_context(|| format!("record {id} is not JSON"))?;
            let moved = images::move_out(&transcript_id, &id, &mut record);
            if !moved.blobs.is_empty() {
                found.extend(moved.blobs);
                rewritten.push((id, record.to_string()));
            }
        }
        blobs::store(cas, &mut *conn, &found).await?;
        for (id, payload) in rewritten {
            sql!(
                "claude_code.rung_images.rewrite_record",
                "UPDATE records INDEXED BY records_by_id SET payload = jsonb(?) WHERE id = ?"
            )
            .query()
            .bind(payload)
            .bind(&id)
            .execute(&mut *conn)
            .await
            .with_context(|| format!("rewrite record {id}"))?;
        }
    }
    Ok(())
}

/// The records go into a table keyed `(transcript_id, id)` as
/// [`RecordRow`] declares it, then take the old one's name. The rows
/// are copied in key order, so the new tree is written front to back.
const RECORDS_BY_TRANSCRIPT: [dr::Statement; 6] = [
    dr::Statement {
        what: "a records table keyed by transcript",
        sql: "CREATE TABLE records_by_transcript (
    id             TEXT NOT NULL,
    payload        TEXT NULL,
    transcript_id  TEXT NOT NULL,
    PRIMARY KEY (transcript_id, id)
)",
    },
    dr::Statement {
        what: "copying every record into it",
        sql: "INSERT INTO records_by_transcript (id, payload, transcript_id)
     SELECT id, payload, transcript_id FROM records ORDER BY transcript_id, id",
    },
    dr::Statement {
        what: "dropping the old transcript index",
        sql: "DROP INDEX IF EXISTS records_transcript",
    },
    dr::Statement {
        what: "dropping the old records table",
        sql: "DROP TABLE records",
    },
    dr::Statement {
        what: "naming the new table records",
        sql: "ALTER TABLE records_by_transcript RENAME TO records",
    },
    dr::Statement {
        what: "indexing the records by id",
        sql: "CREATE UNIQUE INDEX IF NOT EXISTS records_by_id ON records (id)",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_ddl_covers_every_table_and_no_sidecar() {
        let blob = full_ddl().join("\n");
        for t in DATA_TABLES {
            assert!(blob.contains(t), "missing DDL for {t}");
        }
        assert!(!blob.contains("_bookkeeping"));
        assert!(blob.contains("ingested_files"));
    }
}
